use crate::argparse::{self, ArgumentParser, Kind, Parsed};
use crate::fleet::{self, REQUEST_MODES, RESPONSE_FORMATS, WORKERS};
use crate::fleet_jev::{DUMPS, TASKS};
use crate::fleet_routing_plan::{plan, WorkerEvidence};
pub use crate::fleet_state::FleetError as PilotError;
use crate::fleet_state::{equal, text};
use crate::free_pool_lane::{which_text, CS_PATH};
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{int_in, number_in, schema_one};
use crate::python_str::{
    decimal_value, fsdecode, fsencode, fsencode_with_message, isspace, repr, strip,
};
use crate::url_split::urlsplit;
use crate::windows_worker_receipt_check::{path_error, valid_route};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use Value::{Array, Bool, Float, Integer, Null, Object};
pub const PIN: &str = "be7a5c99338947baf130bc0d0364eef12cbef5cb";
pub const PROGRAMS: [&str; 3] = [
    "nisi-smoke.mjs",
    "tiny-arithmetic.mjs",
    "tiny-extraction.mjs",
];
pub const DEFAULT_MODEL_TIMEOUT_S: i64 = 30;
pub const MAX_MODEL_TIMEOUT_S: i64 = 900;
pub const MIN_MAX_TOKENS: usize = 16;
pub const MAX_MAX_TOKENS: usize = 4096;
pub const COMPLETION_CONSTRAINTS: [&str; 2] = ["grammar", "json-schema"];
type Result<T> = std::result::Result<T, PilotError>;

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn refused(message: &str) -> PilotError {
    PilotError {
        code: fleet::REFUSED,
        message: message.into(),
    }
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn field<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.get(k).unwrap_or(const { &Null })
}

// fleet_local_pilot.py: def _stage_lines(report)
fn items(v: &Value) -> &[Value] {
    match v {
        Array(rows) => rows,
        _ => &[],
    }
}

// fleet_local_pilot.py: def emit(text, file=None)
pub fn emit(text: &str) -> String {
    format!("{text}\n")
}

// fleet_local_pilot.py: def redirect_request(self, *args)
pub fn redirect_request() -> PilotError {
    refused("REDIRECT_REFUSED")
}

// fleet_local_pilot.py: def node_binary()
fn configured_tool(env: &Value, key: &str, name: &str) -> Option<PyStr> {
    env.get(key)
        .and_then(Value::as_pystr)
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            which_text(
                name,
                env.get("PATH")
                    .and_then(Value::as_pystr)
                    .unwrap_or(&CS_PATH.into()),
            )
        })
}

// fleet_local_pilot.py: def node_binary()
pub fn node_binary(env: &Value, windows: bool) -> Result<PyStr> {
    if let Some(tool) = configured_tool(env, "AGIW_NODE", "node") {
        return Ok(tool);
    }
    if !windows {
        for dir in ["~/.local/bin", "/opt/homebrew/bin", "/usr/local/bin"] {
            let folder = crate::posix_path::try_expanduser_text(
                &dir.into(),
                env.get("HOME").and_then(Value::as_pystr),
            )
            .expect("fixed folder");
            let Ok(path) = fsencode(&(folder + "/node")) else {
                continue;
            };
            let path = Path::new(&path);
            if path.is_file() && agiw_posix_sys::access_executable(path) {
                return Ok(fsdecode(path.as_os_str()));
            }
        }
    }
    Err(refused("NODE_NOT_FOUND"))
}

// fleet_local_pilot.py: def endpoint(value)
pub fn endpoint(value: &str) -> Result<String> {
    let u = urlsplit(value).map_err(|code| PilotError {
        code,
        message: "Invalid IPv6 URL".into(),
    })?;
    let invalid = || refused("LOOPBACK_ENDPOINT_REQUIRED");
    if u.scheme != "http"
        || u.hostname().as_deref() != Some("127.0.0.1")
        || u.username().is_some_and(|v| !v.is_empty())
        || u.password().is_some_and(|v| !v.is_empty())
        || !u.query.is_empty()
        || !u.fragment.is_empty()
        || u.path != "/v1/chat/completions"
    {
        return Err(invalid());
    }
    let port = u
        .port()
        .map_err(|code| {
            let raw = u
                .netloc
                .rsplit('@')
                .next()
                .unwrap()
                .split_once(':')
                .unwrap()
                .1;
            let message = if raw.bytes().all(|c| c.is_ascii_digit()) {
                "Port out of range 0-65535".into()
            } else {
                format!("Port could not be cast to integer value as {}", repr(raw))
            };
            PilotError { code, message }
        })?
        .filter(|p| *p != 0)
        .ok_or_else(invalid)?;
    Ok(format!("http://127.0.0.1:{port}"))
}

