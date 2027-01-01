use crate::argparse::{self, ArgumentParser, Help, Kind, Parsed, Type};
use crate::fleet_state::{equal, FleetError};
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{encode, py_str};
use crate::orchestrator_http::RequestError;
use crate::windows_worker_receipt_check::{self as receipt, text};
use crate::{
    civil_time, fleet, fleet_jev::DUMPS, fleet_jev_task, fleet_local_pilot as pilot,
    fleet_repo_patch as patch, http, http_client, posix_path, python_str, urandom,
};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub use crate::fleet::load_token;

pub const PROGRAMS: [&str; 4] = [
    pilot::PROGRAMS[0],
    pilot::PROGRAMS[1],
    pilot::PROGRAMS[2],
    patch::PROGRAM,
];
pub const BODY_LIMIT: usize = 16 * 1024;
pub const JEV_LIMIT: usize = 4096;
type Result<T> = std::result::Result<T, FleetError>;

// windows_worker.py: def validate_bind(bind, allow_lan=False)
fn refused(reason: &str) -> FleetError {
    FleetError {
        code: "REFUSEDERROR",
        message: reason.to_owned(),
    }
}

// windows_worker.py: def validate_bind(bind, allow_lan=False)
pub fn validate_bind(bind: &Value, allow_lan: bool) -> Result<&PyStr> {
    let bind = bind
        .as_pystr()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refused("BIND_REFUSED"))?;
    if !allow_lan && bind != "::1" && bind != "localhost" && !bind.starts_with("127.") {
        return Err(refused("NON_LOOPBACK_BIND_REQUIRES_ALLOW_LAN"));
    }
    Ok(bind)
}

// windows_worker.py: def authorized(header, token)
pub fn authorized(header: Option<&str>, token: &[u8]) -> bool {
    header
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|s| http::compare_digest(s.as_bytes(), token))
}

// windows_worker.py: def _safe_name(value)
pub fn safe_name(value: impl Into<PyStr>) -> String {
    let value = value.into();
    if value.is_empty() {
        return "job".into();
    }
    value
        .codepoints()
        .take(80)
        .map(|code| {
            char::from_u32(code)
                .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
                .unwrap_or('_')
        })
        .collect()
}

// windows_worker.py: def _git_commit()
pub fn git_commit(root: &Path, services: &dyn Services) -> io::Result<Option<String>> {
    let Some(out) = services.git(
        &[
            "git",
            "-C",
            root.to_str().ok_or(io::ErrorKind::InvalidData)?,
            "rev-parse",
            "HEAD",
        ],
        ("GIT_OPTIONAL_LOCKS", "0"),
        5,
    )?
    else {
        return Ok(None);
    };
    if !out.is_ascii() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let out = python_str::universal_newlines(&out);
    Ok(Some(out.strip_suffix('\n').unwrap_or(&out).to_owned()))
}

// windows_worker.py: def _resolve_commit(lookup)
pub fn resolve_commit(lookup: impl FnOnce() -> io::Result<Option<String>>) -> Value {
    lookup()
        .ok()
        .flatten()
        .map(Value::string)
        .filter(receipt::valid_commit)
        .unwrap_or(Value::Null)
}

// windows_worker.py: def _validated_route(route, worker_id, program)
pub fn validated_route(
    root: &Path,
    route: &Value,
    worker_id: &str,
    program: Option<&Value>,
) -> Result<Value> {
    let bad = || refused("ROUTE_REFUSED");
    if !receipt::valid_route(root, route, worker_id, program) {
        return Err(bad());
    }
    let mut saved = Value::object(vec![]);
    for field in receipt::ROUTE_FIELDS {
        saved.set(field, route.get(field).ok_or_else(bad)?.clone());
    }
    if let Some(jev) = route.get("jev") {
        let encoded = encode(jev, false).map_err(|_| bad())?;
        if encoded.len() > JEV_LIMIT {
            return Err(bad());
        }
        saved.set("jev", receipt::parse_text(&encoded).map_err(|_| bad())?);
    }
    Ok(saved)
}

// windows_worker.py: def write_receipt(directory, receipt)
pub fn write_receipt(directory: &Path, receipt: &mut Value, now_ns: i128) -> Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| receipt::path_error(error, directory))?;
    let id = receipt.get("job_id").map_or_else(
        || "job".into(),
        |v| match v {
            Value::String(name) => safe_name(name),
            _ => safe_name(py_str(Some(v))),
        },
    );
    let path = directory.join(format!("{id}-{now_ns}.json"));
    let (tmp, mut file) = urandom::temporary(directory, ".receipt-", 238_328, |tmp| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(tmp)
    })
    .map_err(|error| match error {
        urandom::TempError::Entropy(e) => receipt::path_error(e, directory),
        urandom::TempError::Create(path, e) => receipt::path_error(e, &path),
        urandom::TempError::Exhausted => {
            receipt::path_error(io::ErrorKind::AlreadyExists.into(), directory)
        }
    })?;
    receipt.set(
        "receiptPath",
        Value::String(python_str::fsdecode(path.as_os_str())),
    );
    let install = || -> io::Result<()> {
        writeln!(file, "{}", json::dumps(receipt, json::DUMPS_DEFAULT_SORTED))?;
        file.flush()?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)
    };
    if let Err(error) = install() {
        if let Value::Object(fields) = receipt {
            fields.retain(|(name, _)| name != "receiptPath");
        }
        let _ = fs::remove_file(&tmp);
        return Err(receipt::path_error(error, &tmp));
    }
    Ok(path)
}

