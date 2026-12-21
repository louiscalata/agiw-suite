use crate::civil_time::{self, Civil};
use crate::eci_fast_check::{self as fast, values::*};
use crate::eci_fast_check_adapter as adapter;
use crate::eci_tuning as tuning;
use crate::fraction::Fraction;
use crate::json::{
    self, Value,
    Value::{Array, Bool, Null},
};
use crate::{posix_path, sha256, url_split};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Instant;

mod dataset;
mod engine;
mod journal;

pub use dataset::DatasetSink;
pub use engine::*;
pub use journal::*;
pub use tuning::Error as JobError;

pub const JOURNAL_VERSION: usize = 1;
pub const STATES: &[&str] = &[
    "queued",
    "running",
    "finished",
    "failed",
    "cancelled",
    "interrupted",
];
pub const RESUMABLE: &[&str] = &["failed", "cancelled", "interrupted"];
pub const MAX_QUEUED: usize = 8;
pub const MAX_JOBS: usize = 256;
pub const MAX_ATTEMPTS: usize = 16;
pub const MAX_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
pub const JOURNAL_RESERVE_BYTES: usize = 1024 * 1024;
pub const MAX_COUNT: usize = 1000;
pub const MAX_MAX_TOKENS: usize = 65536;
pub const MAX_REQUEST_TIMEOUT_S: usize = 600;
pub const MAX_BUDGET_CHARS: usize = 32;
pub const DEFAULT_COUNT: usize = 200;
pub const DEFAULT_REQUEST_TIMEOUT_S: usize = 180;
pub const REQUEST_FIELDS: &[&str] = &[
    "submission_id",
    "target",
    "model_id",
    "sample_set",
    "count",
    "max_tokens",
    "wall_budget_s",
    "request_timeout_s",
    "disable_thinking",
    "facts",
];
pub const INTEGER_FACTS: &[&str] = &["file_size_bytes", "available_memory_bytes", "memory_bytes"];
pub const FACT_FIELDS: &[&str] = &[
    "available_memory_bytes",
    "cpu",
    "file_size_bytes",
    "gpu",
    "machine_label",
    "memory_bytes",
    "model_label",
    "model_sha256",
    "quantization",
    "runtime_build_id",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    pub code: &'static str,
    pub message: &'static str,
}

impl Refused {
    // eci_jobs.py: def __init__(self, code, message)
    pub fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }

    // eci_jobs.py: def __init__(self, code, message)
    pub fn wire_code(&self) -> &'static str {
        match self.code {
            "interrupted" => "KEYBOARDINTERRUPT",
            "recursion" => "RECURSIONERROR",
            _ => "REFUSED",
        }
    }
}

pub type JobResult<T> = Result<T, Refused>;

// eci_jobs.py: def _closed()
pub fn closed() -> bool {
    false
}