// fleet_local_pilot.py: def get(url)
pub fn get(
    url: &str,
    open: impl FnOnce(&str, u64, usize) -> Result<(u16, Vec<u8>)>,
) -> Result<Value> {
    let (status, data) = open(url, 2, 65537)?;
    if (300..400).contains(&status) {
        return Err(redirect_request());
    }
    if status != 200 {
        return Err(refused("HEALTH_HTTP"));
    }
    if data.len() > 65536 {
        return Err(refused("METADATA_CAP"));
    }
    crate::json_bytes::decode_with_message(&data, json::LOADS)
        .map_err(|(code, message)| PilotError { code, message })
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn parse_json(s: &str) -> Result<Value> {
    json::loads_with_message(s).map_err(|message| PilotError {
        code: json::decode(s, json::LOADS).expect_err("invalid input"),
        message,
    })
}

// fleet_local_pilot.py: def _model_ids(items, loaded_only)
pub fn model_ids(rows: &[Value], loaded_only: bool) -> Result<Vec<PyStr>> {
    let ids: Vec<_> = rows
        .iter()
        .filter(|item| {
            if loaded_only {
                lmstudio_resident(item)
            } else {
                item.get("status")
                    .is_none_or(|status| text(field(status, "value")) == Some("loaded"))
            }
        })
        .filter_map(|m| m.get("id").and_then(Value::as_pystr))
        .filter(|id| (1..=200).contains(&id.len()))
        .cloned()
        .collect();
    if ids.len() > 64 {
        return Err(refused("MODELS_CAP"));
    }
    Ok(ids)
}

// fleet_local_pilot.py: def detect_models(base_url, getter=get)
pub fn detect_models(
    base: &str,
    mut getter: impl FnMut(&str) -> Result<Value>,
) -> Result<(Vec<PyStr>, &'static str)> {
    let llama = llama_healthy(base, &mut getter);
    catalog(base, getter, llama)
}

fn llama_healthy(base: &str, mut getter: impl FnMut(&str) -> Result<Value>) -> bool {
    getter(&format!("{base}/health")).is_ok_and(|v| v.get("status").and_then(text) == Some("ok"))
}

fn catalog(
    base: &str,
    mut getter: impl FnMut(&str) -> Result<Value>,
    llama: bool,
) -> Result<(Vec<PyStr>, &'static str)> {
    let (data, fallback) = match llama.then(|| getter(&format!("{base}/v1/models"))) {
        Some(Ok(data)) => (data, false),
        _ => (
            getter(&format!("{base}/api/v0/models")).map_err(|_| refused("MODELS_UNAVAILABLE"))?,
            true,
        ),
    };
    let Some(Array(rows)) = data.get("data") else {
        return Err(refused("MODELS_INVALID"));
    };
    Ok((
        model_ids(rows, fallback)?,
        if fallback {
            "lm-studio"
        } else {
            "llama-server"
        },
    ))
}

// fleet_local_pilot.py: def _lmstudio_loaded(item, model)
pub fn lmstudio_loaded(item: &Value, model: &str) -> bool {
    item.get("id").and_then(text) == Some(model) && lmstudio_resident(item)
}

fn lmstudio_resident(item: &Value) -> bool {
    item.get("state").and_then(text) == Some("loaded")
        && matches!(item.get("loaded_context_length"),Some(Integer(n)) if n!="0"&&!n.starts_with('-'))
}

// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn require_dict(value: &Value) -> Result<()> {
    if let Err(crate::inference_stats::StatsError::AttributeError(message)) =
        crate::inference_stats::record(value)
    {
        return Err(PilotError {
            code: "ATTRIBUTEERROR",
            message,
        });
    }
    Ok(())
}

// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn ready(now: f64) -> WorkerEvidence {
    WorkerEvidence {
        observed_at: now,
        local_model_ready: true,
        authenticated: true,
        lease_available: true,
        busy: false,
    }
}

