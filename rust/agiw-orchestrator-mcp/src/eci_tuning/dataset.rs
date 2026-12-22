use super::*;
use crate::python_str::{strip, utf8_decode};
use agiw_posix_sys::{openat_read, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::collections::BTreeSet;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Component;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

pub const MAX_DATASET_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DATASET_VIEW_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_DATASET_COMPARISON_PAIRS: usize = 2048;
pub const MAX_DATASET_RUNS: usize = 128;
pub const MAX_REJECTED_FAST_CHECKS_VIEW: usize = 32;
const DATASET_WAIT: Duration = Duration::from_millis(100);
const INVALID_PATH: &str = "Dataset directory must be an absolute path without parent segments.";
const INVALID_FILE: &str = "dataset.json must be a regular file, not a link.";
const INVALID_OPEN: &str =
    "dataset.json changed during validation or is not a regular file, not a link.";
const TOO_LARGE: &str = "Configured dataset exceeds the size limit.";
const TOO_MANY: &str = "Configured dataset exceeds the comparison limit; select fewer runs.";
const RUN_TOO_LARGE: &str = "Configured dataset exceeds the per-run size limit.";
const VIEW_TOO_LARGE: &str =
    "Configured dataset exceeds the response size limit; select fewer runs.";
const CHANGED: &str = "Configured dataset changed during validation; retry.";

pub type Fingerprint = (u64, u64, u64, i128, i128);
type View = (Value, BTreeSet<json::PyStr>);

// eci_tuning.py: def _unknown_dataset(reason, pending=False)
pub fn _unknown_dataset(reason: &str, pending: bool) -> Value {
    Value::object(vec![
        ("status", s("unknown")),
        (
            "dataset",
            Value::object(vec![
                ("status", s("unknown")),
                ("reason", s(reason)),
                ("pending", Value::Bool(pending)),
                ("as_of", Value::Null),
                ("ingested_at", Value::Null),
            ]),
        ),
    ])
}

// eci_tuning.py: def _fingerprint(info)
pub fn _fingerprint(info: &Metadata) -> Fingerprint {
    let ns = |seconds: i64, nanos: i64| i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    (
        info.dev(),
        info.ino(),
        info.len(),
        ns(info.mtime(), info.mtime_nsec()),
        ns(info.ctime(), info.ctime_nsec()),
    )
}

// eci_tuning.py: def _dataset_source(configured)
pub fn _dataset_source(configured: impl AsRef<Path>) -> Result<(PathBuf, Fingerprint)> {
    let configured = configured.as_ref();
    let directory = expanduser(configured)?;
    if configured.to_str().is_some_and(|s| strip(s).is_empty())
        || !directory.is_absolute()
        || directory.components().any(|c| c == Component::ParentDir)
    {
        return Err(Error::validation(INVALID_PATH));
    }
    if configured.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::new(
            "ValueError",
            "lstat: embedded null character in path",
        ));
    }
    let source = directory
        .canonicalize()
        .map_err(|e| Error::io(e, &directory))?
        .join("dataset.json");
    let info = source
        .symlink_metadata()
        .map_err(|e| Error::io(e, &source))?;
    if !info.is_file() || info.nlink() != 1 {
        return Err(Error::validation(INVALID_FILE));
    }
    if info.len() > MAX_DATASET_BYTES {
        return Err(Error::validation(TOO_LARGE));
    }
    Ok((source, _fingerprint(&info)))
}

// eci_tuning.py: def _read_dataset(source, expected)
fn open_dataset(source: &Path) -> Result<File> {
    let anchor = Path::new(if source.is_absolute() { "/" } else { "" });
    let mut parent = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK)
        .open(anchor)
        .map_err(|e| Error::io(e, anchor))?;
    let mut parts = source.iter().skip(1).peekable();
    while let Some(part) = parts.next() {
        parent = openat_read(&parent, part, parts.peek().is_some())
            .map_err(|e| Error::io(e, Path::new(part)))?;
    }
    Ok(parent)
}