pub struct Analysis {
    pub bin: PyStr,
    pub timeout: Value,
    pub env: Value,
}

impl Analysis {
    // windows_worker.py: def __init__(self, worker_id, model, model_endpoint, receipt_dir, ...)
    pub fn analyzers<'a>(
        &'a self,
        run: &'a mut dyn FnMut(fleet_jev_task::Invocation<'_>) -> crate::process::SurrogateOutcome,
    ) -> fleet_jev_task::Analyzers<'a> {
        fleet_jev_task::make_analyzers(
            Some(&self.bin),
            &self.timeout,
            "python3",
            &self.env,
            cfg!(windows),
            run,
        )
    }
}

pub struct JobFailure {
    pub class: &'static str,
    pub message: String,
}

pub type JobResult = std::result::Result<Value, JobFailure>;

pub trait Services: Send + Sync {
    // windows_worker.py: def _git_commit()
    fn git(
        &self,
        args: &[&str],
        environment: (&str, &str),
        timeout: u64,
    ) -> io::Result<Option<String>>;
    // windows_worker.py: def ready(self)
    fn probe(&self, base_url: &str) -> Option<Value>;
    // windows_worker.py: def run_job(self, job)
    fn execute(&self, program: &str, kwargs: &Value) -> JobResult;
    // windows_worker.py: def run_job(self, job)
    fn repo_patch(&self, payload: &Value, kwargs: &Value, analysis: Option<&Analysis>)
        -> JobResult;
    // windows_worker.py: def run_job(self, job)
    fn jev(&self, request: fleet_jev_task::Invocation<'_>) -> crate::process::SurrogateOutcome;
    // windows_worker.py: def write_receipt(directory, receipt)
    fn system_time(&self) -> SystemTime {
        SystemTime::now()
    }
    // windows_worker.py: def write_receipt(directory, receipt)
    fn time_ns(&self) -> i128 {
        civil_time::unix_nanos(self.system_time())
    }
    // windows_worker.py: def run_job(self, job)
    fn time(&self) -> f64 {
        self.time_ns() as f64 / 1_000_000_000.0
    }
}

pub struct WorkerPaths<'a> {
    pub root: &'a Path,
    pub receipt_dir: &'a Path,
}

pub struct Worker {
    root: PathBuf,
    worker_id: String,
    model: String,
    endpoint: String,
    base_url: String,
    receipt_dir: PathBuf,
    report_store: Value,
    timeout: Value,
    use_patch_timeout: bool,
    disable_thinking: Value,
    tokens: Value,
    format: Value,
    mode: Value,
    allow_local_source: bool,
    analysis: Option<Analysis>,
    commit: Value,
    services: Arc<dyn Services>,
    busy: AtomicBool,
}

struct BusySlot<'a>(&'a AtomicBool);

impl Drop for BusySlot<'_> {
    // windows_worker.py: def run_job(self, job)
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// windows_worker.py: def _validate_job(self, job)
fn non_null<'a>(job: &'a Value, key: &str) -> Option<&'a Value> {
    job.get(key).filter(|v| **v != Value::Null)
}

// windows_worker.py: def run_job(self, job)
fn field(object: &Value, key: &str) -> Value {
    object.get(key).cloned().unwrap_or(Value::Null)
}

// windows_worker.py: def run_job(self, job)
fn clean(value: Option<impl Into<PyStr>>) -> Value {
    value
        .and_then(|s| pilot::sanitize_text(s, 200))
        .map_or(Value::Null, Value::String)
}