// fleet_local_pilot.py: def readiness(url, model, getter=get)
pub fn readiness(
    url: &str,
    model: &str,
    mut getter: impl FnMut(&str) -> Result<Value>,
    clock: impl FnOnce() -> f64,
) -> Result<WorkerEvidence> {
    let base = endpoint(url)?;
    if llama_healthy(&base, &mut getter) {
        let (models, _) = catalog(&base, &mut getter, true)?;
        if !models.iter().any(|m| m == model) {
            return Err(refused("MODEL_NOT_VERIFIED"));
        }
        let slots = getter(&format!("{base}/slots"))?;
        if items(&slots).is_empty() {
            return Err(refused("IDLE_NOT_VERIFIED"));
        }
        for slot in items(&slots) {
            require_dict(slot)?;
            if slot.get("is_processing") != Some(&Bool(false)) {
                return Err(refused("IDLE_NOT_VERIFIED"));
            }
        }
    } else {
        let catalog =
            getter(&format!("{base}/api/v0/models")).map_err(|_| refused("HEALTH_NOT_OK"))?;
        let Some(Array(rows)) = catalog.get("data") else {
            return Err(refused("HEALTH_NOT_OK"));
        };
        if !rows.iter().any(|item| lmstudio_loaded(item, model)) {
            return Err(refused("MODEL_NOT_VERIFIED"));
        }
    }
    Ok(ready(clock()))
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn read_config(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).map_err(|e| path_error(e, path))?;
    parse_json(
        &crate::python_str::utf8_decode(&bytes).map_err(|message| PilotError {
            code: "UNICODEDECODEERROR",
            message,
        })?,
    )
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn read_router_config(root: &Path, path: Option<&Path>) -> Result<Value> {
    match path {
        Some(path) if !path.as_os_str().is_empty() => read_config(path),
        _ => read_config(&root.join(fleet::ROUTER_CONFIG)),
    }
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
pub fn lane_defaults(root: &Path, worker: &str, path: Option<&Path>) -> Result<Value> {
    lane_from_config(&read_router_config(root, path)?, worker)
}

// agiw-orchestrator-mcp f2f1a65, src/fleet.rs: pub fn lane_defaults(name: &str)
pub(crate) fn bundled_lane_defaults(worker: &str) -> Result<Value> {
    const ROUTER: &str = include_str!("../../../preview-pilot/fleet-workers.json");
    lane_from_config(&parse_json(ROUTER)?, worker)
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn lane_from_config(config: &Value, worker: &str) -> Result<Value> {
    let empty = Object(Vec::new());
    let lanes = config.get("lanes").unwrap_or(&empty);
    let lane = lanes.get(worker).unwrap_or(&empty);
    if !matches!(lanes, Object(_)) || !matches!(lane, Object(_)) {
        return Err(refused("ROUTER_CONFIG_INVALID"));
    }
    Ok(lane.clone())
}

// fleet_local_pilot.py: def model_timeout_s(worker_id, value=None)
fn chosen(
    root: &Path,
    worker: &str,
    value: Option<&Value>,
    key: &str,
    default: Value,
) -> Result<Value> {
    match value {
        None | Some(Null) => Ok(lane_defaults(root, worker, None)?
            .get(key)
            .cloned()
            .unwrap_or(default)),
        Some(v) => Ok(v.clone()),
    }
}

// fleet_local_pilot.py: def model_timeout_s(worker_id, value=None)
pub fn model_timeout_s(root: &Path, worker: &str, value: Option<&Value>) -> Result<i64> {
    let v = chosen(
        root,
        worker,
        value,
        "model_timeout_s",
        Value::integer(DEFAULT_MODEL_TIMEOUT_S.into()),
    )?;
    number_in(Some(&v), 1.0, MAX_MODEL_TIMEOUT_S as f64)
        .map(|v| v as i64)
        .ok_or_else(|| refused("MODEL_TIMEOUT_INVALID"))
}

// fleet_local_pilot.py: def max_tokens(worker_id, value=None)
pub fn max_tokens(root: &Path, worker: &str, value: Option<&Value>) -> Result<Value> {
    let v = chosen(root, worker, value, "max_tokens", Null)?;
    if v != Null && int_in(Some(&v), MIN_MAX_TOKENS as i128, MAX_MAX_TOKENS as i128).is_none() {
        return Err(refused("MAX_TOKENS_INVALID"));
    }
    Ok(v)
}

// fleet_local_pilot.py: def response_format(worker_id, value=None), fleet_router_client.py: def _response_format(name, value)
pub fn response_format(root: &Path, worker: &str, value: Option<&Value>) -> Result<Value> {
    let v = chosen(root, worker, value, "response_format", Null)?;
    if v != Null {
        fleet::lane_choice(root, worker, Some(&v), "response_format", &RESPONSE_FORMATS)
            .map_err(|_| refused("RESPONSE_FORMAT_INVALID"))?
    }
    Ok(v)
}

// fleet_local_pilot.py: def request_mode(worker_id, value=None), fleet_router_client.py: def _request_mode(name, value)
pub fn request_mode(root: &Path, worker: &str, value: Option<&Value>) -> Result<Value> {
    let v = chosen(root, worker, value, "request_mode", Null)?;
    if v == Null {
        return Ok(Value::string("chat"));
    }
    fleet::lane_choice(root, worker, Some(&v), "request_mode", &REQUEST_MODES)
        .map_err(|_| refused("REQUEST_MODE_INVALID"))?;
    Ok(v)
}

// fleet_local_pilot.py: def completion_settings(worker_id)
pub fn completion_settings(root: &Path, worker: &str) -> Result<Value> {
    let lane = lane_defaults(root, worker, None)?;
    let mut out = Object(Vec::new());
    for (k, name, code) in [
        (
            "completion_prefill",
            "completionPrefill",
            "COMPLETION_PREFILL_INVALID",
        ),
        ("prompt_suffix", "promptSuffix", "PROMPT_SUFFIX_INVALID"),
    ] {
        let value = field(&lane, k);
        if value == &Null {
            continue;
        }
        if !text(value).is_some_and(|s| {
            s.len() <= 160 && s.bytes().all(|c| c == 10 || (32..=126).contains(&c))
        }) {
            return Err(refused(code));
        }
        out.set(name, value.clone());
    }
    let constraint = field(&lane, "completion_constraint");
    if constraint != &Null {
        if !text(constraint).is_some_and(|s| COMPLETION_CONSTRAINTS.contains(&s)) {
            return Err(refused("COMPLETION_CONSTRAINT_INVALID"));
        }
        out.set("completionConstraint", constraint.clone());
    }
    Ok(out)
}

// fleet_local_pilot.py: def sanitize_text(value, limit=200)
fn redaction_char(point: u32) -> char {
    char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER)
}

// fleet_local_pilot.py: def sanitize_text(value, limit=200)
fn redact_labels(chars: &[u32]) -> Vec<u32> {
    let folded: Vec<_> = chars
        .iter()
        .map(|&code| match redaction_char(code) {
            'İ' | 'ı' => 'i',
            'ſ' => 's',
            'K' => 'k',
            c => c.to_ascii_lowercase(),
        })
        .collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let label = [
            "bearer",
            "token",
            "apikey",
            "api-key",
            "api_key",
            "authorization",
            "password",
            "secret",
        ]
        .into_iter()
        .find(|s| {
            folded
                .get(at..at + s.len())
                .is_some_and(|v| v.iter().copied().eq(s.chars()))
        });
        if let Some(label) = label {
            let end = at + label.len();
            let mut next = end;
            while chars
                .get(next)
                .is_some_and(|&code| isspace(redaction_char(code)))
            {
                next += 1
            }
            let start = next;
            if matches!(
                chars.get(next).copied().map(redaction_char),
                Some(':' | '=')
            ) {
                next += 1;
                while chars
                    .get(next)
                    .is_some_and(|&code| isspace(redaction_char(code)))
                {
                    next += 1
                }
                if next == chars.len() {
                    next = start;
                }
            }
            if next < chars.len() {
                while next < chars.len() && !isspace(redaction_char(chars[next])) {
                    next += 1
                }
                out.extend_from_slice(&chars[at..end]);
                out.extend(json::text::codepoints(" [redacted]"));
                at = next;
                continue;
            }
        }
        out.push(chars[at]);
        at += 1;
    }
    out
}

// fleet_local_pilot.py: def sanitize_text(value, limit=200)
fn redact_paths(chars: &[u32], windows: bool) -> Vec<u32> {
    let at = |i: usize| redaction_char(chars[i]);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let offset = if windows
            && at(i).is_ascii_alphabetic()
            && chars.get(i + 1..i + 3) == Some(&[':' as u32, '\\' as u32])
        {
            3
        } else if !windows
            && at(i) == '/'
            && (i == 0 || isspace(at(i - 1)) || "'\"(=".contains(at(i - 1)))
        {
            1
        } else {
            0
        };
        if offset != 0 {
            let mut end = i + offset;
            while end < chars.len() && !isspace(at(end)) && !"'\"".contains(at(end)) {
                end += 1
            }
            if end > i + offset {
                out.extend(json::text::codepoints("[path]"));
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

// fleet_local_pilot.py: def sanitize_text(value, limit=200)
pub fn sanitize_text(value: impl Into<PyStr>, limit: usize) -> Option<PyStr> {
    let value = value.into();
    let mut chars = Vec::with_capacity(value.len());
    let mut previous = false;
    for c in value.codepoints() {
        if matches!(c, 0..=31 | 127) {
            if !previous {
                chars.push(' ' as u32)
            }
            previous = true;
        } else {
            previous = false;
            chars.push(c)
        }
    }
    let paths = redact_paths(&redact_paths(&redact_labels(&chars), true), false);
    let mut redacted = PyStr::new();
    let mut at = 0;
    while at < paths.len() {
        let start = at;
        while paths.get(at).is_some_and(|&point| {
            let c = redaction_char(point);
            c.is_ascii_alphanumeric() || "+/_=-".contains(c)
        }) {
            at += 1;
        }
        if at - start >= 24 {
            redacted.push_str("[redacted]")
        } else {
            for &point in &paths[start..at] {
                redacted.push_codepoint(point);
            }
        }
        if at < paths.len() {
            redacted.push_codepoint(paths[at]);
            at += 1
        }
    }
    let clean = json::text::take(&redacted.strip(), limit);
    (!clean.is_empty()).then_some(clean)
}

// fleet_local_pilot.py: def author_evidence(receipts)
pub fn author_evidence(receipts: &Value) -> Value {
    let mut out = Vec::new();
    for item in items(receipts).iter().take(4) {
        if !matches!(item, Object(_)) {
            continue;
        }
        let mut row = Object(Vec::new());
        for key in [
            "httpStatus",
            "finishReason",
            "errorName",
            "errorCode",
            "errorMessage",
            "serverMessage",
            "elapsedMs",
            "reportedModel",
            "requestedModel",
            "status",
            "timeoutMs",
            "disableThinking",
            "code",
            "outputSample",
            "preambleStripped",
            "maxOutputTokens",
            "responseFormat",
            "attempts",
            "responseFormatFallback",
            "fallbackHttpStatus",
            "fallbackServerMessage",
            "requestMode",
            "templateRender",
            "stopType",
            "tokensPredicted",
            "constraint",
            "constraintFallback",
        ] {
            let v = field(item, key);
            let accepted = match key {
                "httpStatus" | "timeoutMs" | "maxOutputTokens" | "attempts"
                | "fallbackHttpStatus" | "tokensPredicted" => matches!(v, Integer(_)),
                "disableThinking" => matches!(v, Bool(_)),
                "elapsedMs" => matches!(v, Integer(_) | Float(_) | Bool(_)),
                _ => matches!(v, Value::String(_)),
            };
            if accepted {
                row.set(
                    key,
                    match v {
                        Value::String(s) => {
                            sanitize_text(s, if key == "outputSample" { 300 } else { 200 })
                                .map_or(Null, Value::String)
                        }
                        _ => v.clone(),
                    },
                )
            }
        }
        out.push(row)
    }
    Array(out)
}

// fleet_local_pilot.py: def _acceptance_criteria(program)
pub fn acceptance_criteria(root: &Path, program: &str) -> Vec<PyStr> {
    acceptance_criteria_at(program, &root.join(TASKS))
}

// fleet_local_pilot.py: def _acceptance_criteria(program)
pub fn acceptance_criteria_at(program: &str, path: &Path) -> Vec<PyStr> {
    match try_acceptance_criteria(program, path) {
        Ok(criteria) => criteria,
        Err(("RECURSIONERROR", message)) => panic!("RecursionError: {message}"),
        Err((code, message)) => panic!("{code}: {message}"),
    }
}

// fleet_local_pilot.py: def _acceptance_criteria(program)
fn try_acceptance_criteria(
    program: &str,
    path: &Path,
) -> std::result::Result<Vec<PyStr>, (&'static str, String)> {
    if program.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(bytes) = fs::read(path) else {
        return Ok(Vec::new());
    };
    let manifest = match crate::json_bytes::decode_with_message(&bytes, json::LOADS) {
        Ok(value) => value,
        Err(("VALUEERROR" | "JSONDECODEERROR" | "UNICODEDECODEERROR", _)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let criteria = field(
        field(field(&manifest, "tasks"), program),
        "acceptanceCriteria",
    );
    Ok(items(criteria)
        .iter()
        .take(8)
        .filter_map(|v| sanitize_text(v.as_pystr()?, 200))
        .collect())
}

// fleet_local_pilot.py: def _count(value)
pub fn count(value: &Value) -> Option<String> {
    match value {
        Array(rows) => Some(rows.len().to_string()),
        Integer(n) if !n.starts_with('-') => Some(n.clone()),
        _ => None,
    }
}

// fleet_local_pilot.py: def _stage_lines(report)
pub fn stage_lines(report: &Value) -> Vec<PyStr> {
    let mut out = Vec::new();
    for item in items(field(report, "stages")).iter().take(16) {
        let clean = |k, n| sanitize_text(field(item, k).as_pystr()?, n);
        let (Some(stage), Some(status)) = (clean("stage", 80), clean("status", 40)) else {
            continue;
        };
        let mut bits = vec![PyStr::from("stage ") + &stage + ": " + &status];
        let evidence = field(item, "evidence");
        for key in [
            "assertionsExecuted",
            "assertionsPassed",
            "failures",
            "findings",
        ] {
            if let Some(n) = count(field(evidence, key)) {
                bits.push(format!("{key}={n}").into())
            }
        }
        if let Some(summary) = field(evidence, "summary")
            .as_pystr()
            .and_then(|s| sanitize_text(s, 160))
        {
            bits.push(PyStr::from("summary: ") + &summary)
        }
        if let Some(first) = items(field(evidence, "failures")).first() {
            let raw = if matches!(first, Object(_)) {
                ["message", "reason", "name"]
                    .iter()
                    .map(|k| field(first, k))
                    .find(|v| v.truthy())
                    .unwrap_or(const { &Null })
            } else {
                first
            };
            if let Some(failure) = raw.as_pystr().and_then(|s| sanitize_text(s, 160)) {
                bits.push(PyStr::from("failure: ") + &failure)
            }
        }
        out.push(PyStr::join(&bits, " "));
    }
    out
}

// fleet_local_pilot.py: def _candidate_file_lines(report)
pub fn candidate_file_lines(report: &Value) -> Vec<PyStr> {
    items(field(field(report, "candidate"), "files"))
        .iter()
        .take(8)
        .filter_map(|row| {
            let name = text(field(row, "path"))?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return None;
            }
            Some(
                PyStr::from(format!("file {name}: "))
                    + &sanitize_text(field(row, "content").as_pystr()?, 300)?,
            )
        })
        .collect()
}

// fleet_local_pilot.py: def preview_run_failed(result)
pub fn preview_run_failed(result: &Value) -> bool {
    let report = field(result, "report");
    text(field(report, "outcome")) != Some("COMPLETED")
        || matches!(field(result,"childExitCode"),Integer(n) if n!="0")
        || items(field(report, "stages"))
            .iter()
            .any(|row| field(row, "status").as_pystr().is_some_and(|s| s != "PASS"))
}

// fleet_local_pilot.py: def apply_preview_post_verdict(record, result)
pub fn apply_preview_post_verdict(record: &Value, result: &Value) -> Value {
    let mut out = record.clone();
    if text(field(record, "status")) == Some("ok") && preview_run_failed(result) {
        out.set("verdict", Value::string("FLAGGED"))
    }
    out
}

// fleet_local_pilot.py: def preview_post_text(program, result)
pub fn preview_post_text(root: &Path, program: &str, result: &Value) -> PyStr {
    preview_lines(program, result, &acceptance_criteria(root, program))
}

// fleet_local_pilot.py: def preview_post_text(program, result)
pub(crate) fn try_preview_post_text(root: &Path, program: &str, result: &Value) -> Result<PyStr> {
    let criteria = try_acceptance_criteria(program, &root.join(TASKS))
        .map_err(|(code, message)| PilotError { code, message })?;
    let input = preview_lines(program, result, &criteria);
    fsencode_with_message(&input).map_err(|(code, message)| PilotError { code, message })?;
    Ok(input)
}

// fleet_local_pilot.py: def preview_post_text(program, result)
fn preview_lines(program: &str, result: &Value, criteria: &[PyStr]) -> PyStr {
    let report = field(result, "report");
    let mut parts = vec![PyStr::from(format!("program: {program}"))];
    parts.extend(criteria.iter().map(|s| PyStr::from("acceptance: ") + s));
    for key in ["outcome", "code"] {
        let line = if let Some(v) = field(report, key).as_pystr().filter(|s| !s.is_empty()) {
            PyStr::from(format!("{key}: "))
                + &sanitize_text(v, 200).unwrap_or_else(|| "None".into())
        } else {
            format!("{key}:").into()
        };
        parts.push(line);
    }
    if let Integer(code) = field(result, "childExitCode") {
        parts.push(format!("childExitCode: {code}").into())
    }
    parts.extend(candidate_file_lines(report));
    parts.extend(stage_lines(report));
    let raw = match field(result, "authorEvidence") {
        v @ Array(_) => v,
        _ => field(result, "authorReceipts"),
    };
    let evidence = author_evidence(raw);
    if evidence.truthy() {
        parts.push("authorEvidence:".into());
        parts.push(json::dumps(&evidence, json::DUMPS_DEFAULT_SORTED).into());
    }
    PyStr::join(&parts, "\n") + "\n"
}

// fleet_local_pilot.py: def _check_child_plan(data, route)
pub fn check_child_plan(data: &mut Value, route: &Value) -> Result<Option<&'static str>> {
    let Object(pairs) = data else {
        panic!("expected object")
    };
    let evidence = pairs
        .iter()
        .position(|(k, _)| k == "jevPlan")
        .map_or(Null, |i| pairs.remove(i).1);
    let invalid = || refused("JEV_PLAN_INVALID");
    if text(field(route, "preanalysis")) == Some("local") {
        if evidence != Null {
            return Err(invalid());
        }
        return Ok(None);
    }
    if text(field(data, "code")) == Some("JEV_PLAN_REFUSED")
        && field(data, "report") == &Null
        && schema_one(data.get("childExitCode"))
    {
        return Ok(Some("JEV_PLAN_REFUSED"));
    }
    let mut plan = Object(Vec::new());
    for k in ["plan", "confidence", "underspecified", "jevModel"] {
        let v = evidence.get(k).ok_or_else(invalid)?;
        if matches!(v, Bool(_)) || !equal(v, field(field(route, "jev"), k)) {
            return Err(invalid());
        }
        plan.set(k, v.clone());
    }
    let digest = text(field(&evidence, "requestSha256"))
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(invalid)?;
    plan.set(
        "jevModel",
        field(&evidence, "jevModel")
            .as_pystr()
            .and_then(|s| sanitize_text(s, 200))
            .map_or(Null, Value::String),
    );
    plan.set("requestSha256", Value::string(digest));
    data.set("jevPlan", plan);
    Ok(None)
}

// fleet_local_pilot.py: def known_workers(path=None)
pub fn known_workers(root: &Path, path: Option<&Path>) -> Result<Vec<String>> {
    let config = read_router_config(root, path)?;
    let workers = items(field(&config, "workers"));
    let mut names = Vec::new();
    let invalid = || refused("ROUTER_CONFIG_INVALID");
    if !schema_one(config.get("schemaVersion")) || workers.is_empty() {
        return Err(invalid());
    }
    for w in workers {
        let name = w
            .as_pystr()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?
            .to_owned();
        if names.contains(&name) {
            return Err(invalid());
        }
        names.push(name)
    }
    if names.len() != WORKERS.len() || !names.iter().all(|s| WORKERS.iter().any(|name| s == name)) {
        return Err(refused("ROUTER_CONFIG_MISMATCH"));
    }
    Ok(names
        .into_iter()
        .map(|s| s.into_string().expect("worker in WORKERS"))
        .collect())
}

// fleet_local_pilot.py: def check_worker_id(worker_id)
pub fn check_worker_id<'a>(root: &Path, worker_id: &'a str) -> Result<&'a str> {
    if !known_workers(root, None)?.iter().any(|s| s == worker_id) {
        return Err(refused("UNKNOWN_WORKER_ID"));
    }
    Ok(worker_id)
}

// fleet_local_pilot.py: def _local_route(evidence, source="agent", now=None, worker_id="m5-macbook-pro")
pub fn route(
    root: &Path,
    evidence: WorkerEvidence,
    source: &str,
    now: f64,
    worker_id: &str,
) -> Result<Value> {
    check_worker_id(root, worker_id)?;
    let local = plan(
        "local",
        "routine",
        &HashMap::from([(worker_id, evidence)]),
        &Null,
        now,
        source,
        false,
    )?;
    if local.worker != Some(worker_id) || local.preanalysis != "local" {
        return Err(refused(local.reason));
    }
    Ok(local.as_dict())
}

// fleet_local_pilot.py: def try_lock(handle)
pub fn try_lock(handle: &File) -> Result<&'static str> {
    match handle.try_lock() {
        Ok(()) => Ok("fcntl"),
        Err(fs::TryLockError::WouldBlock) => Err(refused("PREVIEW_ALREADY_RUNNING")),
        Err(fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(refused("PREVIEW_ALREADY_RUNNING"))
        }
        Err(fs::TryLockError::Error(e)) => Err(PilotError {
            code: fleet::io_error_code(e.kind()).unwrap_or("OSERROR"),
            message: e.to_string(),
        }),
    }
}

// fleet_local_pilot.py: def report_store_dir(path=None)
pub fn report_store_dir(path: &Path) -> PathBuf {
    create_store(path).expect("create report directory")
}

// fleet_local_pilot.py: def _inside(directory, path)
pub fn inside(directory: &Path, path: &Path) -> bool {
    path.canonicalize().is_ok_and(|p| p.starts_with(directory))
}

// fleet_local_pilot.py: def _verify_stored(store, data)
pub fn verify_stored(store: &Path, data: &Value) -> Result<Option<&'static str>> {
    let Some(report @ Object(_)) = data.get("report") else {
        return Ok(Some("REPORT_MISSING"));
    };
    if report.get("reportStored") != Some(&Bool(true)) {
        return Ok(Some("REPORT_NOT_STORED"));
    }
    let Some(path) = data
        .get("reportStorePath")
        .and_then(Value::as_pystr)
        .filter(|s| !s.is_empty())
    else {
        return Ok(Some("REPORT_PATH_MISSING"));
    };
    let Ok(encoded) = fsencode(path) else {
        return Ok(Some("REPORT_NOT_STORED"));
    };
    let path = Path::new(&encoded);
    if !inside(store, path) || !path.is_file() {
        return Ok(Some("REPORT_NOT_STORED"));
    }
    let Ok(written) = read_config(path) else {
        return Ok(Some("REPORT_UNREADABLE"));
    };
    require_dict(&written)?;
    if ["runId", "outcome"]
        .iter()
        .any(|k| !equal(field(&written, k), field(report, k)))
    {
        return Ok(Some("REPORT_MISMATCH"));
    }
    Ok(None)
}

