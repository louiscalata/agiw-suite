use crate::argparse::{self, ArgumentParser, Help, Kind, Parsed};
use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::{fleet_jev, json_bytes, mem_guard_common, posix_path, sha256};
use agiw_posix_sys::{O_NOFOLLOW, O_NONBLOCK};
use std::ffi::OsStr;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const LIMIT: u64 = 65536;
pub const SOURCE_LIMIT: u64 = 4 * 1024 * 1024;
pub const JOB_KIND: &str = "agiw.windows.job-receipt.v1";
pub const JOB_SCHEMA_VERSION: i128 = 2;
pub const OUTCOMES: [&str; 3] = ["COMPLETED", "FAILED", "BLOCKED"];
pub const ROUTE_FIELDS: [&str; 3] = ["worker", "preanalysis", "reason"];
const OFFLINE_KIND: &str = "agiw.windows.offline-evidence.v1";
const UNREADABLE: &str = "input-unreadable-unsafe-or-malformed";

pub use crate::fleet_state::FleetError as Error;

// windows_worker_receipt_check.py: def read_regular(path, limit)
fn invalid(message: &str) -> Error {
    Error {
        code: "VALUEERROR",
        message: message.to_owned(),
    }
}

// windows_worker_receipt_check.py: def read_regular(path, limit)
pub(crate) fn path_error(error: std::io::Error, path: &Path) -> Error {
    let (code, message) = mem_guard_common::io_error_parts(&error, Some(path));
    Error { code, message }
}

// windows_worker_receipt_check.py: def valid_route(route, expected_worker, program=None)
pub(crate) fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(crate::fleet_state::text)
}

// windows_worker_receipt_check.py: def valid_route(route, expected_worker, program=None)
pub fn valid_route(
    root: &Path,
    route: &Value,
    expected_worker: impl Into<json::PyStr>,
    program: Option<&Value>,
) -> bool {
    let Value::Object(fields) = route else {
        return false;
    };
    if route.get("worker").and_then(Value::as_pystr) != Some(&expected_worker.into()) {
        return false;
    }
    match (
        text(route.get("preanalysis")),
        text(route.get("reason")),
        fields.len(),
    ) {
        (Some("local"), Some("strict-local"), 3) => true,
        (Some("local"), Some("jev-not-applicable"), 3) => text(program) == Some("repo-patch"),
        (Some("jev"), Some("jev-preanalyzed"), 4) => route.get("jev").is_some_and(|jev| {
            fleet_jev::valid_evidence(root, jev, program.unwrap_or(&Value::Null))
        }),
        _ => false,
    }
}

// windows_worker_receipt_check.py: def valid_commit(value)
fn lower_hex(value: Option<&Value>, size: usize) -> bool {
    text(value).is_some_and(|s| {
        s.len() == size
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

// windows_worker_receipt_check.py: def valid_commit(value)
pub fn valid_commit(value: &Value) -> bool {
    lower_hex(Some(value), 40)
}

// windows_worker_receipt_check.py: def identity(s, windows=None)
pub fn identity(s: &Metadata, windows: bool) -> Vec<i128> {
    let ns = |sec: i64, nsec: i64| i128::from(sec) * 1_000_000_000 + i128::from(nsec);
    let mut result = vec![
        s.dev().into(),
        s.ino().into(),
        s.size().into(),
        ns(s.mtime(), s.mtime_nsec()),
    ];
    if !windows {
        result.push(ns(s.ctime(), s.ctime_nsec()));
    }
    result
}

// windows_worker_receipt_check.py: def read_regular(path, limit)
pub fn read_regular(path: &(impl json::text::Text + ?Sized), limit: u64) -> Result<Vec<u8>, Error> {
    let path = crate::python_str::fsencode_with_message(path)
        .map_err(|(code, message)| Error { code, message })?;
    let path = posix_path::absolute_path(Path::new(&path))
        .map_err(|(code, message)| Error { code, message })?;
    let stat = |p: &Path| fs::symlink_metadata(p).map_err(|error| path_error(error, p));
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if current.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(invalid("embedded null byte"));
        }
        if stat(&current)?.is_symlink() {
            return Err(invalid("linked-path"));
        }
    }
    let before = stat(&path)?;
    if !before.is_file() || before.len() > limit {
        return Err(invalid("unsafe-file"));
    }
    let error = |e| path_error(e, &path);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&path)
        .map_err(error)?;
    let start = file.metadata().map_err(error)?;
    let mut raw = Vec::new();
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(error)?;
    let end = file.metadata().map_err(error)?;
    let id = identity(&start, false);
    if !start.is_file()
        || raw.len() as u64 > limit
        || identity(&before, false) != id
        || id != identity(&end, false)
        || id != identity(&stat(&path)?, false)
    {
        return Err(invalid("changed-file"));
    }
    Ok(raw)
}