impl Worker {
    // windows_worker.py: def __init__(self, worker_id, model, model_endpoint, receipt_dir, ...)
    pub fn new(
        worker_id: &Value,
        model: &str,
        model_endpoint: &str,
        paths: WorkerPaths<'_>,
        options: &Value,
        env: &Value,
        services: Arc<dyn Services>,
    ) -> Result<Self> {
        let root = paths.root;
        let id = worker_id
            .as_pystr()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| refused("WORKER_ID_REQUIRED"))?;
        let id = id.as_str().ok_or_else(|| refused("UNKNOWN_WORKER_ID"))?;
        pilot::check_worker_id(root, id)?;
        let base_url = pilot::endpoint(model_endpoint)?;
        let configured = match non_null(options, "model_timeout_s") {
            Some(t) => Some(t.clone()),
            None => pilot::lane_defaults(root, id, None)?
                .get("model_timeout_s")
                .cloned(),
        };
        let default_timeout = Value::integer(pilot::DEFAULT_MODEL_TIMEOUT_S.into());
        let timeout = pilot::model_timeout_s(
            root,
            id,
            Some(configured.as_ref().unwrap_or(&default_timeout)),
        )?;
        let tokens = pilot::max_tokens(root, id, non_null(options, "max_tokens"))?;
        let format = pilot::response_format(root, id, non_null(options, "response_format"))?;
        let mode = pilot::request_mode(root, id, non_null(options, "request_mode"))?;
        if text(Some(&mode)) != Some("chat") {
            pilot::completion_settings(root, id)?;
        }
        let analysis = options
            .get("jev_task")
            .and_then(Value::as_pystr)
            .map(|v| fleet_jev_task::resolve_jev_task_bin(Some(v), env))
            .transpose()?
            .flatten()
            .map(|bin| Analysis {
                bin,
                timeout: Value::Float(fleet_jev_task::timeout_seconds(
                    &field(options, "jev_task_timeout"),
                    env,
                )),
                env: fleet_jev_task::child_env(None, cfg!(windows), env),
            });
        let commit = resolve_commit(|| git_commit(root, services.as_ref()));
        Ok(Self {
            worker_id: id.into(),
            model: model.into(),
            endpoint: model_endpoint.into(),
            base_url,
            root: root.to_owned(),
            receipt_dir: paths.receipt_dir.to_owned(),
            report_store: field(options, "report_store"),
            timeout: Value::integer(timeout.into()),
            use_patch_timeout: configured.is_none(),
            disable_thinking: Value::Bool(
                options.get("disable_thinking") == Some(&Value::Bool(true)),
            ),
            tokens,
            format,
            mode,
            allow_local_source: options.get("allow_local_source").is_some_and(Value::truthy),
            analysis,
            commit,
            services,
            busy: AtomicBool::new(false),
        })
    }

    // windows_worker.py: def ready(self)
    pub fn ready(&self) -> Value {
        let models = match &mut self.services.probe(&self.base_url) {
            Some(Value::Array(v)) => std::mem::take(v),
            _ => vec![],
        };
        let busy = self.busy.load(Ordering::Acquire);
        let mut ready = Value::object(vec![
            ("worker_id", Value::string(&self.worker_id)),
            ("commit", self.commit.clone()),
            (
                "commit_source",
                Value::string(if self.commit == Value::Null {
                    "unavailable"
                } else {
                    "git"
                }),
            ),
            ("model", Value::string(&self.model)),
            (
                "model_ready",
                Value::Bool(models.contains(&Value::string(&self.model))),
            ),
            ("models", Value::Array(models)),
            ("busy", Value::Bool(busy)),
            ("observed_at", Value::Float(self.services.time())),
        ]);
        if !self.use_patch_timeout {
            ready.set("model_timeout_s", self.timeout.clone());
        }
        ready
    }

    // windows_worker.py: def _validate_repo_patch_job(self, job)
    pub fn validate_repo_patch_job(&self, job: &Value) -> Result<()> {
        if text(job.get("program")) == Some(patch::PROGRAM) {
            let Some(payload @ Value::Object(_)) = job.get("payload") else {
                return Err(refused("PAYLOAD_REFUSED"));
            };
            patch::validate_spec_detailed(payload, self.allow_local_source).map_err(|error| {
                if error.code == "REFUSED" {
                    refused(&error.message)
                } else {
                    error
                }
            })?;
        }
        Ok(())
    }

    // windows_worker.py: def validate_job(self, job)
    pub fn validate_job<'a>(&self, job: &'a Value) -> Result<&'a PyStr> {
        self.validate_job_route(job).map(|(id, _)| id)
    }

    // windows_worker.py: def _validate_job(self, job)
    pub fn validate_job_route<'a>(&self, job: &'a Value) -> Result<(&'a PyStr, Value)> {
        if !matches!(job, Value::Object(_)) {
            return Err(refused("BODY_INVALID"));
        }
        let id = job
            .get("job_id")
            .and_then(Value::as_pystr)
            .filter(|s| !s.is_empty() && s.len() <= 200)
            .ok_or_else(|| refused("JOB_ID_REQUIRED"))?;
        let program = job.get("program");
        let route = validated_route(
            &self.root,
            job.get("route").unwrap_or(&Value::Null),
            &self.worker_id,
            program,
        )?;
        if !text(program).is_some_and(|s| PROGRAMS.contains(&s)) {
            return Err(refused("PROGRAM_REFUSED"));
        }
        if job
            .get("expected_model")
            .is_some_and(|expected| expected.as_str() != Some(&self.model))
        {
            return Err(refused("MODEL_MISMATCH"));
        }
        self.validate_repo_patch_job(job)?;
        let worker = &self.worker_id;
        if let Some(t) = non_null(job, "model_timeout_s") {
            pilot::model_timeout_s(&self.root, worker, Some(t))?;
        }
        if let Some(t) = non_null(job, "max_tokens") {
            pilot::max_tokens(&self.root, worker, Some(t))?;
        }
        if let Some(t) = non_null(job, "response_format") {
            pilot::response_format(&self.root, worker, Some(t))?;
        }
        if let Some(t) = non_null(job, "request_mode") {
            pilot::request_mode(&self.root, worker, Some(t))?;
        }
        if non_null(job, "disable_thinking")
            .is_some_and(|v| !equal(v, &Value::Bool(true)) && !equal(v, &Value::Bool(false)))
        {
            return Err(refused("DISABLE_THINKING_INVALID"));
        }
        Ok((id, route))
    }

    // windows_worker.py: def run_job(self, job)
    pub fn run_job(&self, job: &Value) -> Result<Value> {
        let (id, route) = self.validate_job_route(job)?;
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(FleetError {
                code: "BUSY",
                message: "BUSY".into(),
            });
        }
        let _slot = BusySlot(&self.busy);
        let started = self.services.time();
        let program = text(job.get("program")).ok_or_else(|| refused("PROGRAM_REFUSED"))?;
        let repo = program == patch::PROGRAM;
        let patch_default = Value::integer(600);
        let selected = if repo && non_null(job, "model_timeout_s").is_none() {
            if self.use_patch_timeout {
                job.get("payload")
                    .and_then(|p| p.get("timeout_seconds"))
                    .unwrap_or(&patch_default)
            } else {
                &self.timeout
            }
        } else {
            job.get("model_timeout_s").unwrap_or(&self.timeout)
        };
        let timeout = pilot::model_timeout_s(&self.root, &self.worker_id, Some(selected))?;
        let timeout = Value::integer(timeout.into());
        let chosen = |key: &str, default: &Value| non_null(job, key).unwrap_or(default).clone();
        let disable = chosen("disable_thinking", &self.disable_thinking);
        let tokens = chosen("max_tokens", &self.tokens);
        let format = chosen("response_format", &self.format);
        let mode = chosen("request_mode", &self.mode);
        let mut kwargs = Value::object(vec![
            ("model_endpoint", Value::string(&self.endpoint)),
            ("model", Value::string(&self.model)),
            ("report_store", self.report_store.clone()),
            ("disable_thinking", disable.clone()),
        ]);
        let reply = if repo {
            kwargs.set("allow_local_source", Value::Bool(self.allow_local_source));
            kwargs.set("model_timeout_s", timeout.clone());
            kwargs.set("max_tokens", tokens.clone());
            self.services.repo_patch(
                job.get("payload")
                    .ok_or_else(|| refused("PAYLOAD_REFUSED"))?,
                &kwargs,
                self.analysis.as_ref(),
            )
        } else {
            kwargs.set("mode", Value::string("live"));
            kwargs.set("source", Value::string("agent"));
            kwargs.set("worker_id", Value::string(&self.worker_id));
            kwargs.set("timeout_s", timeout.clone());
            kwargs.set("max_output_tokens", tokens.clone());
            kwargs.set("response_format_mode", format.clone());
            kwargs.set("request_mode_value", mode.clone());
            kwargs.set("route", route.clone());
            self.services.execute(program, &kwargs)
        };
        let mut post_error = None;
        let jev_post = self
            .analysis
            .as_ref()
            .filter(|_| !repo)
            .map(|analysis| match &reply {
                Ok(result) => {
                    let input = match pilot::try_preview_post_text(&self.root, program, result) {
                        Ok(input) => input,
                        Err(error) => {
                            post_error = Some(JobFailure::from(error));
                            return patch::pending_analysis(true, "post");
                        }
                    };
                    let mut run =
                        |request: fleet_jev_task::Invocation<'_>| self.services.jev(request);
                    let mut analyzers = analysis.analyzers(&mut run);
                    let mut analyze = |s: &PyStr| analyzers.post(s);
                    let record = patch::analyze(Some(&mut analyze), &input, "post", "verdict");
                    pilot::apply_preview_post_verdict(&record, result)
                }
                Err(_) => patch::pending_analysis(true, "post"),
            });
        let (result, error) = match reply {
            Ok(result) => (result, post_error),
            Err(e) => (Value::Null, Some(e)),
        };
        let report = result
            .get("report")
            .filter(|_| error.is_none())
            .unwrap_or(const { &Value::Null });
        let failure = clean(error.map(|e| format!("{}: {}", e.class, e.message)));
        let stored = report.get("reportStored") == Some(&Value::Bool(true));
        let outcome = text(report.get("outcome"))
            .filter(|s| {
                receipt::OUTCOMES.contains(s)
                    && stored
                    && result.get("reportStored") != Some(&Value::Bool(false))
            })
            .unwrap_or("BLOCKED");
        let mut receipt = Value::object(vec![
            ("kind", Value::string(receipt::JOB_KIND)),
            (
                "schema_version",
                Value::integer(receipt::JOB_SCHEMA_VERSION),
            ),
            ("job_id", Value::string(id)),
            ("worker_id", Value::string(&self.worker_id)),
            ("workerCommit", self.commit.clone()),
            ("route", route),
            ("model", Value::string(&self.model)),
            ("program", Value::string(program)),
            ("outcome", Value::string(outcome)),
            ("reportStored", Value::Bool(stored)),
            ("runId", field(report, "runId")),
            ("reportPath", field(&result, "reportPath")),
            ("reportSha256", field(report, "storedReportSha256")),
            ("code", clean(report.get("code").and_then(Value::as_pystr))),
            ("modelTimeoutS", timeout),
            ("disableThinking", disable),
            ("maxTokens", tokens),
            ("responseFormat", format),
            ("requestMode", mode),
            (
                "authorEvidence",
                result
                    .get("authorEvidence")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(vec![])),
            ),
            ("jevPlan", field(&result, "jevPlan")),
            ("childExitCode", field(&result, "childExitCode")),
            ("failure", failure),
            ("started_unix", Value::Float(started)),
            ("finished_unix", Value::Float(self.services.time())),
        ]);
        if let Some(jev_post) = jev_post {
            receipt.set("jevPost", jev_post);
        }
        if repo {
            receipt.set("artifact", field(&result, "artifact"));
            if let Some(stderr) = result.get("git_stderr") {
                receipt.set("git_stderr", stderr.clone());
            }
            if let Some(patch @ Value::Object(_)) = result.get("patch") {
                receipt.set("patch", patch.clone());
                if let Some(tokens) = non_null(patch, "maxTokens") {
                    receipt.set("maxTokens", tokens.clone());
                }
            }
        }
        if write_receipt(&self.receipt_dir, &mut receipt, self.services.time_ns()).is_err() {
            // Preserve the job evidence even when the receipt could not be published.
            receipt.set("outcome", Value::string("BLOCKED"));
            receipt.set("reason", Value::string("RECEIPT_WRITE_FAILED"));
        }
        Ok(receipt)
    }
}