// fleet_local_pilot.py: def git_binary()
pub fn git_binary(env: &Value) -> Result<PyStr> {
    configured_tool(env, "AGIW_GIT", "git").ok_or_else(|| refused("GIT_NOT_FOUND"))
}

// fleet_local_pilot.py: def clean_env()
pub fn clean_env(root: &Path, env: &Value, windows: bool) -> Value {
    let home = Value::string(fsdecode(root.join("empty-home").as_os_str()));
    let mut out = Value::object(vec![
        ("HOME", home.clone()),
        ("TMPDIR", home.clone()),
        ("PYTHONDONTWRITEBYTECODE", Value::string("1")),
    ]);
    if windows {
        let system = env
            .get("SYSTEMROOT")
            .and_then(Value::as_pystr)
            .cloned()
            .unwrap_or_else(|| r"C:\Windows".into());
        let sep = |c: &u32| matches!(c, 47 | 92);
        let end = system.len() - system.codepoints().rev().take_while(sep).count();
        let mut dirs = vec![system.slice(0, end) + r"\System32", system.clone()];
        for (key, tool) in [("AGIW_NODE", "node"), ("AGIW_GIT", "git")] {
            if let Some(path) = configured_tool(env, key, tool) {
                let end = path
                    .codepoints()
                    .rev()
                    .position(|c| sep(&c))
                    .map_or(0, |n| path.len() - n - 1);
                dirs.push(path.slice(0, end));
            }
        }
        out.set("PATH", Value::string(PyStr::join(&dirs, ";")));
        out.set("SYSTEMROOT", Value::string(system));
        for k in ["TEMP", "TMP", "USERPROFILE"] {
            out.set(k, home.clone())
        }
    } else {
        out.set("PATH", Value::string("/usr/bin:/bin:/usr/local/bin"))
    }
    out
}