// windows_worker_receipt_check.py: def parse_receipt(raw)
fn parse_error((code, message): (&'static str, String)) -> Error {
    match code {
        "OBJECT_PAIRS_HOOK" => invalid("duplicate-field"),
        "PARSE_CONSTANT" => invalid("nonfinite-json"),
        _ => Error { code, message },
    }
}

// windows_worker_receipt_check.py: def parse_receipt(raw)
pub fn parse_receipt(raw: &[u8]) -> Result<Value, Error> {
    json_bytes::decode_with_message(raw, json::LOADS_UNIQUE_FINITE).map_err(parse_error)
}

// windows_worker_receipt_check.py: def parse_receipt(raw)
pub fn parse_text(raw: &str) -> Result<Value, Error> {
    json::decode_with_message(raw, json::LOADS_UNIQUE_FINITE, false).map_err(parse_error)
}

// windows_worker_receipt_check.py: def number(v)
pub fn number(value: &Value) -> bool {
    crate::machine_state::finite_number(value)
}

// windows_worker_receipt_check.py: def _job_evidence_problem(receipt, now)
fn integer(s: &str) -> PyInt {
    PyInt::from_digits(s.starts_with('-'), s.trim_start_matches('-'))
}

// windows_worker_receipt_check.py: def evaluate(receipt, *, expected_model, now, actual_digest=None, expected_digest=None)
fn age(now: &Value, stamp: &Value) -> Option<f64> {
    if !number(now) || !number(stamp) {
        return None;
    }
    if let (Value::Integer(n), Value::Integer(s)) = (now, stamp) {
        return Some(
            integer(n)
                .sub(&integer(s))
                .lexeme()
                .parse()
                .expect("int difference"),
        );
    }
    Some(mem_guard_common::number(Some(now))? - mem_guard_common::number(Some(stamp))?)
}

// windows_worker_receipt_check.py: def _job_evidence_problem(receipt, now)
fn earlier(finished: &Value, started: &Value) -> bool {
    match (finished, started) {
        (Value::Integer(x), Value::Float(y)) => integer(x) < PyInt::from_f64(y.ceil()),
        (Value::Float(x), Value::Integer(y)) => PyInt::from_f64(x.floor()) < integer(y),
        _ => age(finished, started).expect("finite times") < 0.0,
    }
}

// windows_worker_receipt_check.py: def _job_identity_problem(receipt, expected_worker, expected_model, job_id)
fn bounded(value: Option<&Value>, limit: usize) -> bool {
    value
        .and_then(Value::as_pystr)
        .is_some_and(|s| !s.is_empty() && s.len() <= limit)
}

// windows_worker_receipt_check.py: def evaluate(receipt, *, expected_model, now, actual_digest=None, expected_digest=None)
pub fn evaluate(
    receipt: &Value,
    expected_model: &Value,
    now: &Value,
    actual_digest: Option<&Value>,
    expected_digest: Option<&Value>,
) -> Value {
    let digest = match expected_digest {
        None | Some(Value::Null) => "NOT_CHECKED",
        Some(_) if !lower_hex(expected_digest, 64) => "INVALID_BASELINE",
        Some(_) if matches!(actual_digest, None | Some(Value::Null)) => "SOURCE_NOT_READ",
        Some(_) if expected_digest == actual_digest => "MATCH",
        Some(_) => "MISMATCH",
    };
    let mut result = Value::object(vec![
        ("kind", Value::string(OFFLINE_KIND)),
        ("admission", Value::Bool(false)),
        ("nativeExecution", Value::string("NOT_RUN")),
        ("transportIdentity", Value::string("UNVERIFIED")),
        ("workerDeployment", Value::string("UNVERIFIED")),
        ("observerOnly", Value::Bool(false)),
        ("heartbeatClaim", Value::string("INVALID")),
        ("exactModelAdvertised", Value::Bool(false)),
        ("workerVersionClaimPresent", Value::Bool(false)),
        ("localSourceDigest", Value::string(digest)),
    ]);
    if text(receipt.get("scope")) == Some("local-observer") || receipt.contains_key("workerVersion")
    {
        result.set("observerOnly", Value::Bool(true));
        result.set("heartbeatClaim", Value::string("OBSERVER_NOT_WORKER_PROOF"));
        return result;
    }
    if receipt.get("schema_version") != Some(&Value::integer(1)) {
        return result;
    }
    let Some(age) = receipt.get("updated_unix").and_then(|s| age(now, s)) else {
        return result;
    };
    let claim = if !(0.0..=30.0).contains(&age) {
        "STALE_OR_FUTURE"
    } else if text(receipt.get("status")) != Some("running") {
        "NOT_RUNNING"
    } else {
        let exact = matches!(receipt.get("models"),Some(Value::Array(models)) if models.len()<=64 && models.iter().all(|m|bounded(Some(m),200)) && models.contains(expected_model));
        let version = text(receipt.get("worker_version")).is_some_and(|s| {
            (1..=16).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        });
        result.set("exactModelAdvertised", Value::Bool(exact));
        result.set("workerVersionClaimPresent", Value::Bool(version));
        "FRESH_RUNNING_CLAIM_ONLY"
    };
    result.set("heartbeatClaim", Value::string(claim));
    result
}

// windows_worker_receipt_check.py: def _job_identity_problem(receipt, expected_worker, expected_model, job_id)
pub fn job_identity_problem<T: Into<json::PyStr>>(
    receipt: &Value,
    expected_worker: T,
    expected_model: Option<T>,
    job_id: Option<T>,
) -> Option<&'static str> {
    let expected_worker = expected_worker.into();
    let model = receipt.get("model");
    let rid = receipt.get("job_id");
    if text(receipt.get("kind")) != Some(JOB_KIND)
        || receipt.get("schema_version") != Some(&Value::integer(JOB_SCHEMA_VERSION))
    {
        Some("SCHEMA_INVALID")
    } else if expected_worker.is_empty()
        || receipt.get("worker_id").and_then(Value::as_pystr) != Some(&expected_worker)
    {
        Some("worker-mismatch")
    } else if !bounded(rid, 200) {
        Some("job-invalid")
    } else if job_id.is_some_and(|id| rid.and_then(Value::as_pystr) != Some(&id.into())) {
        Some("job-mismatch")
    } else if !bounded(model, 200) {
        Some("model-invalid")
    } else if expected_model
        .is_some_and(|name| model.and_then(Value::as_pystr) != Some(&name.into()))
    {
        Some("model-mismatch")
    } else if !text(receipt.get("outcome")).is_some_and(|s| OUTCOMES.contains(&s)) {
        Some("outcome-invalid")
    } else {
        None
    }
}