// windows_worker.py: def load_token(path)
pub(crate) fn validate_token_file(regular: bool, posix_mode: Option<u32>) -> Result<()> {
    if !regular {
        return Err(refused("TOKEN_FILE_UNSAFE"));
    }
    if posix_mode.is_some_and(|mode| mode & 0o7777 != 0o600) {
        return Err(refused("TOKEN_MODE_UNSAFE"));
    }
    Ok(())
}

// windows_worker.py: def load_token(path)
pub fn load_token_bytes(regular: bool, posix_mode: Option<u32>, raw: &[u8]) -> Result<&[u8]> {
    validate_token_file(regular, posix_mode)?;
    if raw.len() > fleet::TOKEN_LIMIT {
        return Err(refused("TOKEN_TOO_LARGE"));
    }
    let stripped = http_client::bytes_strip(raw);
    if stripped.len() < fleet::TOKEN_MINIMUM {
        return Err(refused("TOKEN_TOO_SHORT"));
    }
    Ok(stripped)
}

pub struct Response {
    pub code: u16,
    pub payload: Value,
    pub close: bool,
}

// windows_worker.py: def _send(self, code, payload)
fn error(code: u16, reason: &str) -> Response {
    Response {
        code,
        payload: Value::object(vec![("error", Value::string(reason))]),
        close: false,
    }
}