// eci_tuning.py: def _read_dataset(source, expected)
fn check_comparison_limits(data: &Value) -> Result<()> {
    let Some(Value::Array(runs)) = data.get("runs") else {
        return Ok(());
    };
    let checks = match data.get("fast_checks") {
        Some(Value::Array(rows)) => rows.len(),
        Some(_) => return Ok(()),
        None => 0,
    };
    let computed = runs
        .iter()
        .filter(|row| get(row, "status") == &s("COMPUTED"))
        .count();
    let pairs = |n: usize| n * n.saturating_sub(1) / 2;
    if runs.len() + checks > MAX_DATASET_RUNS
        || pairs(computed) + pairs(checks) > MAX_DATASET_COMPARISON_PAIRS
    {
        return Err(Error::validation(TOO_MANY));
    }
    if runs
        .iter()
        .any(|row| json::dumps(row, json::DUMPS_DEFAULT_SORTED).len() > 65_536)
    {
        return Err(Error::validation(RUN_TOO_LARGE));
    }
    Ok(())
}

// eci_tuning.py: def _read_dataset(source, expected)
pub fn _read_dataset(source: &Path, expected: Fingerprint) -> Result<Value> {
    read_dataset_at(source, expected, MODULE_FRAMES + 1)
}

// eci_tuning.py: def _read_dataset(source, expected)
fn read_dataset_at(source: &Path, expected: Fingerprint, frames: usize) -> Result<Value> {
    let file = open_dataset(source)?;
    let metadata = || file.metadata().map_err(|e| Error::io(e, source));
    let info = metadata()?;
    if !info.is_file() || info.nlink() != 1 || _fingerprint(&info) != expected {
        return Err(Error::validation(INVALID_OPEN));
    }
    if info.len() > MAX_DATASET_BYTES {
        return Err(Error::validation(TOO_LARGE));
    }
    let mut payload = Vec::with_capacity(info.len() as usize);
    (&file)
        .take(MAX_DATASET_BYTES + 1)
        .read_to_end(&mut payload)
        .map_err(|e| Error::io(e, source))?;
    if payload.len() as u64 > MAX_DATASET_BYTES {
        return Err(Error::validation(TOO_LARGE));
    }
    if _fingerprint(&metadata()?) != expected {
        return Err(Error::validation(CHANGED));
    }
    drop(file);
    let text =
        utf8_decode(&payload).map_err(|message| Error::new("UnicodeDecodeError", message))?;
    let data = parse_json(&text, true)?;
    check_comparison_limits(&data)?;
    ingest_documents_at(&[(source, &data)], None, true, frames + 1)
}

// eci_tuning.py: def _data_view(data, origin)
fn rejected_view(data: &Value) -> Result<(Value, Value)> {
    let entries = match data.get("rejected_fast_checks") {
        None => &[][..],
        Some(Value::Array(entries)) => entries.as_slice(),
        Some(Value::String(text)) if text.is_empty() => &[],
        Some(value @ Value::String(_)) => std::slice::from_ref(value),
        Some(Value::Object(_)) => {
            return Err(Error::new(
                "KeyError",
                format!("slice(None, {MAX_REJECTED_FAST_CHECKS_VIEW}, None)"),
            ))
        }
        Some(other) => {
            return Err(Error::new(
                "TypeError",
                format!("'{}' object is not subscriptable", type_name(other)),
            ))
        }
    };
    let shown = entries
        .iter()
        .take(MAX_REJECTED_FAST_CHECKS_VIEW)
        .map(rejected_entry)
        .collect::<Result<Vec<_>>>()?;
    let mut note = match entries.len() {
        0 => "No fast-check record failed validation.".to_string(),
        1 => "1 fast-check record failed validation and is not ranked.".to_string(),
        n => format!("{n} fast-check records failed validation and are not ranked."),
    };
    if entries.len() > shown.len() {
        note.push_str(&format!(" Showing the first {}.", shown.len()));
    }
    Ok((Value::Array(shown), Value::string(note)))
}

// eci_tuning.py: def _data_view(data, origin)
pub fn _data_view(data: &Value, origin: &str) -> Result<Value> {
    data_view_at(data, origin, MODULE_FRAMES + 1)
}