// windows_worker_receipt_check.py: def _job_provenance_problem(receipt, expected_worker)
pub fn job_provenance_problem(
    root: &Path,
    receipt: &Value,
    expected_worker: impl Into<json::PyStr>,
) -> Option<&'static str> {
    let Some(route) = receipt.get("route") else {
        return Some("ROUTE_MISSING");
    };
    if !valid_route(root, route, expected_worker, receipt.get("program")) {
        return Some("ROUTE_INVALID");
    }
    match receipt.get("workerCommit") {
        Some(Value::Null) => None,
        Some(c) if valid_commit(c) => None,
        _ => Some("WORKER_COMMIT_INVALID"),
    }
}

// windows_worker_receipt_check.py: def _job_evidence_problem(receipt, now)
pub fn job_evidence_problem(receipt: &Value, now: Option<&Value>) -> Option<&'static str> {
    if receipt.get("reportStored") != Some(&Value::Bool(true)) {
        return Some("report-not-stored");
    }
    if !text(receipt.get("runId"))
        .is_some_and(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    {
        return Some("run-id-invalid");
    }
    if !lower_hex(receipt.get("reportSha256"), 64) {
        return Some("sha-invalid");
    }
    if !bounded(receipt.get("reportPath"), 4096) {
        return Some("report-path-invalid");
    }
    let (Some(started), Some(finished)) =
        (receipt.get("started_unix"), receipt.get("finished_unix"))
    else {
        return Some("timestamps-invalid");
    };
    if !number(started) || !number(finished) || earlier(finished, started) {
        return Some("timestamps-invalid");
    }
    if now
        .and_then(|n| age(n, finished))
        .is_some_and(|age| !(-1.0..=300.0).contains(&age))
    {
        return Some("stale");
    }
    None
}

// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
pub fn validate_job_receipt<T: Copy + Into<json::PyStr>>(
    root: &Path,
    receipt: &Value,
    expected_worker: T,
    expected_model: Option<T>,
    job_id: Option<T>,
    now: Option<&Value>,
) -> Value {
    let reason = if matches!(receipt, Value::Object(_)) {
        job_identity_problem(receipt, expected_worker, expected_model, job_id)
            .or_else(|| job_provenance_problem(root, receipt, expected_worker))
            .or_else(|| job_evidence_problem(receipt, now))
    } else {
        Some("not-object")
    };
    let mut result = Value::object(vec![
        ("kind", Value::string(JOB_KIND)),
        ("valid", Value::Bool(reason.is_none())),
        ("reason", reason.map_or(Value::Null, Value::string)),
    ]);
    if reason.is_none() {
        result.set(
            "outcome",
            receipt.get("outcome").expect("validated outcome").clone(),
        );
        result.set(
            "report_path",
            receipt.get("reportPath").expect("validated path").clone(),
        );
    }
    result
}

// windows_worker_receipt_check.py: def main(argv=None)
pub fn parser(prog: &str) -> ArgumentParser {
    let mut p = ArgumentParser::new(
        prog,
        Some(
            "Bounded offline/native-local evidence checker; never connects, dispatches or admits.",
        ),
    );
    let mode = p.add_argument(&["--mode"], Kind::Store);
    mode.choices = Some(vec!["heartbeat".into(), "job".into()]);
    mode.default = Some(argparse::Value::Str("heartbeat".into()));
    mode.help =
        Help::Text("heartbeat (default) or a saved job receipt from agiw.windows_worker".into());
    let receipt = p.add_argument(&["--receipt"], Kind::Store);
    receipt.required = true;
    receipt.help =
        Help::Text("Explicit saved heartbeat or job receipt file, never a live queue".into());
    p.add_argument(&["--expected-model"], Kind::Store).required = true;
    for (arg, help) in [
        (
            "--expected-worker",
            "Required in job mode: worker id the receipt must name",
        ),
        (
            "--job-id",
            "Optional job id the receipt must name (job mode)",
        ),
        (
            "--worker-source",
            "Optional explicit local worker source file",
        ),
        (
            "--expected-sha256",
            "Independent trusted baseline digest, not a receipt value",
        ),
    ] {
        p.add_argument(&[arg], Kind::Store).help = Help::Text(help.into());
    }
    p
}