// windows_worker.py: def _reject(self, code, payload)
fn reject(
    code: u16,
    reason: &str,
    length: Option<i128>,
    input: &mut impl Read,
    stream: Option<&TcpStream>,
) -> Response {
    let remaining = length.unwrap_or(0).clamp(0, BODY_LIMIT as i128) as u64;
    let timeout = Some(Duration::from_secs(2));
    if stream
        .is_none_or(|s| s.set_read_timeout(timeout).is_ok() && s.set_write_timeout(timeout).is_ok())
    {
        let _ = io::copy(&mut input.take(remaining), &mut io::sink());
    }
    Response {
        close: true,
        ..error(code, reason)
    }
}

// CPython 3.13, Lib/http/server.py: def send_response(self, code, message=None)
fn response_head(output: &mut impl Write, code: u16, reason: &str) -> io::Result<()> {
    let date = civil_time::now().imf_fixdate();
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nServer: BaseHTTP/0.6 Python/3.13.18\r\nDate: {date}\r\n"
    );
    output.write_all(&head.chars().map(|ch| ch as u8).collect::<Vec<_>>())
}

impl Response {
    // windows_worker.py: def _send(self, code, payload)
    pub fn send(&self, output: &mut impl Write) -> io::Result<()> {
        let body = json::dumps(&self.payload, DUMPS);
        let reason = if self.code == 409 {
            "Conflict"
        } else {
            http::reason(self.code)
        };
        response_head(output, self.code, reason)?;
        let connection = if self.close {
            "Connection: close\r\n"
        } else {
            ""
        };
        write!(
            output,
            "Content-Type: application/json\r\nContent-Length: {}\r\n{connection}\r\n{body}",
            body.len()
        )
    }
}

pub struct Handler {
    worker: Worker,
    token: Vec<u8>,
}

impl Handler {
    // windows_worker.py: def _authorized(self)
    fn authorized(&self, header: Option<&str>) -> bool {
        authorized(header, &self.token)
    }

    // windows_worker.py: def do_GET(self)
    pub fn do_get(&self, path: &str, header: Option<&str>) -> Response {
        if !self.authorized(header) {
            return error(401, "UNAUTHORIZED");
        }
        if path != "/v1/ready" {
            return error(404, "NOT_FOUND");
        }
        Response {
            code: 200,
            payload: self.worker.ready(),
            close: false,
        }
    }

    // windows_worker.py: def do_POST(self)
    pub fn do_post(
        &self,
        path: &str,
        header: Option<&str>,
        declared: Option<&str>,
        input: &mut impl Read,
    ) -> io::Result<Response> {
        self.post_with_stream(path, header, declared, input, None)
    }

    // windows_worker.py: def do_POST(self)
    fn post_with_stream(
        &self,
        path: &str,
        header: Option<&str>,
        declared: Option<&str>,
        input: &mut impl Read,
        stream: Option<&TcpStream>,
    ) -> io::Result<Response> {
        let length = python_str::int_from_str(declared.unwrap_or("0"));
        if !self.authorized(header) {
            return Ok(reject(401, "UNAUTHORIZED", length, input, stream));
        }
        if path != "/v1/jobs" {
            return Ok(reject(404, "NOT_FOUND", length, input, stream));
        }
        let Some(len) = length else {
            return Ok(reject(400, "LENGTH_INVALID", length, input, stream));
        };
        if !(1..=BODY_LIMIT as i128).contains(&len) {
            return Ok(reject(413, "BODY_TOO_LARGE", length, input, stream));
        }
        let mut raw = vec![];
        input.take(len as u64).read_to_end(&mut raw)?;
        let Ok(job) = receipt::parse_receipt(&raw) else {
            return Ok(error(400, "BODY_INVALID"));
        };
        let result = self
            .worker
            .validate_job(&job)
            .and_then(|_| self.worker.run_job(&job));
        Ok(match result {
            Ok(payload) => Response {
                code: 200,
                payload,
                close: false,
            },
            Err(e) if e.code == "BUSY" => error(409, "BUSY"),
            Err(e) if e.code == "REFUSEDERROR" => error(400, &e.message),
            Err(e) => return Err(io::Error::other(format!("{}: {}", e.code, e.message))),
        })
    }