// eci_tuning.py: def _data_view(data, origin)
fn data_view_at(data: &Value, origin: &str, frames: usize) -> Result<Value> {
    let runs = iter(required(mapping(data)?, "runs")?)?;
    let dataset = Value::object(vec![
        ("status", s(origin)),
        ("reason", Value::Null),
        ("pending", Value::Bool(false)),
        ("as_of", get(data, "as_of").clone()),
        (
            "ingested_at",
            if origin == "bundled" {
                Value::Null
            } else {
                get(data, "ingested_at").clone()
            },
        ),
    ]);
    let mut overlaps = Vec::new();
    for a in runs.iter() {
        if required(a, "comparability_class")? != &s("baseline_protocol") {
            continue;
        }
        for b in runs.iter() {
            if required(b, "comparability_class")? == &s("pipeline_configured")
                && equal(required(a, "model")?, required(b, "model")?)
                && overlap(a, b)?
            {
                overlaps.push(
                    py_str(required(a, "run_id")?)
                        + " / "
                        + &py_str(required(b, "run_id")?)
                        + ": 90% CIs overlap; no clean improvement.",
                );
            }
        }
    }
    let (shown, note) = rejected_view(data)?;
    let rankings = rank_at(data, frames + 1)?;
    let recommendation = recommend_at(data, frames + 1)?;
    let mut pending = Vec::new();
    for row in runs.iter() {
        if required(row, "status")? != &s("COMPUTED")
            || required(row, "eci_posterior_mean")? == &Value::Null
        {
            pending.push(row.clone());
        }
    }
    let cross_class = "Comparability classes are separate. Published Epoch scores belong to different artifacts. ";
    Ok(Value::object(vec![
        ("name", s("AGIW x ECI Model Tuning Tool")),
        ("schema_version", num(1)),
        ("dataset", dataset),
        ("rankings", rankings),
        ("recommendation", recommendation),
        ("pending", Value::Array(pending)),
        ("rejected_fast_checks", shown),
        ("rejected_fast_checks_note", note),
        (
            "cross_class_note",
            Value::string(json::PyStr::from(cross_class) + &json::PyStr::join(&overlaps, " ")),
        ),
    ]))
}

// eci_tuning.py: def _dataset_failure(error)
pub fn _dataset_failure(error: &Error) -> Value {
    let reason = match (error.class, error.message.as_str()) {
        ("FileNotFoundError", _) => "Configured dataset.json was not found.",
        (
            "ValidationError",
            Some(
                reason @ (INVALID_PATH | INVALID_FILE | INVALID_OPEN | TOO_LARGE | TOO_MANY
                | RUN_TOO_LARGE | VIEW_TOO_LARGE | CHANGED),
            ),
        ) => reason,
        (class, _) if error.is_os_error() || class.starts_with("Unicode") => {
            "Configured dataset could not be read."
        }
        _ => "Configured dataset is invalid; check normalized dataset schema and records.",
    };
    _unknown_dataset(reason, false)
}

struct DatasetJob {
    key: (PathBuf, Fingerprint),
    completed: OnceLock<View>,
}

struct DatasetState {
    cached: Option<Arc<DatasetJob>>,
    running: Option<Arc<DatasetJob>>,
}

static DATASET_STATE: Mutex<DatasetState> = Mutex::new(DatasetState {
    cached: None,
    running: None,
});
static READY: Condvar = Condvar::new();

// eci_tuning.py: def status(data=None)
fn view_with_ids(data: &Value, origin: &str, frames: usize) -> Result<View> {
    let view = data_view_at(data, origin, frames + 1)?;
    let mut ids = BTreeSet::new();
    for row in iter(required(data, "runs")?)?.iter() {
        let id = required(row, "run_id")?;
        if matches!(id, Value::Array(_) | Value::Object(_)) {
            return Err(Error::new(
                "TypeError",
                format!("unhashable type: '{}'", type_name(id)),
            ));
        }
        ids.insert(py_str(id));
    }
    Ok((view, ids))
}