// eci_jobs.py: def _budget(value)
pub fn budget(value: &Value) -> Option<Fraction> {
    if !matches!(value,Value::String(v) if v.len() <= MAX_BUDGET_CHARS) {
        return None;
    }
    fast::decimal(value, "0", None, true).ok()
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn identifier(value: &str, max: usize) -> bool {
    value.len() <= max
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
pub fn registry_id(value: &str) -> bool {
    value
        .strip_prefix("registry:")
        .and_then(|v| v.split_once(':'))
        .is_some_and(|(machine, lane)| identifier(machine, 16) && identifier(lane, 16))
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
pub fn sample_set_id(value: &str) -> bool {
    identifier(value, 32)
}

// eci_jobs.py: def _apply(jobs, entry)
pub fn valid_job_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// eci_jobs.py: def __init__(self, state_dir, *, policy=CLOSED, **options)
pub fn valid_path(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

#[derive(Clone)]
pub struct Policy {
    pub gate: Arc<dyn Fn() -> Result<bool, JobError> + Send + Sync>,
    pub allowed_targets: BTreeSet<String>,
    pub max_wall_budget_s: Value,
    pub default_wall_budget_s: Value,
}

impl Default for Policy {
    // eci_jobs.py: def __init__(self, gate=_closed, allowed_targets=(), max_wall_budget_s=None, default_wall_budget_s=None)
    fn default() -> Self {
        Self {
            gate: Arc::new(|| Ok(closed())),
            allowed_targets: BTreeSet::new(),
            max_wall_budget_s: Null,
            default_wall_budget_s: Null,
        }
    }
}

impl Policy {
    // eci_jobs.py: def __init__(self, gate=_closed, allowed_targets=(), max_wall_budget_s=None, default_wall_budget_s=None)
    pub fn new(targets: &Value, max: &Value, default: &Value) -> Result<Self, JobError> {
        let invalid = || JobError::new("ValueError", "allowed targets must be registry lane ids");
        let allowed_targets = match targets {
            Array(items) => {
                for item in items {
                    if matches!(item, Array(_) | Value::Object(_)) {
                        return Err(JobError::new(
                            "TypeError",
                            format!(
                                "unhashable type: '{}'",
                                crate::inference_stats::type_name(item)
                            ),
                        ));
                    }
                }
                items
                    .iter()
                    .map(|v| match v {
                        Value::String(id) => id
                            .as_str()
                            .filter(|id| registry_id(id))
                            .map(str::to_owned)
                            .ok_or_else(invalid),
                        _ => Err(invalid()),
                    })
                    .collect::<Result<_, _>>()?
            }
            Value::Object(entries)
                if entries
                    .iter()
                    .all(|(k, _)| k.as_str().is_some_and(registry_id)) =>
            {
                entries
                    .iter()
                    .map(|(k, _)| k.as_str().expect("registry id").to_owned())
                    .collect()
            }
            Value::String(t) if t.is_empty() => BTreeSet::new(),
            Value::String(_) | Value::Object(_) => return Err(invalid()),
            _ => {
                return Err(JobError::new(
                    "TypeError",
                    format!(
                        "'{}' object is not iterable",
                        crate::inference_stats::type_name(targets)
                    ),
                ))
            }
        };
        for value in [max, default] {
            if value != &Null && budget(value).is_none() {
                return Err(JobError::new(
                    "ValueError",
                    "a wall budget must be a short exact positive decimal string",
                ));
            }
        }
        if let Some(wanted) = budget(default) {
            if budget(max).is_none_or(|cap| wanted.compare(&cap).is_gt()) {
                return Err(JobError::new(
                    "ValueError",
                    "default wall budget must not exceed the maximum",
                ));
            }
        }
        Ok(Self {
            allowed_targets,
            max_wall_budget_s: max.clone(),
            default_wall_budget_s: default.clone(),
            ..Self::default()
        })
    }

    // eci_jobs.py: def gate_open(self)
    pub fn gate_open(&self) -> bool {
        catch_exception((self.gate)()).unwrap_or(false)
    }
}

// eci_jobs.py: def gate_open(self)
fn catch_exception<T>(result: Result<T, JobError>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => match error.class {
            "KeyboardInterrupt" | "SystemExit" | "GeneratorExit" | "BaseException"
            | "BaseExceptionGroup" => panic!("{}: {error}", error.class),
            _ => None,
        },
    }
}

// eci_jobs.py: def _invalid(message)
fn invalid(message: &'static str) -> Refused {
    Refused::new("invalid_request", message)
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn allowed(value: &Value, keys: &[&str]) -> bool {
    matches!(value, Value::Object(entries) if entries.iter().all(|(k,_)| k.as_str().is_some_and(|s| keys.contains(&s))))
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn normalize_facts(supplied: &Value) -> JobResult<Value> {
    if !allowed(supplied, FACT_FIELDS) {
        return Err(invalid("facts has unexpected fields."));
    }
    let mut facts = Value::Object(Vec::new());
    for &key in FACT_FIELDS {
        let value = get(supplied, key);
        if value == &Null {
            continue;
        }
        let valid = match key {
            "model_sha256" => fast::sha(value, false).is_ok(),
            "quantization" => adapter::quantization_name(value) == *value,
            k if INTEGER_FACTS.contains(&k) => {
                fast::numeric(value, &num(1), None, false, true).is_ok()
            }
            "model_label" => adapter::model_name(value).is_ok(),
            _ => adapter::safe_text(value) == *value,
        };
        if !valid {
            return Err(invalid("facts must be short public descriptors, a public model label, sizes and a lowercase SHA-256."));
        }
        facts.set(key, value.clone());
    }
    Ok(facts)
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
pub fn normalize_request(request: &Value, policy: &Policy) -> JobResult<Value> {
    if !allowed(request, REQUEST_FIELDS) {
        return Err(invalid("Request has missing or unexpected fields."));
    }
    if REQUEST_FIELDS[..4]
        .iter()
        .any(|k| !matches!(get(request, k), Value::String(_)))
    {
        return Err(invalid(
            "Request needs submission_id, target, model_id and sample_set as text.",
        ));
    }
    if !at(request, "submission_id").as_str().is_some_and(|id| {
        (8..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }) {
        return Err(invalid(
            "submission_id must be 8 to 64 letters, digits, underscores or hyphens.",
        ));
    }
    if !at(request, "target").as_str().is_some_and(registry_id) {
        return Err(invalid("target must be a registry lane id."));
    }
    if !at(request, "sample_set")
        .as_str()
        .is_some_and(sample_set_id)
    {
        return Err(invalid("sample_set must be a configured sample set id."));
    }
    let range =
        invalid("model_id, count, max_tokens or request_timeout_s is outside the allowed range.");
    adapter::model_name(at(request, "model_id")).map_err(|_| range)?;
    let integer = |key, default, low, high| {
        let v = request.get(key).cloned().unwrap_or_else(|| num(default));
        fast::numeric(&v, &num(low), Some(&num(high)), false, true).map_err(|_| range)?;
        Ok::<_, Refused>(v)
    };
    let count = integer("count", DEFAULT_COUNT, 1, MAX_COUNT)?;
    let tokens = integer(
        "max_tokens",
        adapter::DEFAULT_MAX_TOKENS as usize,
        adapter::MIN_MAX_TOKENS as usize,
        MAX_MAX_TOKENS,
    )?;
    let timeout = integer(
        "request_timeout_s",
        DEFAULT_REQUEST_TIMEOUT_S,
        1,
        MAX_REQUEST_TIMEOUT_S,
    )?;
    let thinking = request
        .get("disable_thinking")
        .unwrap_or(const { &Bool(false) });
    if !matches!(thinking, Bool(_)) {
        return Err(invalid("disable_thinking must be true or false."));
    }
    let wall = request
        .get("wall_budget_s")
        .unwrap_or(&policy.default_wall_budget_s);
    if wall == &Null {
        return Err(Refused::new(
            "budget_required",
            "A wall budget is required and no default is decided.",
        ));
    }
    let wanted = budget(wall).ok_or_else(|| {
        invalid("wall_budget_s must be an exact positive decimal string of at most 32 characters.")
    })?;
    if budget(&policy.max_wall_budget_s).is_none_or(|cap| wanted.compare(&cap).is_gt()) {
        return Err(Refused::new(
            "budget_refused",
            "The wall budget exceeds the decided maximum, or no maximum is decided.",
        ));
    }
    let facts = normalize_facts(request.get("facts").unwrap_or(&Value::Object(vec![])))?;
    let mut normalized = subset(request, "submission_id target model_id sample_set");
    for (key, value) in [
        ("count", count),
        ("max_tokens", tokens),
        ("wall_budget_s", wall.clone()),
        ("request_timeout_s", timeout),
        ("disable_thinking", thinking.clone()),
        ("facts", facts),
    ] {
        normalized.set(key, value);
    }
    Ok(normalized)
}

// eci_jobs.py: def job_id_for(request)
pub fn job_id_for(request: &Value) -> String {
    fast::digest(&Value::object(vec![
        ("kind", s("agiw_check_job")),
        ("request", request.clone()),
    ]))[..32]
        .to_owned()
}

// eci_jobs.py: def review_digest(job_id, attempt, request)
pub fn review_digest(job_id: &str, attempt: usize, request: &Value) -> String {
    fast::digest(&Value::object(vec![
        ("kind", s("agiw_check_job_review")),
        ("job_id", s(job_id)),
        ("attempt", num(attempt)),
        ("request", request.clone()),
    ]))
}

// eci_jobs.py: def default_plan_size(files, count)
pub fn default_plan_size(files: &[PathBuf], count: &Value) -> Result<Value, JobError> {
    let data = adapter::load_datasets(files).map_err(|e| JobError::new(e.class, e.message))?;
    let plan = fast::make_plan(&data, count, &s(fast::PLAN_VERSION), &Null)?;
    Ok(num(array(at(&plan, "benchmarks"))
        .iter()
        .map(|spec| array(at(spec, "item_ids")).len())
        .sum()))
}

pub type ShouldStop<'a> = dyn Fn() -> Option<&'static str> + 'a;
pub type Progress<'a> = dyn Fn(&Value, &Value) + 'a;
pub type Runner =
    dyn Fn(&Value, &ShouldStop<'_>, &Progress<'_>) -> Result<Value, JobError> + Send + Sync;

// eci_jobs.py: def adapter_runner(spec, should_stop, progress)
pub fn adapter_runner(
    spec: &Value,
    should_stop: &ShouldStop<'_>,
    _progress: &Progress<'_>,
) -> Result<Value, JobError> {
    adapter_runner_with(spec, should_stop, adapter::run)
}

// eci_jobs.py: def adapter_runner(spec, should_stop, progress)
pub(crate) fn job_path(value: &Value) -> Result<PathBuf, JobError> {
    crate::python_str::fsencode_with_message(&posix_path::pure_text(pytext(value)))
        .map(PathBuf::from)
        .map_err(|(_, message)| JobError::new("UnicodeEncodeError", message))
}

// eci_jobs.py: def adapter_runner(spec, should_stop, progress)
pub fn adapter_runner_with(
    spec: &Value,
    should_stop: &ShouldStop<'_>,
    run: impl FnOnce(&Value, &Value, &[PathBuf], &Path, &Value) -> adapter::AdapterResult<Value>,
) -> Result<Value, JobError> {
    if should_stop().is_some() {
        return Err(JobError::new("Stopped", ""));
    }
    let files: Vec<_> = array(at(spec, "sample_files"))
        .iter()
        .map(job_path)
        .collect::<Result<_, _>>()?;
    let mut options = subset(spec, "count max_tokens");
    options.set("timeout", at(spec, "request_timeout_s").clone());
    for &key in &["wall_budget_s", "disable_thinking"] {
        options.set(key, at(spec, key).clone());
    }
    for &key in FACT_FIELDS {
        options.set(key, get(at(spec, "facts"), key).clone());
    }
    run(
        at(spec, "base_url"),
        at(spec, "model_id"),
        &files,
        &job_path(at(spec, "output_dir"))?,
        &options,
    )
    .map_err(|e| JobError::new(e.class, e.message))
}

// eci_jobs.py: def _bound(record, request)
pub fn bound(record: &Value, request: &Value) -> bool {
    let facts = at(request, "facts");
    let declared = get(facts, "model_sha256");
    let tokens = get(at(record, "runtime_settings"), "max_tokens");
    let plan = at(record, "plan");
    let model = at(record, "model");
    at(plan, "items_per_benchmark") == at(request, "count")
        && at(plan, "wall_budget_s") == at(request, "wall_budget_s")
        && at(model, "name")
            == facts
                .get("model_label")
                .unwrap_or_else(|| at(request, "model_id"))
        && matches!(tokens, Value::Integer(_))
        && tokens == at(request, "max_tokens")
        && (declared == &Null || at(model, "file_sha256") == declared)
}

// eci_jobs.py: def _utc_now()
pub fn utc_now() -> Civil {
    civil_time::now()
}

// eci_jobs.py: def _stamp(now)
pub fn stamp(now: &dyn Fn() -> Civil) -> Value {
    s(now().iso())
}

// eci_jobs.py: def _reason(text)
pub fn reason(value: &Value) -> &str {
    match value.as_str() {
        Some(v)
            if (1..=200).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" .,:;()_/'-".contains(&b)) =>
        {
            v
        }
        _ => "unspecified",
    }
}

// eci_jobs.py: def _lock_file(stream)
pub fn lock_file(stream: &File) -> bool {
    stream.try_lock().is_ok()
}