    // CPython 3.13, Lib/http/server.py: def handle_one_request(self)
    pub fn handle(&self, input: impl BufRead, output: impl Write) -> io::Result<()> {
        self.handle_with_stream(input, output, None)
    }

    // CPython 3.13, Lib/http/server.py: def handle_one_request(self)
    fn handle_with_stream(
        &self,
        mut input: impl BufRead,
        mut output: impl Write,
        stream: Option<&TcpStream>,
    ) -> io::Result<()> {
        loop {
            let mut line = Vec::new();
            let size = input
                .by_ref()
                .take(http::MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if size == 0 {
                return Ok(());
            }
            if size > http::MAX_LINE {
                return request_error(
                    &mut output,
                    RequestError {
                        status: 414,
                        message: http::reason(414).into(),
                        explain: "URI is too long",
                        head: false,
                    },
                    false,
                );
            }
            let raw: String = line.iter().copied().map(char::from).collect();
            let words: Vec<_> = raw
                .split(python_str::isspace)
                .filter(|v| !v.is_empty())
                .collect();
            if words.is_empty() {
                return Ok(());
            }
            let mut keep = false;
            if let [_, _, .., version] = words.as_slice() {
                match keep_alive(version) {
                    Ok(value) => keep = value,
                    Err(error) => return request_error(&mut output, error, false),
                }
            }
            let [method, path, version] = words.as_slice() else {
                let message = match words.as_slice() {
                    ["GET", path] => {
                        return output.write_all(
                            json::dumps(&self.do_get(path, None).payload, DUMPS).as_bytes(),
                        )
                    }
                    [method, _] => {
                        format!("Bad HTTP/0.9 request type ({})", python_str::repr(*method))
                    }
                    _ => format!(
                        "Bad request syntax ({})",
                        python_str::repr(raw.trim_end_matches(['\r', '\n']))
                    ),
                };
                return request_error(&mut output, RequestError::bad(message), false);
            };
            let http09 = *version == "HTTP/0.9";
            let path = if path.starts_with("//") {
                format!("/{}", path.trim_start_matches('/'))
            } else {
                (*path).to_owned()
            };
            let mut raw_headers = Vec::new();
            for i in 1..=http::MAX_HEADERS + 1 {
                line.clear();
                let size = input
                    .by_ref()
                    .take(http::MAX_LINE as u64 + 1)
                    .read_until(b'\n', &mut line)?;
                if size > http::MAX_LINE || i > http::MAX_HEADERS {
                    let (message, explain) = if size > http::MAX_LINE {
                        (
                            "Line too long",
                            "got more than 65536 bytes when reading header line",
                        )
                    } else {
                        ("Too many headers", "got more than 100 headers")
                    };
                    return request_error(
                        &mut output,
                        RequestError {
                            status: 431,
                            message: message.into(),
                            explain,
                            head: *method == "HEAD",
                        },
                        http09,
                    );
                }
                if matches!(line.as_slice(), b"" | b"\n" | b"\r\n") {
                    break;
                }
                raw_headers.extend_from_slice(&line);
            }
            let headers = http_client::parse_headers(&raw_headers);
            let get = |name: &str| {
                headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.as_str())
            };
            if keep && get("Expect").is_some_and(|s| s.eq_ignore_ascii_case("100-continue")) {
                output.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
                output.flush()?;
            }
            let header = get("Authorization");
            let response = match *method {
                "GET" => self.do_get(&path, header),
                "POST" => {
                    self.post_with_stream(&path, header, get("Content-Length"), &mut input, stream)?
                }
                _ => return request_error(&mut output, RequestError::unsupported(method), http09),
            };
            if http09 {
                output.write_all(json::dumps(&response.payload, DUMPS).as_bytes())?;
            } else {
                response.send(&mut output)?;
            }
            output.flush()?;
            if response.close
                || get("Connection").map_or(!keep, |v| {
                    v.eq_ignore_ascii_case("close")
                        || !keep && !v.eq_ignore_ascii_case("keep-alive")
                })
            {
                return Ok(());
            }
        }
    }
}

// CPython 3.13, Lib/http/server.py: def parse_request(self)
fn keep_alive(version: &str) -> std::result::Result<bool, RequestError> {
    let bad = || {
        RequestError::bad(format!(
            "Bad request version ({})",
            python_str::repr(version)
        ))
    };
    let number = version.strip_prefix("HTTP/").ok_or_else(bad)?;
    let (major, minor) = number.split_once('.').ok_or_else(bad)?;
    let component = |part: &str| {
        if part.len() > 10 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        part.parse::<u64>().map_err(|_| bad())
    };
    let version = (component(major)?, component(minor)?);
    if version >= (2, 0) {
        return Err(RequestError {
            status: 505,
            message: format!("Invalid HTTP version ({number})"),
            explain: "Cannot fulfill request",
            head: false,
        });
    }
    Ok(version >= (1, 1))
}

// CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
fn request_error(output: &mut impl Write, error: RequestError, http09: bool) -> io::Result<()> {
    let body = error.body();
    if !http09 {
        response_head(output, error.status, &error.message)?;
        write!(output, "Connection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n", body.len())?;
    }
    if !error.head {
        output.write_all(body.as_bytes())?;
    }
    Ok(())
}

// windows_worker.py: def create_server(worker, token, bind="127.0.0.1", port=0, allow_lan=False)
pub fn create_server<T>(
    worker: Worker,
    token: Vec<u8>,
    bind: &Value,
    port: u16,
    allow_lan: bool,
    listen: impl FnOnce(&PyStr, u16, Handler) -> Result<T>,
) -> Result<T> {
    let address = validate_bind(bind, allow_lan)?;
    listen(address, port, Handler { worker, token })
}

pub trait Serve {
    // windows_worker.py: def main(argv=None)
    fn port(&self) -> u16;
    // windows_worker.py: def main(argv=None)
    fn serve_forever(self);
}

pub struct Server {
    listener: TcpListener,
    port: u16,
    handler: Arc<Handler>,
}

impl Server {
    // windows_worker.py: def create_server(worker, token, bind="127.0.0.1", port=0, allow_lan=False)
    pub fn listen(bind: &PyStr, port: u16, handler: Handler) -> Result<Self> {
        let host = bind.as_str().ok_or_else(|| refused("BIND_REFUSED"))?;
        let socket_error = |e| crate::tool_programs::io_error(e, None);
        let listener =
            if host.starts_with("127.") && !host.bytes().all(|b| b == b'.' || b.is_ascii_digit()) {
                Err(io::Error::other("invalid numeric address"))
            } else {
                http::bind(host, port)
            }
            .map_err(|error| {
                if error.raw_os_error().is_some() {
                    return socket_error(error);
                }
                let message = crate::orchestrator_http::startup_error(error);
                FleetError {
                    code: "GAIERROR",
                    message: message
                        .strip_prefix("socket.gaierror: ")
                        .unwrap_or(&message)
                        .to_owned(),
                }
            })?;
        let port = listener.local_addr().map_err(socket_error)?.port();
        Ok(Self {
            listener,
            port,
            handler: Arc::new(handler),
        })
    }

    // CPython 3.13, Lib/socketserver.py: def process_request_thread(self, request, client_address)
    pub fn serve_request(stream: TcpStream, handler: &Handler) -> io::Result<()> {
        handler.handle_with_stream(BufReader::new(&stream), &stream, Some(&stream))
    }
}

impl Serve for Server {
    // windows_worker.py: def main(argv=None)
    fn port(&self) -> u16 {
        self.port
    }
    // CPython 3.13, Lib/socketserver.py: def serve_forever(self, poll_interval=0.5)
    fn serve_forever(self) {
        for stream in self.listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(error) => {
                    http::accept_backoff(&error);
                    continue;
                }
            };
            let handler = Arc::clone(&self.handler);
            let _ = std::thread::Builder::new()
                .stack_size(http::THREAD_STACK)
                .spawn(move || Self::serve_request(stream, &handler));
        }
    }
}

const DESCRIPTION: &str =
    "Token-authenticated, loopback-first Jev job worker. Single slot, zero retries.

No hosted routes, no model loads, no credential discovery and no token logging.
Executes one routed Nisi job at a time through the isolated local pilot. When --jev-task or
AGIW_JEV_TASK is set, repo-patch jobs inject the local jev-task CLI for advisory pre/post
analysis, and preview programs run the same CLI for advisory post-analysis after the program
returns. Without it, analysis stays unavailable/no_analyzer and no binary is discovered.
";

// windows_worker.py: def main(argv=None)
pub fn parser(root: &Path, prog: &str) -> ArgumentParser {
    let mut p = ArgumentParser::new(prog, Some(DESCRIPTION));
    p.add_argument(&["--worker-id"], Kind::Store).required = true;
    p.add_argument(&["--bind"], Kind::Store).default =
        Some(argparse::Value::Str("127.0.0.1".into()));
    let port = p.add_argument(&["--port"], Kind::Store);
    port.type_func = Type::Int;
    port.default = Some(argparse::Value::Int(crate::py_int::PyInt::from_i128(0)));
    p.add_argument(&["--allow-lan"], Kind::StoreTrue);
    for option in ["--token-file", "--model-endpoint", "--model"] {
        p.add_argument(&[option], Kind::Store).required = true;
    }
    let receipts = root.join("preview-pilot/worker-receipts");
    p.add_argument(&["--receipt-dir"], Kind::Store).default = Some(argparse::Value::Str(
        python_str::fsdecode(receipts.as_os_str()),
    ));
    p.add_argument(&["--report-store"], Kind::Store);
    for (option,help) in [
        ("--model-timeout-s","Per-lane model-call timeout (default 30s; 400s for monterey-mac-pro; max 900)"),
        ("--max-tokens","Per-lane output-token cap (program default 64/256; lane default from fleet-workers.json)")
    ]{
        let action=p.add_argument(&[option],Kind::Store);
        action.type_func=Type::Int;
        action.help=Help::Text(help.into());
    }
    p.add_argument(&["--disable-thinking"], Kind::StoreTrue)
        .help = Help::Text(
        "Ask llama-server to skip reasoning per request (chat_template_kwargs/reasoning_format)"
            .into(),
    );
    for (option,choices,help) in [
        ("--response-format",fleet::RESPONSE_FORMATS,"Opt-in structured output: json-schema sends a strict schema (grammar-constrained, falls back to json_object if the server rejects it); lane default from fleet-workers.json"),
        ("--request-mode",fleet::REQUEST_MODES,"chat (default) or completion-grammar: /apply-template + lane prefill + grammar-constrained /completion on the same 127.0.0.1 port; lane default from fleet-workers.json"),
    ]{
        let action=p.add_argument(&[option],Kind::Store);
        action.choices=Some(choices.into_iter().map(String::from).collect());
        action.help=Help::Text(help.into());
    }
    p.add_argument(&["--jev-task"],Kind::Store).help=Help::Text("Jev analyzer: a path to the jev-task CLI or 'auto' (PATH lookup). Repo-patch uses pre and post; preview programs use post after the program returns. Omit to read AGIW_JEV_TASK; unset or off keeps analysis unavailable/no_analyzer. The tool's personal ledger is unused.".into());
    p
}