// fleet_local_pilot.py: def _dirty_summary(porcelain)
pub fn dirty_summary(porcelain: impl Into<PyStr>) -> PyStr {
    let lines = porcelain.into().splitlines();
    let parts = lines
        .iter()
        .take(3)
        .map(|line| {
            let head = json::text::take(line, 3);
            let rest: PyStr = line.codepoints().skip(3).collect();
            if let Some(tail) = sanitize_text(rest, 80) {
                head + &tail
            } else {
                head
            }
        })
        .collect::<Vec<_>>();
    let mut summary = PyStr::join(&parts, "; ");
    if lines.len() > 3 {
        summary.push_str(&format!(" (+{} more)", lines.len() - 3))
    }
    summary
}

pub struct Command<'a> {
    pub argv: Vec<PyStr>,
    pub env: Value,
    pub cwd: Option<&'a Path>,
    pub timeout_s: i64,
    pub input: Option<String>,
}
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
pub struct Pilot<'a> {
    pub checkout: &'a Path,
    pub root: &'a Path,
    pub env: &'a Value,
    pub windows: bool,
    pub run: &'a mut dyn FnMut(Command<'_>) -> Result<Output>,
    pub getter: &'a mut dyn FnMut(&str) -> Result<Value>,
    pub clock: &'a dyn Fn() -> f64,
    pub time_ns: &'a dyn Fn() -> i128,
    pub node_versions: HashMap<PyStr, u64>,
}