// windows_worker_receipt_check.py: def _emit(text)
fn emit(value: &Value, sort_keys: bool, code: u8) -> Parsed {
    let stdout = json::dumps(
        value,
        json::Dumps {
            sort_keys,
            ..json::DUMPS_DEFAULT_SORTED
        },
    ) + "\n";
    Parsed::Exit {
        code,
        stdout,
        stderr: String::new(),
    }
}

// windows_worker_receipt_check.py: def main(argv=None)
pub fn main(root: &Path, argv: &[impl AsRef<OsStr>], prog: &str, columns: Option<&str>) -> Parsed {
    main_with(
        root,
        argv,
        prog,
        columns,
        read_regular,
        crate::remote_machines::wall_time,
    )
}

// agiw/windows_worker_receipt_check.py: def main(argv=None)
pub fn main_with(
    root: &Path,
    argv: &[impl AsRef<OsStr>],
    prog: &str,
    columns: Option<&str>,
    mut read: impl FnMut(&json::PyStr, u64) -> Result<Vec<u8>, Error>,
    clock: impl FnOnce() -> f64,
) -> Parsed {
    let parser = parser(prog);
    let args: Vec<_> = argv
        .iter()
        .map(|arg| crate::python_str::fsdecode(arg.as_ref()))
        .collect();
    let parsed = parser.parse_py_args(&args, columns);
    let Parsed::Namespace(args) = parsed else {
        return parsed;
    };
    let job = args["mode"].as_str() == Some("job");
    let worker = args["expected_worker"]
        .as_pystr()
        .cloned()
        .unwrap_or_default();
    if job && worker.is_empty() {
        return Parsed::Exit {
            code: 2,
            stdout: String::new(),
            stderr: format!(
                "{}{prog}: error: --expected-worker is required with --mode job\n",
                parser.format_usage(argparse::terminal_columns(columns))
            ),
        };
    }
    let model = args["expected_model"].as_pystr();
    let receipt = args["receipt"]
        .as_pystr()
        .ok_or_else(|| invalid(UNREADABLE))
        .and_then(|path| read(path, LIMIT))
        .and_then(|bytes| parse_receipt(&bytes));
    if job {
        let Ok(receipt) = receipt else {
            return emit(
                &Value::object(vec![
                    ("kind", Value::string(JOB_KIND)),
                    ("valid", Value::Bool(false)),
                    ("reason", Value::string(UNREADABLE)),
                ]),
                false,
                2,
            );
        };
        let result = validate_job_receipt(
            root,
            &receipt,
            &worker,
            model,
            args["job_id"].as_pystr(),
            None,
        );
        return emit(
            &result,
            true,
            u8::from(result.get("valid") != Some(&Value::Bool(true))),
        );
    }
    if let Err(error) = &receipt {
        if error.code == "RECURSIONERROR" {
            return Parsed::Exit {
                code: 1,
                stdout: String::new(),
                stderr: format!("RecursionError: {}\n", error.message),
            };
        }
    }
    let actual = receipt
        .as_ref()
        .ok()
        .and_then(|_| args["worker_source"].as_pystr())
        .filter(|s| !s.is_empty())
        .map(|path| read(path, SOURCE_LIMIT).map(|raw| Value::string(sha256::hexdigest(&raw))))
        .transpose();
    let (Ok(receipt), Ok(actual)) = (receipt, actual) else {
        return emit(
            &Value::object(vec![
                ("kind", Value::string(OFFLINE_KIND)),
                ("admission", Value::Bool(false)),
                ("status", Value::string("NOT_RUN")),
                ("reason", Value::string(UNREADABLE)),
            ]),
            false,
            2,
        );
    };
    let expected = args["expected_sha256"].as_pystr().map(Value::string);
    emit(
        &evaluate(
            &receipt,
            &model.map_or(Value::Null, Value::string),
            &Value::Float(clock()),
            actual.as_ref(),
            expected.as_ref(),
        ),
        true,
        0,
    )
}