// eci_tuning.py: def _configured_view(configured)
fn validated_view(source: &Path, identity: Fingerprint) -> Result<View> {
    const VALIDATE_FRAMES: usize = 4;
    let data = read_dataset_at(source, identity, VALIDATE_FRAMES + 1)?;
    let result = view_with_ids(&data, "configured", VALIDATE_FRAMES)?;
    ensure_finite(&result.0)?;
    if json::dumps(&result.0, json::DUMPS_DEFAULT_SORTED).len() > MAX_DATASET_VIEW_BYTES {
        return Err(Error::validation(VIEW_TOO_LARGE));
    }
    Ok(result)
}

// eci_tuning.py: def validate()
fn validate(job: Arc<DatasetJob>) {
    let (result, cacheable) = match validated_view(&job.key.0, job.key.1) {
        Ok(result) => (result, true),
        Err(error) => (
            (_dataset_failure(&error), BTreeSet::new()),
            !error.is_os_error(),
        ),
    };
    let mut state = DATASET_STATE.lock().unwrap();
    assert!(job.completed.set(result).is_ok());
    state.cached = cacheable.then_some(job);
    state.running = None;
    READY.notify_all();
}

// eci_tuning.py: def _configured_view(configured)
pub fn _configured_view(configured: impl AsRef<Path>) -> Result<View> {
    configured_view_with(configured.as_ref(), &DATASET_STATE, |worker| {
        std::thread::Builder::new()
            .name("eci-dataset-validation".to_string())
            .stack_size(crate::http::THREAD_STACK)
            .spawn(move || validate(worker))
            .map(drop)
    })
}

// eci_tuning.py: def _configured_view(configured)
fn configured_view_with(
    configured: &Path,
    jobs: &Mutex<DatasetState>,
    spawn: impl FnOnce(Arc<DatasetJob>) -> std::io::Result<()>,
) -> Result<View> {
    let key = match _dataset_source(configured) {
        Ok(key) => key,
        Err(error) => return Ok((_dataset_failure(&error), BTreeSet::new())),
    };
    let mut state = jobs.lock().unwrap();
    if let Some(cached) = state.cached.as_ref().filter(|job| job.key == key) {
        return Ok(cached.completed.get().unwrap().clone());
    }
    let job = if let Some(job) = &state.running {
        Arc::clone(job)
    } else {
        let job = Arc::new(DatasetJob {
            key: key.clone(),
            completed: OnceLock::new(),
        });
        state.running = Some(Arc::clone(&job));
        spawn(Arc::clone(&job))
            .map_err(|_| Error::new("RuntimeError", "can't start new thread"))?;
        job
    };
    let (state, _) = READY
        .wait_timeout_while(state, DATASET_WAIT, |_| job.completed.get().is_none())
        .unwrap();
    if job.key == key {
        if let Some(result) = job.completed.get() {
            return Ok(result.clone());
        }
    }
    if let Some(cached) = state.cached.as_ref().filter(|job| job.key == key) {
        return Ok(cached.completed.get().unwrap().clone());
    }
    Ok((
        _unknown_dataset("Dataset validation is in progress; retry shortly.", true),
        BTreeSet::new(),
    ))
}

// eci_tuning.py: def status(data=None)
fn project_policy(
    path: Option<&Path>,
    run_ids: &BTreeSet<json::PyStr>,
    root: &Path,
) -> Result<(Value, Value)> {
    let policy = read_policy_from(path, root)?;
    let mut routes = Value::Object(Vec::new());
    for (task, route) in pairs(at(&policy, "routes")) {
        if !matches!(task.as_str(), Some("general" | "reasoning" | "coding"))
            || !matches!(route, Value::Object(_))
        {
            continue;
        }
        let mut public = Value::object(
            [
                "model",
                "machine",
                "run_id",
                "status",
                "confidence",
                "eci",
                "basis",
            ]
            .into_iter()
            .map(|key| (key, get(route, key).clone()))
            .collect(),
        );
        let reason = match get(route, "run_id") {
            Value::Null if get(route, "status") == &s("PROVISIONAL") => {
                Some("Policy source run unknown.")
            }
            Value::Null => None,
            Value::String(id) if run_ids.contains(id) => None,
            id @ (Value::Object(_) | Value::Array(_)) => {
                return Err(Error::new(
                    "TypeError",
                    format!("unhashable type: '{}'", type_name(id)),
                ));
            }
            _ => Some("Policy source run not in the loaded dataset."),
        };
        if let Some(reason) = reason {
            public.set("status", s("UNKNOWN"));
            public.set("reason", s(reason));
        }
        routes.set(task, public);
    }
    Ok((at(&policy, "origin").clone(), routes))
}