// fleet_local_pilot.py: def integrity()
pub fn integrity(pilot: &mut Pilot<'_>) -> Result<&'static str> {
    let binary = git_binary(pilot.env)?;
    let mut env = clean_env(pilot.root, pilot.env, pilot.windows);
    env.set("GIT_CONFIG_NOSYSTEM", Value::string("1"));
    env.set(
        "GIT_CONFIG_GLOBAL",
        Value::string(if pilot.windows { "nul" } else { "/dev/null" }),
    );
    env.set("GIT_OPTIONAL_LOCKS", Value::string("0"));
    let mut git = |args: &[&str]| {
        let mut argv = vec![binary.clone()];
        if pilot.windows {
            argv.extend(["-c".into(), "core.autocrlf=true".into()])
        }
        argv.extend([
            "-C".into(),
            fsdecode(pilot.root.join("vendor/nisi-0.3.1").as_os_str()),
        ]);
        argv.extend(args.iter().map(PyStr::from));
        let output = (pilot.run)(Command {
            argv,
            env: env.clone(),
            cwd: None,
            timeout_s: 10,
            input: None,
        })?;
        if output.code != 0 {
            let reason = sanitize_text(&output.stderr, 160)
                .unwrap_or_else(|| output.code.to_string().into());
            return Err(refused(&format!(
                "NISI_GIT_FAILED: {}",
                reason.as_str().expect("UTF-8 stderr")
            )));
        }
        Ok(strip(&output.stdout).to_owned())
    };
    if git(&["rev-parse", "HEAD"])? != PIN {
        return Err(refused("NISI_PIN_MISMATCH"));
    }
    let dirty = git(&[
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ])?;
    if !dirty.is_empty() {
        return Err(refused(&format!(
            "NISI_CHECKOUT_DIRTY: {}",
            dirty_summary(&dirty).as_str().expect("UTF-8 git status")
        )));
    }
    Ok(PIN)
}

// fleet_local_pilot.py: def node_major(node_bin)
pub fn node_major(pilot: &mut Pilot<'_>, node_bin: &PyStr) -> Result<u64> {
    if let Some(n) = pilot.node_versions.get(node_bin) {
        return Ok(*n);
    }
    let unknown = || refused("NODE_VERSION_UNKNOWN");
    let output = (pilot.run)(Command {
        argv: vec![node_bin.into(), "--version".into()],
        env: clean_env(pilot.root, pilot.env, pilot.windows),
        cwd: None,
        timeout_s: 10,
        input: None,
    })
    .map_err(|_| unknown())?;
    let raw = strip(&output.stdout);
    if output.code != 0 || raw.contains('\n') {
        return Err(unknown());
    }
    let (major, tail) = raw
        .strip_prefix('v')
        .and_then(|v| v.split_once('.'))
        .ok_or_else(unknown)?;
    let (minor, patch) = tail.split_once('.').ok_or_else(unknown)?;
    if major.is_empty()
        || minor.is_empty()
        || !minor.chars().all(|c| decimal_value(c).is_some())
        || patch.chars().next().and_then(decimal_value).is_none()
    {
        return Err(unknown());
    }
    let n = major
        .chars()
        .try_fold(0u64, |n, c| {
            n.checked_mul(10)?.checked_add(u64::from(decimal_value(c)?))
        })
        .ok_or_else(unknown)?;
    pilot.node_versions.insert(node_bin.to_owned(), n);
    Ok(n)
}

// fleet_local_pilot.py: def net_flags(major, mode)
pub fn net_flags(major: u64, mode: &str) -> Result<Vec<String>> {
    if major < 22 {
        return Err(refused("NODE_TOO_OLD"));
    }
    Ok(if mode == "live" && major >= 25 {
        vec!["--allow-net".into()]
    } else {
        vec![]
    })
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
pub fn execute(
    pilot: &mut Pilot<'_>,
    mode: &str,
    url: &str,
    model: &str,
    options: &Value,
) -> Result<Value> {
    let root = pilot.checkout;
    let program = match options.get("program") {
        None => PROGRAMS[0],
        Some(v) => PROGRAMS
            .into_iter()
            .find(|p| v.as_pystr().is_some_and(|s| s == p))
            .ok_or_else(|| refused("PROGRAM_REFUSED"))?,
    };
    let default_worker = Value::string(WORKERS[0]);
    let worker = options.get("worker_id").unwrap_or(&default_worker);
    let provided = field(options, "route");
    if provided != &Null
        && !worker
            .as_pystr()
            .is_some_and(|name| valid_route(root, provided, name, Some(&Value::string(program))))
    {
        return Err(refused("ROUTE_REFUSED"));
    }
    let worker = text(worker).ok_or_else(|| refused("UNKNOWN_WORKER_ID"))?;
    check_worker_id(root, worker)?;
    let timeout = model_timeout_s(root, worker, options.get("timeout_s"))?;
    let tokens = max_tokens(root, worker, options.get("max_output_tokens"))?;
    let format = response_format(root, worker, options.get("response_format_mode"))?;
    let request = request_mode(root, worker, options.get("request_mode_value"))?;
    let mut completion = if text(&request) != Some("chat") {
        completion_settings(root, worker)?
    } else {
        Object(Vec::new())
    };
    let disable = options
        .get("disable_thinking")
        .unwrap_or(const { &Bool(false) });
    if !equal(disable, &Bool(true)) && !equal(disable, &Bool(false)) {
        return Err(refused("DISABLE_THINKING_INVALID"));
    }
    let base = endpoint(url)?;
    if !matches!(mode, "fixture" | "live") {
        return Err(refused("MODE_REFUSED"));
    }
    let path = report_store_path(pilot.root, options)?;
    let store = create_store(&path)?;
    let binary = match options.get("node").filter(|v| v.truthy()) {
        Some(v) => v
            .as_pystr()
            .ok_or_else(|| refused("NODE_VERSION_UNKNOWN"))?
            .clone(),
        None => node_binary(pilot.env, pilot.windows)?,
    };
    let net = net_flags(node_major(pilot, &binary)?, mode)?;
    let lock_path = pilot.root.join("pilot.lock");
    let lock = File::options()
        .create(true)
        .append(true)
        .read(true)
        .open(&lock_path)
        .map_err(|e| path_error(e, &lock_path))?;
    try_lock(&lock)?;
    integrity(pilot)?;
    let evidence = if mode == "fixture" {
        ready((pilot.clock)())
    } else {
        readiness(url, model, &mut *pilot.getter, pilot.clock)?
    };
    let local = route(
        root,
        evidence,
        options
            .get("source")
            .map_or(Some("agent"), text)
            .ok_or_else(|| PilotError {
                code: "VALUEERROR",
                message: "Unknown request source".into(),
            })?,
        (pilot.clock)(),
        worker,
    )?;
    let selected = if provided == &Null {
        local
    } else {
        provided.clone()
    };
    let mut cfg = Value::object(vec![
        ("mode", Value::string(mode)),
        ("endpoint", Value::string(url)),
        ("model", Value::string(model)),
        ("workerId", Value::string(worker)),
        ("modelTimeoutMs", Value::integer((timeout * 1000).into())),
        ("disableThinking", disable.clone()),
    ]);
    if tokens.truthy() {
        cfg.set("maxTokens", tokens.clone())
    }
    if format.truthy() {
        cfg.set("responseFormat", format.clone())
    }
    cfg.set("requestMode", request.clone());
    if let Object(pairs) = &mut completion {
        for (k, v) in pairs.drain(..) {
            cfg.set(&k, v)
        }
    }
    cfg.set("route", selected.clone());
    let store_text = fsdecode(store.as_os_str());
    cfg.set("reportStore", Value::string(&store_text));
    let mut argv = vec![binary, "--permission".into()];
    argv.extend(net.iter().map(PyStr::from));
    argv.extend([
        PyStr::from("--allow-fs-read=") + &fsdecode(pilot.root.as_os_str()),
        PyStr::from("--allow-fs-read=") + &store_text,
        PyStr::from("--allow-fs-write=") + &store_text,
        fsdecode(pilot.root.join(program).as_os_str()),
    ]);
    let output = (pilot.run)(Command {
        argv,
        env: clean_env(pilot.root, pilot.env, pilot.windows),
        cwd: Some(pilot.root),
        timeout_s: timeout + 30,
        input: Some(json::dumps(&cfg, DUMPS)),
    })?;
    let stderr = || sanitize_text(output.stderr.chars().take(300).collect::<String>(), 200);
    if output.stdout.is_empty() {
        return Err(refused(&format!(
            "NISI_CHILD_FAILED: {}",
            stderr().unwrap_or_default().as_str().expect("UTF-8 stderr")
        )));
    }
    let mut data = parse_json(&output.stdout)?;
    if !matches!(data, Object(_)) {
        return Err(refused("NISI_OUTPUT_INVALID"));
    }
    data.set("childExitCode", Value::integer(output.code.into()));
    let plan_failure = check_child_plan(&mut data, &selected)?;
    data.set("pin", Value::string(PIN));
    data.set("observedAt", Float((pilot.clock)()));
    data.set(
        "leaseScope",
        Value::string("preview-only; not a backend reservation"),
    );
    data.set(
        "authorEvidence",
        author_evidence(field(&data, "authorReceipts")),
    );
    data.set("modelTimeoutS", Value::integer(timeout.into()));
    data.set("disableThinking", disable.clone());
    data.set("maxTokens", tokens);
    data.set("responseFormat", format);
    data.set("requestMode", request);
    let permission = if net.is_empty() { "none" } else { "allow-net" };
    data.set(
        "netPermission",
        Value::string(format!("{permission}+guard:{}", &base[7..])),
    );
    if output.code != 0 && !output.stderr.is_empty() {
        data.set("childStderr", stderr().map_or(Null, Value::String))
    }
    let failure = match plan_failure {
        Some(code) => Some(code),
        None => verify_stored(&store, &data)?,
    };
    let mut report = match data.get("report") {
        Some(r @ Object(_)) => r.clone(),
        _ => Object(Vec::new()),
    };
    data.set("report", report.clone());
    data.set(
        "reportStored",
        Bool(report.get("reportStored") == Some(&Bool(true)) && failure.is_none()),
    );
    data.set("reportPath", field(&data, "reportStorePath").clone());
    data.set("runId", field(&report, "runId").clone());
    data.set("reportSha256", field(&report, "storedReportSha256").clone());
    if let Some(code) = failure {
        report.set("outcome", Value::string("BLOCKED"));
        report.set("code", Value::string(code));
        data.set("report", report);
    }
    Ok(data)
}

// fleet_local_pilot.py: def report_store_dir(path=None)
pub(crate) fn report_store_path(root: &Path, options: &Value) -> Result<PathBuf> {
    let Some(raw) = options.get("report_store").filter(|v| v.truthy()) else {
        return Ok(root.join("report-store"));
    };
    let name = raw.as_pystr().ok_or_else(|| PilotError {
        code: "TYPEERROR",
        message: format!(
            "argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",
            crate::inference_stats::type_name(raw)
        ),
    })?;
    fsencode_with_message(&crate::posix_path::pure_text(name))
        .map(PathBuf::from)
        .map_err(|(code, message)| PilotError { code, message })
}

// fleet_local_pilot.py: def report_store_dir(path=None)
pub(crate) fn create_store(path: &Path) -> Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .and_then(|()| path.canonicalize())
        .map_err(|e| crate::tool_programs::io_error(e, Some(path)))
}

// fleet_local_pilot.py: def main()
pub fn main(pilot: &mut Pilot<'_>, argv: &[String], prog: &str, columns: Option<&str>) -> Parsed {
    let mut p = ArgumentParser::new(prog, None);
    for (option, default) in [
        ("--mode", "fixture"),
        ("--endpoint", "http://127.0.0.1:8081/v1/chat/completions"),
        ("--model", "fixture-only"),
        ("--source", "agent"),
    ] {
        let action = p.add_argument(&[option], Kind::Store);
        action.default = Some(argparse::Value::Str(default.into()));
        if option == "--mode" {
            action.choices = Some(vec!["fixture".into(), "live".into()])
        }
    }
    p.add_argument(&["--report-store"], Kind::Store);
    let parsed = p.parse_args(argv, columns);
    let Parsed::Namespace(args) = parsed else {
        return parsed;
    };
    let arg = |k: &str| args[k].as_str().expect("default");
    let mode = arg("mode");
    let model = arg("model");
    let mut run = || -> Result<(u8, Value)> {
        if mode == "live" && matches!(model, "" | "fixture-only") {
            return Err(refused("MODEL_REQUIRED_IN_LIVE_MODE"));
        }
        let options = Value::object(vec![
            ("source", Value::string(arg("source"))),
            (
                "report_store",
                args["report_store"].as_str().map_or(Null, Value::string),
            ),
        ]);
        let data = execute(pilot, mode, arg("endpoint"), model, &options)?;
        let evidence = pilot.root.join("evidence");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&evidence)
            .map_err(|e| path_error(e, &evidence))?;
        let path = evidence.join(format!("{mode}-{}.json", (pilot.time_ns)()));
        fs::write(
            &path,
            emit(&json::dumps(
                &data,
                json::Dumps {
                    indent: Some(2),
                    separators: json::INDENTED,
                    sort_keys: false,
                },
            )),
        )
        .map_err(|e| path_error(e, &path))?;
        let outcome = field(field(&data, "report"), "outcome");
        let summary = Value::object(vec![
            ("outcome", outcome.clone()),
            ("mode", Value::string(mode)),
            (
                "modelCalls",
                data.get("modelCalls")
                    .ok_or_else(|| PilotError {
                        code: "KEYERROR",
                        message: "'modelCalls'".into(),
                    })?
                    .clone(),
            ),
            ("independentLLMReview", Bool(false)),
            ("evidence", Value::string(path.display().to_string())),
            ("reportStored", field(&data, "reportStored").clone()),
            ("reportPath", field(&data, "reportPath").clone()),
            ("runId", field(&data, "runId").clone()),
        ]);
        Ok((u8::from(text(outcome) != Some("COMPLETED")), summary))
    };
    let (code, obj) = match run() {
        Ok(result) => result,
        Err(e) if matches!(e.code, "KEYERROR" | "ATTRIBUTEERROR") => {
            let class = if e.code == "KEYERROR" {
                "KeyError"
            } else {
                "AttributeError"
            };
            return Parsed::Exit {
                code: 1,
                stdout: String::new(),
                stderr: format!("{class}: {}\n", e.message),
            };
        }
        Err(e) => (
            2,
            Value::object(vec![
                ("outcome", Value::string("BLOCKED")),
                ("reason", Value::string(e.message)),
            ]),
        ),
    };
    Parsed::Exit {
        code,
        stdout: emit(&json::dumps(&obj, DUMPS)),
        stderr: String::new(),
    }
}