pub struct Context<'a> {
    pub root: &'a Path,
    pub prog: &'a str,
    pub columns: Option<&'a str>,
    pub env: &'a Value,
    pub services: Arc<dyn Services>,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

// windows_worker.py: def main(argv=None)
pub fn main<T: Serve>(
    argv: &[String],
    ctx: Context<'_>,
    load: impl FnOnce(&str) -> Result<Vec<u8>>,
    listen: impl FnOnce(&PyStr, u16, Handler) -> Result<T>,
) -> u8 {
    let args = match parser(ctx.root, ctx.prog).parse_args(argv, ctx.columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            if ctx.stdout.write_all(stdout.as_bytes()).is_err()
                || ctx.stderr.write_all(stderr.as_bytes()).is_err()
            {
                return 1;
            }
            return code;
        }
        Parsed::Namespace(args) => args,
    };
    let required = |field: &str| match args.get(field) {
        Some(argparse::Value::Str(s)) => s.as_str().ok_or_else(|| refused("invalid argument")),
        _ => Err(refused("missing argument")),
    };
    let allow_lan = matches!(args.get("allow_lan"), Some(argparse::Value::Bool(true)));
    let start = || {
        let bind = Value::string(required("bind")?);
        let id = Value::string(required("worker_id")?);
        validate_bind(&bind, allow_lan)?;
        let token = load(required("token_file")?)?;
        let mut options = Value::object(vec![]);
        for key in [
            "model_timeout_s",
            "max_tokens",
            "disable_thinking",
            "response_format",
            "request_mode",
            "report_store",
            "jev_task",
        ] {
            let value = match args.get(key).ok_or_else(|| refused("missing argument"))? {
                argparse::Value::None if key == "jev_task" => field(ctx.env, "AGIW_JEV_TASK"),
                argparse::Value::None => Value::Null,
                argparse::Value::Bool(v) => Value::Bool(*v),
                argparse::Value::Int(n) => Value::Integer(n.lexeme()),
                argparse::Value::Str(s) => Value::string(s),
                _ => return Err(refused("invalid argument")),
            };
            options.set(key, value);
        }
        let Some(argparse::Value::Str(directory)) = args.get("receipt_dir") else {
            return Err(refused("missing argument"));
        };
        let receipt_dir = match directory.as_str() {
            Some(path) => posix_path::pure(path).into(),
            None => python_str::fsencode_with_message(directory)
                .map_err(|(code, message)| FleetError { code, message })?,
        };
        let worker = Worker::new(
            &id,
            required("model")?,
            required("model_endpoint")?,
            WorkerPaths {
                root: ctx.root,
                receipt_dir: Path::new(&receipt_dir),
            },
            &options,
            ctx.env,
            ctx.services,
        )?;
        let Some(argparse::Value::Int(port)) = args.get("port") else {
            return Err(refused("invalid argument"));
        };
        let port = port.lexeme().parse::<u16>().map_err(|_| FleetError {
            code: "OVERFLOWERROR",
            message: "bind(): port must be 0-65535.".into(),
        })?;
        let server = create_server(worker, token, &bind, port, allow_lan, listen)?;
        Ok((server, id, bind))
    };
    let (server, id, bind) = match start() {
        Ok(server) => server,
        Err(error)
            if error.code == "OVERFLOWERROR" || error.message == "LOOPBACK_ENDPOINT_REQUIRED" =>
        {
            let class = if error.code == fleet::REFUSED {
                "RefusedError"
            } else {
                crate::cli::class(error.code)
            };
            let _ = writeln!(ctx.stderr, "{class}: {}", error.message);
            return 1;
        }
        Err(error) => {
            let reason = match error.code {
                "CALLEDPROCESSERROR" | "TIMEOUTEXPIRED" => "KEYCHAIN_READ_FAILED".to_owned(),
                _ => error.message,
            };
            let blocked = Value::object(vec![
                ("outcome", Value::string("BLOCKED")),
                ("reason", Value::string(reason)),
            ]);
            if writeln!(ctx.stdout, "{}", json::dumps(&blocked, DUMPS)).is_err() {
                return 1;
            }
            return 2;
        }
    };
    let ready = Value::object(vec![
        ("worker_id", id),
        ("bind", bind),
        ("port", Value::integer(server.port().into())),
    ]);
    if writeln!(ctx.stdout, "{}", json::dumps(&ready, DUMPS))
        .and_then(|()| ctx.stdout.flush())
        .is_err()
    {
        return 1;
    }
    server.serve_forever();
    0
}