pub use status_from as status_with;

// eci_tuning.py: def status(data=None)
pub fn status_from(
    data: Option<&Value>,
    configured: Option<&str>,
    policy: Option<&Path>,
    root: &Path,
) -> Result<Value> {
    status_paths(
        data,
        configured.map(Path::new),
        policy,
        root,
        MODULE_FRAMES + 1,
    )
}

// eci_tuning.py: def status(data=None)
pub(super) fn status_paths(
    data: Option<&Value>,
    configured: Option<&Path>,
    policy: Option<&Path>,
    root: &Path,
    frames: usize,
) -> Result<Value> {
    let (mut result, run_ids) = match (data, configured) {
        (Some(data), _) => view_with_ids(data, "supplied", frames)?,
        (None, Some(directory)) => {
            let (result, ids) = _configured_view(directory)?;
            if get(at(&result, "dataset"), "status") == &s("unknown") {
                return Ok(result);
            }
            (result, ids)
        }
        (None, None) => view_with_ids(
            &ingest_at(&[catalog(root)], None, false, utc_now, frames + 1)?,
            "bundled",
            frames,
        )?,
    };
    let (origin, reason, routes) = match project_policy(policy, &run_ids, root) {
        Ok((origin, routes)) => (origin, Value::Null, routes),
        Err(_) => (
            s("unreadable"),
            s("Saved policy could not be read or validated."),
            Value::Object(Vec::new()),
        ),
    };
    result.set(
        "policy",
        Value::object(vec![
            ("origin", origin),
            ("reason", reason),
            ("routes", routes),
            ("runtime_activation", s("NOT_APPLIED")),
            (
                "nisi_mac",
                Value::object(vec![("status", s("NOT_APPLIED"))]),
            ),
        ]),
    );
    result.set(
        "runtime_activation",
        Value::object(vec![
            ("status", s("NOT_APPLIED")),
            ("source_run_id", Value::Null),
        ]),
    );
    Ok(result)
}

// eci_tuning.py: def status(data=None)
pub fn status(data: Option<&Value>, root: &Path) -> Result<Value> {
    status_in(data, root, MODULE_FRAMES)
}

// eci_tuning.py: def status(data=None)
pub(crate) fn status_in(data: Option<&Value>, root: &Path, callers: usize) -> Result<Value> {
    let configured = std::env::var_os("AGIW_ECI_TUNING_DATASET_DIR");
    status_paths(
        data,
        configured.as_deref().map(Path::new),
        None,
        root,
        callers + 1,
    )
}

#[test]
// eci_tuning.py: def _configured_view(configured)
fn worker_start_refusal() {
    let home = crate::urandom::mkdtemp("eci-worker-")
        .unwrap()
        .canonicalize()
        .unwrap();
    std::fs::write(
        home.join("dataset.json"),
        r#"{"schema_version":1,"runs":[],"items":[]}"#,
    )
    .unwrap();
    let expected = std::process::Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../../tests/eci_tuning/worker.pyfragment"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &home)
        .current_dir(&home)
        .output()
        .unwrap();
    assert!(expected.status.success(), "{expected:?}");
    let jobs = Mutex::new(DatasetState {
        cached: None,
        running: None,
    });
    let error = configured_view_with(&home, &jobs, |_| Err(std::io::ErrorKind::WouldBlock.into()))
        .unwrap_err();
    let (pending, _) = configured_view_with(&home, &jobs, |_| panic!("retried")).unwrap();
    std::fs::remove_dir_all(home).unwrap();
    let view = json::dumps(&pending, json::DUMPS_COMPACT);
    assert_eq!(
        format!("{} {error}\n{view}\n", error.class).as_bytes(),
        expected.stdout
    );
}
