use crate::argparse::{self, ArgumentParser, Kind, Type};
use crate::civil_time;
use crate::fleet;
use crate::free_pool_lane::{self as lane, PoolRefused};
use crate::json::{self, Parsed, PyStr, Value};
use crate::orchestrator_launch::PoolLaunch;
use crate::posix_path;
use crate::process::{self, Outcome};
use crate::py_int::PyInt;
use crate::python_str::{fs_text, fsencode, int_digits, universal_newlines};
use crate::secret_scan::{check_text, contains_secret};
use crate::sha256;
use crate::urandom;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const MODELS: [(&str, &str); 3] = [
    ("terra", "gpt-5.6-terra"),
    ("luna", "gpt-5.6-luna"),
    ("mini", "gpt-5.4-mini"),
];
pub const POOL_PROJECTS: [&str; 4] = ["nisi", "jaryo", "opos", "agiw-suite"];
pub const REFUSED_MARKERS: [&str; 5] =
    ["linear.app", "notion.so", "notion.site", "granola", ".env"];
pub const LANE: &str = "dot-orchestrator";
pub const MAX_OUTPUT: u32 = 600;
pub(crate) const NISI_REPO: &str = "louiscalata/nisi";
pub const DEFAULT_REPOS: [&str; 5] = [
    NISI_REPO,
    "louiscalata/jaryo",
    "louiscalata/old-phone-os",
    "louiscalata/agiw-suite",
    "louiscalata/agiw-mcp",
];
pub const PYTHON: &str = "python3";
pub const INBOX_LIMIT: usize = 200;
pub const GITHUB_CACHE_SECONDS: u64 = 60;

const TOOL_SCHEMAS: &str = r#"[
{"name":"status","title":"Orchestrator status","description":"Use this when you need queue, lane, machine, or pull request status.","inputSchema":{"type":"object","properties":{"include_github":{"type":"boolean","default":true}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}},
{"name":"plan","title":"Draft task brief","description":"Use this when you need a reviewed task brief before queueing work.","inputSchema":{"type":"object","properties":{"request":{"type":"string"},"project":{"type":"string","enum":["nisi","jaryo","opos","agiw-suite"]},"model":{"type":"string","enum":["terra","luna","mini"]}},"required":["request","project"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":true}},
{"name":"queue_task","title":"Queue task","description":"Use this when a task brief is ready to be placed in the inbox.","inputSchema":{"type":"object","properties":{"title":{"type":"string","maxLength":120},"brief":{},"project":{"type":"string","enum":["nisi","jaryo","opos","agiw-suite","none"]},"lane_hint":{"type":"string"}},"required":["title","brief","project"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false}},
{"name":"task_result","title":"Task result","description":"Use this when you need queued task state or a completed task result.","inputSchema":{"type":"object","properties":{"id":{"type":"string"}},"additionalProperties":false},"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}}
]"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub root: PathBuf,
    pub free_pool_call: Option<PyStr>,
    pub fleet_configs: Vec<PyStr>,
    pub gh: OsString,
    pub repos: Vec<PyStr>,
}

type LaneDefaults = dyn Fn(&str) -> Result<Value, &'static str> + Send + Sync;

pub struct Orchestrator {
    defaults: Box<LaneDefaults>,
    pool: PoolLaunch,
    pub config: Config,
    pub(crate) queue_dump_depth: usize,
    github_cache: Mutex<Option<(Instant, Value)>>,
}

// agiw-suite, agiw/orchestrator_mcp.py: def tool_schemas(self) -> list[dict[str, Any]]
pub fn tool_schemas() -> Value {
    match json::loads(TOOL_SCHEMAS, json::LOADS) {
        Parsed::Value(value) => value,
        other => panic!("TOOL_SCHEMAS is not JSON: {other:?}"),
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: def _error_code(exc: BaseException) -> str
fn io_refused(error: std::io::Error) -> PoolRefused {
    PoolRefused(fleet::io_error_code(error.kind()).unwrap_or("OSERROR"))
}

// agiw-suite, agiw/orchestrator_mcp.py: def _error_code(exc: BaseException) -> str
pub fn spawn_error_code(kind: ErrorKind) -> &'static str {
    fleet::io_error_code(kind).unwrap_or("OSERROR")
}

// agiw-suite, agiw/orchestrator_mcp.py: def _private_file_write(path: Path, content: str) -> None
pub fn private_file_write(path: &Path, content: &str) -> Result<(), PoolRefused> {
    lane::mkdir_private(path.parent().expect("file has a parent"))?;
    let mut handle = match OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
    {
        Ok(handle) => handle,
        Err(error) => return Err(io_refused(error)),
    };
    if let Err(error) = handle.write_all(content.as_bytes()) {
        drop(std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(0o600),
        ));
        return Err(io_refused(error));
    }
    drop(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(0o600),
    ));
    Ok(())
}

// CPython 3.13, Objects/abstract.c: PyObject *PyNumber_Long(PyObject *o)
fn int_of(value: &Value) -> Result<PyInt, PoolRefused> {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => Err(PoolRefused("TYPEERROR")),
        Value::Bool(b) => Ok(PyInt::from_i128(i128::from(*b))),
        Value::Integer(lexeme) => {
            let (negative, digits) = int_digits(lexeme).expect("JSON integer lexeme");
            Ok(PyInt::from_digits(negative, &digits))
        }
        Value::Float(f) if f.is_nan() => Err(PoolRefused("VALUEERROR")),
        Value::Float(f) if f.is_infinite() => Err(PoolRefused("OVERFLOWERROR")),
        Value::Float(f) => Ok(PyInt::from_f64(*f)),
        Value::String(text) => match text.as_str().and_then(int_digits) {
            Some((negative, digits)) => Ok(PyInt::from_digits(negative, &digits)),
            None => Err(PoolRefused("VALUEERROR")),
        },
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: int((row.get("usage") or {}).get("total_tokens") or 0)
fn row_tokens(row: &Value) -> Result<PyInt, PoolRefused> {
    let usage = match row.get("usage") {
        Some(usage) if usage.truthy() => usage,
        _ => return Ok(PyInt::from_i128(0)),
    };
    if !matches!(usage, Value::Object(_)) {
        return Err(PoolRefused("ATTRIBUTEERROR"));
    }
    match usage.get("total_tokens") {
        Some(total) if total.truthy() => int_of(total),
        _ => Ok(PyInt::from_i128(0)),
    }
}

// CPython 3.13, Objects/longobject.c: static int long_to_decimal_string_internal(PyObject *aa, ...) _PY_LONG_MAX_STR_DIGITS_THRESHOLD check
fn exceeds_int_digits(value: &Value) -> bool {
    match value {
        Value::Integer(lexeme) => lexeme.trim_start_matches('-').len() > json::INT_MAX_STR_DIGITS,
        Value::Array(items) => items.iter().any(exceeds_int_digits),
        Value::Object(pairs) => pairs.iter().any(|(_, item)| exceeds_int_digits(item)),
        _ => false,
    }
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...) on one line in a hashable membership test
fn hashable(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

// agiw-suite, agiw/orchestrator_mcp.py: str(item.get(...) or "").upper()
fn ci_word(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(v) if !v.truthy() => String::new(),
        Some(Value::String(text)) => {
            fs_text(text, Some(char::REPLACEMENT_CHARACTER)).to_uppercase()
        }
        Some(Value::Bool(true)) => "TRUE".to_string(),
        Some(Value::Integer(lexeme)) => lexeme.clone(),
        Some(Value::Float(f)) if f.is_nan() => "NAN".to_string(),
        Some(Value::Float(f)) if f.is_infinite() => {
            if *f > 0.0 { "INF" } else { "-INF" }.to_string()
        }
        Some(Value::Float(f)) => json::float_repr(*f).to_uppercase(),
        Some(other) => json::dumps(other, json::DUMPS_DEFAULT_SORTED),
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: def _ci_status(rollup: Any) -> str
pub fn ci_status(rollup: Option<&Value>) -> Result<&'static str, PoolRefused> {
    let Some(rollup) = rollup.filter(|r| r.truthy()) else {
        return Ok("none");
    };
    let items = match rollup {
        Value::Array(items) => items,
        Value::String(_) | Value::Object(_) => return Ok("pending"),
        _ => return Err(PoolRefused("TYPEERROR")),
    };
    const FAILURES: [&str; 5] = [
        "FAILURE",
        "CANCELLED",
        "TIMED_OUT",
        "ACTION_REQUIRED",
        "STARTUP_FAILURE",
    ];
    const SUCCESS: [&str; 3] = ["SUCCESS", "NEUTRAL", "SKIPPED"];
    let mut pending = false;
    for item in items {
        if !matches!(item, Value::Object(_)) {
            pending = true;
            continue;
        }
        let conclusion = ci_word(item.get("conclusion"));
        let status = item
            .get("status")
            .filter(|v| v.truthy())
            .or_else(|| item.get("state"));
        let state = ci_word(status);
        let context = !item.get("status").is_some_and(Value::truthy);
        if FAILURES.contains(&conclusion.as_str())
            || (context && matches!(state.as_str(), "FAILURE" | "ERROR"))
        {
            return Ok("failure");
        }
        let context_success = context && state == "SUCCESS";
        if !state.is_empty() && state != "COMPLETED" && !context_success {
            pending = true;
        }
        if (state == "COMPLETED" || !conclusion.is_empty())
            && !SUCCESS.contains(&conclusion.as_str())
        {
            pending = true;
        }
    }
    Ok(if pending { "pending" } else { "success" })
}

// agiw-suite, agiw/orchestrator_mcp.py: def _slug(title: str) -> str
pub fn slug(title: impl Into<PyStr>) -> String {
    let title = title.into();
    let mut answer = String::new();
    for code in json::text::codepoints(&title.to_lowercase()) {
        let c = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            answer.push(c);
        } else if !answer.ends_with('-') || answer.is_empty() {
            answer.push('-');
        }
    }
    let trimmed = answer.trim_matches('-');
    let base = if trimmed.is_empty() { "task" } else { trimmed };
    base.chars().take(40).collect()
}

// CPython 3.13, Lib/json/encoder.py: def _make_iterencode(...) _iterencode(o, _current_indent_level)
fn dump_queue_value(value: &Value, remaining: usize, out: &mut String) -> Result<(), PoolRefused> {
    match value {
        Value::Array(_) | Value::Object(_) | Value::Float(_) if remaining == 0 => {
            return Err(PoolRefused("RECURSIONERROR"));
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, item) in items.iter().enumerate() {
                if remaining == 1 && matches!(item, Value::Float(_)) {
                    return Err(PoolRefused("RECURSIONERROR"));
                }
                out.push(if index == 0 { '[' } else { ',' });
                dump_queue_value(item, remaining - 1, out)?;
            }
            out.push(']');
        }
        Value::Object(pairs) => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                json::encode_basestring_ascii(key, out);
                out.push(':');
                dump_queue_value(item, remaining - 1, out)?;
            }
            out.push('}');
        }
        _ => out.push_str(&json::dumps(value, json::DUMPS_COMPACT)),
    }
    Ok(())
}

// agiw-suite, agiw/orchestrator_mcp.py: ID_RE = re.compile(r"^[0-9]{8}T[0-9]{6}Z-[a-z0-9-]{1,40}-[0-9a-f]{6}$")
pub fn is_task_id(text: &(impl json::text::Text + ?Sized)) -> bool {
    let Ok(text) = json::text::utf8(text) else {
        return false;
    };
    let bytes = text.as_bytes();
    if !text.is_ascii() || bytes.len() < 25 {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let tail = bytes.len() - 6;
    let middle = &bytes[17..tail - 1];
    digits(0..8)
        && bytes[8] == b'T'
        && digits(9..15)
        && &bytes[15..17] == b"Z-"
        && bytes[tail - 1] == b'-'
        && bytes[tail..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && (1..=40).contains(&middle.len())
        && middle
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

// agiw-suite, agiw/orchestrator_mcp.py: def _parse_plan_brief(output: str) -> dict[str, Any]
pub fn parse_plan_brief(output: &(impl json::text::Text + ?Sized)) -> Result<Value, PoolRefused> {
    let invalid = PoolRefused("OUTPUT_INVALID");
    let Parsed::Value(brief @ Value::Object(_)) = json::loads_unicode(output, json::LOADS_UNIQUE)
    else {
        return Err(invalid);
    };
    let Value::Object(pairs) = &brief else {
        return Err(invalid);
    };
    let wanted = ["title", "goal", "steps", "acceptance", "risks", "lane_hint"];
    if pairs.len() != wanted.len() || !wanted.iter().all(|key| brief.contains_key(key)) {
        return Err(invalid);
    }
    let nonblank = |value: &Value| matches!(value, Value::String(text) if !text.strip().is_empty());
    for key in ["title", "goal"] {
        if !brief.get(key).is_some_and(nonblank) {
            return Err(invalid);
        }
    }
    for (key, maximum) in [("steps", 8), ("acceptance", 5), ("risks", 3)] {
        match brief.get(key) {
            Some(Value::Array(items)) if items.len() <= maximum && items.iter().all(nonblank) => {}
            _ => return Err(invalid),
        }
    }
    match brief.get("lane_hint").and_then(Value::as_str) {
        Some(lane)
            if ["codex", "opencode", "pc-worker", "monterey-worker", "human"].contains(&lane) =>
        {
            Ok(brief)
        }
        _ => Err(invalid),
    }
}

// CPython 3.13, Lib/pathlib/_abc.py: PurePathBase.name
fn path_name(text: &PyStr) -> PyStr {
    posix_path::pure_text(text)
        .split('/')
        .next_back()
        .filter(|part| part != ".")
        .unwrap_or_default()
}

// agiw-suite, agiw/orchestrator_mcp.py: def _tool_result(result: dict[str, Any], is_error: bool) -> dict[str, Any]
pub fn tool_result(result: Value, is_error: bool) -> Value {
    let text = json::dumps(&result, json::DUMPS_INDENT_1);
    Value::object(vec![
        (
            "content",
            Value::Array(vec![Value::object(vec![
                ("type", Value::string("text")),
                ("text", Value::string(text)),
            ])]),
        ),
        ("structuredContent", result),
        ("isError", Value::Bool(is_error)),
    ])
}

// agiw-suite, agiw/orchestrator_mcp.py: def _tool_error(self, code: str) -> dict[str, Any]
pub fn tool_error(code: &str) -> Value {
    tool_result(Value::object(vec![("code", Value::string(code))]), true)
}

// CPython 3.13, Lib/pathlib/_abc.py: def _ignore_error(exception)
fn path_check_error(error: std::io::Error) -> Result<bool, PoolRefused> {
    const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
    const EBADF: i32 = 9;
    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
        || matches!(error.raw_os_error(), Some(ELOOP | EBADF))
    {
        Ok(false)
    } else {
        Err(io_refused(error))
    }
}

// CPython 3.13, Lib/pathlib/_abc.py: def is_file(self, *, follow_symlinks=True)
fn is_file(path: &Path) -> Result<bool, PoolRefused> {
    path.metadata()
        .map(|m| m.is_file())
        .or_else(path_check_error)
}

// CPython 3.13, Lib/pathlib/_abc.py: def is_symlink(self)
fn is_symlink(path: &Path) -> Result<bool, PoolRefused> {
    path.symlink_metadata()
        .map(|m| m.is_symlink())
        .or_else(path_check_error)
}

// agiw-suite, agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any]
fn is_task_file(path: &Path) -> Result<bool, PoolRefused> {
    Ok(is_file(path)? && !is_symlink(path)?)
}

// CPython 3.13, Lib/pathlib/_local.py: def resolve(self, strict=False)
fn resolve_task_path(path: &Path) -> Result<PathBuf, PoolRefused> {
    let absolute = std::path::absolute(path).map_err(io_refused)?;
    crate::machine_state::resolve(&absolute).map_err(|(code, _)| PoolRefused(code))
}

impl Orchestrator {
    // agiw/orchestrator_mcp.py: def _machines(self)
    pub fn for_executable(config: Config) -> Self {
        let checkout = LazyLock::new(crate::checkout::mcp_checkout);
        let defaults = move |name: &str| match &*checkout {
            Ok(Some(root)) => fleet::lane_defaults(root, name),
            Ok(None) => crate::fleet_local_pilot::bundled_lane_defaults(name).map_err(|e| e.code),
            Err(code) => Err(*code),
        };
        Self::with_defaults(Box::new(defaults), config, PoolLaunch::default())
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def __init__(self, config: Config)
    pub fn new(root: &Path, config: Config) -> Orchestrator {
        Self::with_checkout(root.to_path_buf(), config)
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def __init__(self, config: Config)
    pub fn with_checkout(
        root: impl AsRef<Path> + Send + Sync + 'static,
        config: Config,
    ) -> Orchestrator {
        Self::with_launch(root, config, PoolLaunch::default())
    }

    // agiw/orchestrator_mcp.py: def __init__(self, config)
    pub fn with_launch(
        root: impl AsRef<Path> + Send + Sync + 'static,
        config: Config,
        pool: PoolLaunch,
    ) -> Orchestrator {
        let defaults = move |name: &str| fleet::lane_defaults(root.as_ref(), name);
        Self::with_defaults(Box::new(defaults), config, pool)
    }

    // agiw/orchestrator_mcp.py: def __init__(self, config)
    fn with_defaults(defaults: Box<LaneDefaults>, config: Config, pool: PoolLaunch) -> Self {
        Orchestrator {
            defaults,
            pool,
            config,
            queue_dump_depth: 992,
            github_cache: Mutex::new(None),
        }
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def inbox(self) -> Path
    pub fn inbox(&self) -> PathBuf {
        self.config.root.join("inbox")
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def results(self) -> Path
    pub fn results(&self) -> PathBuf {
        self.config.root.join("results")
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def receipts(self) -> Path
    pub fn receipts(&self) -> PathBuf {
        self.config.root.join("receipts")
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def paused_path(self) -> Path
    pub fn paused_path(&self) -> PathBuf {
        self.receipts().join("PAUSED")
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def receipt_path(self) -> Path
    pub fn receipt_path(&self) -> PathBuf {
        self.receipts().join("orchestrator-lane.jsonl")
    }

    // agiw/orchestrator_mcp.py: def _receipt_rows(self), def _safe_json_loads(text)
    fn receipt_rows(&self) -> Result<Vec<Value>, PoolRefused> {
        let Ok(bytes) = std::fs::read(self.receipt_path()) else {
            return Ok(Vec::new());
        };
        let text = String::from_utf8(bytes).map_err(|_| PoolRefused("UNICODEDECODEERROR"))?;
        let mut rows = Vec::new();
        for line in universal_newlines(&text).split_inclusive('\n') {
            match json::loads(line, json::LOADS) {
                Parsed::Value(row @ Value::Object(_)) => rows.push(row),
                Parsed::TooDeep => return Err(PoolRefused("RECURSIONERROR")),
                _ => {}
            }
        }
        Ok(rows)
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _append_receipt(self, row: dict[str, Any]) -> None
    fn append_receipt(&self, row: &Value) -> Result<(), PoolRefused> {
        lane::mkdir_private(&self.receipts())?;
        let path = self.receipt_path();
        let mut handle = match OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(handle) => handle,
            Err(error) => return Err(io_refused(error)),
        };
        if let Err(error) =
            handle.write_all((json::dumps(row, json::DUMPS_COMPACT_SORTED) + "\n").as_bytes())
        {
            drop(std::fs::set_permissions(
                &path,
                std::fs::Permissions::from_mode(0o600),
            ));
            return Err(io_refused(error));
        }
        drop(std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(0o600),
        ));
        Ok(())
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _machines(self) -> list[dict[str, Any]]
    fn machines(&self) -> Value {
        let mut answer = Vec::new();
        for filename in &self.config.fleet_configs {
            match fsencode(filename).and_then(|path| fleet::load_workers_with(path, &self.defaults))
            {
                Err(code) => answer.push(Value::object(vec![
                    ("config", Value::string(path_name(filename))),
                    ("error", Value::string(code)),
                ])),
                Ok(workers) => {
                    let mut evidence: Vec<(String, Option<fleet::Evidence>)> = workers
                        .iter()
                        .map(|worker| (worker.name.clone(), fleet::probe(worker)))
                        .collect();
                    evidence.sort_by(|left, right| left.0.cmp(&right.0));
                    for (name, item) in evidence {
                        answer.push(Value::object(vec![
                            ("worker", Value::string(name)),
                            ("reachable", Value::Bool(item.is_some())),
                            (
                                "model_ready",
                                item.map_or(Value::Null, |item| Value::Bool(item.model_ready)),
                            ),
                            (
                                "busy",
                                item.map_or(Value::Null, |item| Value::Bool(item.busy)),
                            ),
                        ]));
                    }
                }
            }
        }
        Value::Array(answer)
    }

    // agiw/orchestrator_mcp.py: def _github(self), def _safe_json_loads(text)
    fn github_repo(&self, repo: &PyStr, environment: &[(OsString, OsString)]) -> Value {
        let Ok(name) = fsencode(repo) else {
            return Value::object(vec![("error", Value::string("UNICODEENCODEERROR"))]);
        };
        let mut command = vec![
            self.config.gh.clone(),
            "pr".into(),
            "list".into(),
            "-R".into(),
            name,
        ];
        command.extend(
            [
                "--state",
                "open",
                "--limit",
                "20",
                "--json",
                "number,title,url,isDraft,headRefName,statusCheckRollup",
            ]
            .map(OsString::from),
        );
        if self.config.gh.as_bytes().ends_with(b".py") {
            command.insert(0, PYTHON.into());
        }
        let error = |code: &str| Value::object(vec![("error", Value::string(code))]);
        let stdout = match process::run_os(&command, None, environment, Duration::from_secs(20)) {
            Outcome::NotStarted(kind) => return error(spawn_error_code(kind)),
            Outcome::TimedOut => return error("TIMEOUTEXPIRED"),
            Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } => stdout,
            Outcome::Undecodable => return error("UNICODEDECODEERROR"),
            Outcome::Exited { .. } => return error("RUNTIMEERROR"),
        };
        let parsed = json::loads(&stdout, json::LOADS);
        let rows = match &parsed {
            Parsed::Value(Value::Array(rows)) => rows,
            Parsed::TooDeep => return error("RECURSIONERROR"),
            _ => return error("RUNTIMEERROR"),
        };
        let mut answer = Vec::new();
        for row in rows.iter().filter(|row| matches!(row, Value::Object(_))) {
            let ci = match ci_status(row.get("statusCheckRollup")) {
                Ok(ci) => ci,
                Err(PoolRefused(code)) => return error(code),
            };
            let field = |key: &str| row.get(key).cloned().unwrap_or(Value::Null);
            answer.push(Value::object(vec![
                ("number", field("number")),
                ("title", field("title")),
                ("url", field("url")),
                (
                    "draft",
                    Value::Bool(row.get("isDraft").is_some_and(Value::truthy)),
                ),
                ("ci", Value::string(ci)),
            ]));
        }
        Value::Array(answer)
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _github(self) -> dict[str, Any]
    fn github(&self) -> Value {
        let mut cache = self.github_cache.lock().expect("github cache lock");
        if let Some((at, value)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(GITHUB_CACHE_SECONDS) {
                return value.clone();
            }
        }
        let mut environment = vec![
            ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
            ("HOME".into(), std::env::var_os("HOME").unwrap_or_default()),
        ];
        environment
            .extend(std::env::vars_os().filter(|(key, _)| key.as_bytes().starts_with(b"GH_")));
        let mut result = Value::Object(Vec::new());
        for repo in &self.config.repos {
            result.set(repo, self.github_repo(repo, &environment));
        }
        *cache = Some((Instant::now(), result.clone()));
        result
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _pool_today(self) -> dict[str, Any]
    fn pool_today(&self) -> Result<Value, PoolRefused> {
        let error = |code: &str| Ok(Value::object(vec![("error", Value::string(code))]));
        let Some(mut command) = self.pool.command(self.config.free_pool_call.as_ref())? else {
            return error("FREE_POOL_UNAVAILABLE");
        };
        let workdir =
            urandom::mkdtemp("agiw-orchestrator-").map_err(|(code, _)| PoolRefused(code))?;
        let Ok(prompt_path) = lane::write_prompt(&workdir, "status") else {
            lane::cleanup(&workdir)?;
            return error("BUDGET_UNAVAILABLE");
        };
        command.push(prompt_path.into_os_string());
        command.extend(
            [
                "--model",
                "gpt-5.4-mini",
                "--max-output",
                "16",
                "--budget-only",
            ]
            .map(OsString::from),
        );
        let Some(home) = std::env::var_os("HOME").or_else(|| agiw_posix_sys::passwd_home(None))
        else {
            lane::cleanup(&workdir)?;
            return Err(PoolRefused("RUNTIMEERROR"));
        };
        let host = vec![
            ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
            ("HOME".into(), home),
        ];
        let outcome = (self.pool.run)(
            &command,
            Some(&workdir),
            &lane::child_env(Some(&workdir), &host),
            Duration::from_secs(30),
        );
        lane::cleanup(&workdir)?;
        let data = match outcome {
            Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } => lane::json_object(&stdout)?,
            Outcome::Undecodable => return Err(PoolRefused("UNICODEDECODEERROR")),
            _ => None,
        };
        let Some(data) = data else {
            return error("BUDGET_UNAVAILABLE");
        };
        let pick = |source: &Value, fields: &[&str]| {
            let mut answer = Value::Object(Vec::new());
            for field in fields {
                if let Some(value) = source.get(field) {
                    answer.set(*field, value.clone());
                }
            }
            answer
        };
        if let Some(budget @ Value::Object(_)) = data.get("budget") {
            return Ok(pick(
                budget,
                &[
                    "utc_day",
                    "developer_billed",
                    "possibly_billed",
                    "totals",
                    "ceiling",
                    "published_cap",
                ],
            ));
        }
        let Some(Value::Object(groups)) = data.get("groups") else {
            return error("BUDGET_UNAVAILABLE");
        };
        let mut answer = pick(&data, &["utc_day", "machine_id", "share"]);
        let mut picked = Value::Object(Vec::new());
        for (name, row) in groups {
            if matches!(row, Value::Object(_)) {
                picked.set(name, pick(row, &["used", "allowed", "billed_models_today"]));
            }
        }
        answer.set("groups", picked);
        Ok(answer)
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def status(self, arguments: dict[str, Any]) -> dict[str, Any]
    pub fn status(&self, arguments: &Value) -> Result<Value, PoolRefused> {
        let rows = self.receipt_rows()?;
        let today = civil_time::now().day_text();
        let today_rows: Vec<&Value> = rows
            .iter()
            .filter(
                |row| matches!(row.get("at"), Some(Value::String(at)) if at.starts_with(&today)),
            )
            .collect();
        let mut total_tokens = PyInt::from_i128(0);
        let mut billed_calls = 0usize;
        let mut billed_tokens = PyInt::from_i128(0);
        for row in &today_rows {
            total_tokens = total_tokens.add(&row_tokens(row)?);
        }
        for row in &today_rows {
            let payer = row.get("payer");
            if payer.is_some_and(Value::truthy) && payer != Some(&Value::string("openai")) {
                billed_calls += 1;
                billed_tokens = billed_tokens.add(&row_tokens(row)?);
            }
        }
        let recent = rows[rows.len().saturating_sub(10)..].to_vec();
        let free_pool = Value::object(vec![
            ("recent", Value::Array(recent)),
            (
                "today",
                Value::object(vec![
                    ("calls", Value::integer(today_rows.len() as i128)),
                    ("total_tokens", Value::Integer(total_tokens.lexeme())),
                    ("billed_calls", Value::integer(billed_calls as i128)),
                    ("billed_tokens", Value::Integer(billed_tokens.lexeme())),
                ]),
            ),
            ("pool_today", self.pool_today()?),
        ]);
        let models = Value::Object(
            MODELS
                .iter()
                .map(|(k, v)| ((*k).into(), Value::string(*v)))
                .collect(),
        );
        let lane_state = Value::object(vec![
            ("models", models),
            ("default", Value::string("terra")),
            ("paused", Value::Bool(self.paused_path().exists())),
            (
                "free_pool_call_found",
                Value::Bool(
                    self.pool
                        .command(self.config.free_pool_call.as_ref())?
                        .is_some(),
                ),
            ),
        ]);
        let mut result = Value::object(vec![
            ("lanes", Value::object(vec![(LANE, lane_state)])),
            ("machines", self.machines()),
            ("free_pool", free_pool),
        ]);
        if arguments.get("include_github").is_none_or(Value::truthy) {
            result.set("github", self.github());
        }
        Ok(result)
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _pause_planning(self) -> None
    fn pause_planning(&self) -> Result<(), PoolRefused> {
        private_file_write(&self.paused_path(), "payer requires review\n")
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _require_guard_success(self, returncode: int) -> None
    fn require_guard_success(&self, code: Option<i32>) -> Result<(), PoolRefused> {
        if code == Some(0) {
            return Ok(());
        }
        let mapped = lane::map_exit(code);
        if mapped == "PAYER_REFUSED" {
            self.pause_planning()?;
        }
        Err(PoolRefused(mapped))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def plan(self, arguments: dict[str, Any]) -> dict[str, Any] argument checks
    fn plan_admission(
        &self,
        arguments: &Value,
    ) -> Result<(PyStr, String, &'static str, Vec<OsString>), PoolRefused> {
        let request = match arguments.get("request") {
            Some(Value::String(text))
                if !text.is_empty() && json::text::codepoints(text).count() <= 4000 =>
            {
                text.clone()
            }
            _ => return Err(PoolRefused("REQUEST_INVALID")),
        };
        let project = match arguments.get("project").and_then(Value::as_str) {
            Some(project) if POOL_PROJECTS.contains(&project) => project.to_owned(),
            _ => return Err(PoolRefused("PROJECT_INVALID")),
        };
        let model = match arguments.get("model") {
            None => MODELS[0].1,
            Some(value) if !hashable(value) => return Err(PoolRefused("TYPEERROR")),
            Some(Value::String(name)) => match MODELS.iter().find(|(key, _)| name == *key) {
                Some((_, model)) => model,
                None => return Err(PoolRefused("MODEL_REFUSED")),
            },
            Some(_) => return Err(PoolRefused("MODEL_REFUSED")),
        };
        let lower = request.to_lowercase();
        if REFUSED_MARKERS.iter().any(|marker| lower.contains(marker)) {
            return Err(PoolRefused("SOURCE_REFUSED"));
        }
        if contains_secret(&request) {
            return Err(PoolRefused("SECRET_VALUE_REFUSED"));
        }
        if check_text(&request).is_some() {
            return Err(PoolRefused("RAW_LOG_REFUSED"));
        }
        if self.paused_path().exists() {
            return Err(PoolRefused("PAYER_PAUSED"));
        }
        let Some(command) = self.pool.command(self.config.free_pool_call.as_ref())? else {
            return Err(PoolRefused("FREE_POOL_UNAVAILABLE"));
        };
        Ok((request, project, model, command))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def plan(self, arguments: dict[str, Any]) -> dict[str, Any] try block
    fn plan_call(
        &self,
        command: &[OsString],
        workdir: &Path,
        fields: &mut Option<Value>,
    ) -> Result<Value, PoolRefused> {
        let host = lane::host_environment();
        let mut env = lane::child_env(Some(workdir), &host);
        let key_fd = lane::KeyFd::open(&host).map_err(|_| PoolRefused("CALLER_UNAVAILABLE"))?;
        if let Some(fd) = &key_fd {
            env.push((lane::KEY_FD_ENV.into(), fd.raw().to_string().into()));
        }
        let stdout = match (self.pool.run)(command, Some(workdir), &env, Duration::from_secs(150)) {
            Outcome::TimedOut => return Err(PoolRefused("TIMEOUT")),
            Outcome::Undecodable => return Err(PoolRefused("UNICODEDECODEERROR")),
            Outcome::NotStarted(kind) => return Err(PoolRefused(spawn_error_code(kind))),
            Outcome::Exited { code, stdout, .. } => {
                self.require_guard_success(code)?;
                stdout
            }
        };
        let data = lane::json_object(&stdout)?.ok_or(PoolRefused("OUTPUT_INVALID"))?;
        let found = lane::script_fields(&data)?;
        *fields = Some(found.clone());
        if found.get("payer") != Some(&Value::string("openai")) {
            self.pause_planning()?;
            return Err(PoolRefused("PAYER_REFUSED"));
        }
        let output = found
            .get("output_text")
            .and_then(Value::as_pystr)
            .ok_or(PoolRefused("OUTPUT_INVALID"))?;
        let parsed = parse_plan_brief(output)?;
        let field = |key: &str| found.get(key).cloned().unwrap_or(Value::Null);
        Ok(Value::object(vec![
            ("brief", parsed),
            ("model_served", field("model_served")),
            ("response_id", field("response_id")),
            (
                "usage",
                found
                    .get("usage")
                    .cloned()
                    .unwrap_or(Value::Object(Vec::new())),
            ),
            ("payer", field("payer")),
        ]))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def plan(self, arguments: dict[str, Any]) -> dict[str, Any]
    pub fn plan(&self, arguments: &Value) -> Result<Value, PoolRefused> {
        let (request, project, model, mut command) = self.plan_admission(arguments)?;
        let workdir =
            urandom::mkdtemp("agiw-orchestrator-").map_err(|(code, _)| PoolRefused(code))?;
        let Some(request) = request.as_str() else {
            lane::write_prompt(&workdir, "").map_err(io_refused)?;
            return Err(PoolRefused("UNICODEENCODEERROR"));
        };
        let prompt =
            "Draft a concise task brief as a JSON object. Keys: title, goal, steps (at most 8), \
acceptance (at most 5), risks (at most 3), lane_hint \
(codex, opencode, pc-worker, monterey-worker, or human). \
Do not execute anything. Request:\n"
                .to_string()
                + request;
        let prompt_path = lane::write_prompt(&workdir, &prompt).map_err(io_refused)?;
        command.push(prompt_path.into_os_string());
        command.extend(
            [
                "--model",
                model,
                "--project",
                &project,
                "--source",
                "spec",
                "--lane",
                LANE,
                "--no-reroute",
                "--timeout",
                "120",
                "--max-output",
                &MAX_OUTPUT.to_string(),
            ]
            .map(OsString::from),
        );
        let mut fields: Option<Value> = None;
        let answer = self.plan_call(&command, &workdir, &mut fields);
        let found = fields.unwrap_or(Value::Object(Vec::new()));
        let field = |key: &str| found.get(key).cloned().unwrap_or(Value::Null);
        let code = match &answer {
            Ok(_) => "COMPLETED",
            Err(PoolRefused(code)) => code,
        };
        let receipt = Value::object(vec![
            ("at", Value::string(civil_time::now().iso())),
            ("lane", Value::string(LANE)),
            ("tool", Value::string("plan")),
            ("model_requested", Value::string(model)),
            ("model_served", field("model_served")),
            ("response_id", field("response_id")),
            ("payer", field("payer")),
            (
                "usage",
                found
                    .get("usage")
                    .cloned()
                    .unwrap_or(Value::Object(Vec::new())),
            ),
            (
                "outcome",
                Value::string(if code == "COMPLETED" {
                    "COMPLETED"
                } else {
                    "BLOCKED"
                }),
            ),
            ("code", Value::string(code)),
            (
                "prompt_sha256",
                Value::string(sha256::hexdigest(prompt.as_bytes())),
            ),
        ]);
        self.append_receipt(&receipt)?;
        lane::cleanup(&workdir)?;
        answer
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def queue_task(self, arguments: dict[str, Any]) -> dict[str, Any]
    pub fn queue_task(&self, arguments: &Value) -> Result<Value, PoolRefused> {
        let title = match arguments.get("title") {
            Some(Value::String(title))
                if !title.is_empty() && json::text::codepoints(title).count() <= 120 =>
            {
                title.clone()
            }
            _ => return Err(PoolRefused("TITLE_INVALID")),
        };
        let brief = match arguments.get("brief") {
            Some(brief @ Value::String(text)) if json::text::codepoints(text).count() <= 20000 => {
                brief.clone()
            }
            Some(brief @ Value::Object(_)) => brief.clone(),
            _ => return Err(PoolRefused("BRIEF_INVALID")),
        };
        let project = arguments.get("project").cloned().unwrap_or(Value::Null);
        if !hashable(&project) {
            return Err(PoolRefused("TYPEERROR"));
        }
        if !matches!(&project, Value::String(p) if p.as_str().is_some_and(|s| POOL_PROJECTS.contains(&s)) || p == "none")
        {
            return Err(PoolRefused("PROJECT_INVALID"));
        }
        let lane_hint = arguments.get("lane_hint").cloned().unwrap_or(Value::Null);
        if !matches!(lane_hint, Value::Null | Value::String(_)) {
            return Err(PoolRefused("LANE_HINT_INVALID"));
        }
        let brief_text = match &brief {
            Value::String(text) => text.clone(),
            other => json::dumps(other, json::DUMPS_DEFAULT_SORTED).into(),
        };
        if contains_secret(&brief_text) {
            return Err(PoolRefused("SECRET_VALUE_REFUSED"));
        }
        let inbox = self.inbox();
        lane::mkdir_private(&inbox)?;
        let count = match std::fs::read_dir(&inbox) {
            Ok(entries) => {
                let mut count = 0;
                for entry in entries {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(_) => {
                            count = INBOX_LIMIT;
                            break;
                        }
                    };
                    if is_file(&entry.path()).map_err(|_| PoolRefused("INBOX_FULL"))? {
                        count += 1;
                    }
                }
                count
            }
            Err(_) => INBOX_LIMIT,
        };
        if count >= INBOX_LIMIT {
            return Err(PoolRefused("INBOX_FULL"));
        }
        let identifier = format!(
            "{}-{}-{}",
            civil_time::now().stamp(),
            slug(&title),
            urandom::token_hex(3).map_err(io_refused)?
        );
        let record = Value::object(vec![
            ("id", Value::string(identifier.clone())),
            ("created_at", Value::string(civil_time::now().iso())),
            ("lane", Value::string(LANE)),
            ("title", Value::String(title)),
            ("project", project),
            ("lane_hint", lane_hint),
            ("brief", brief),
            ("status", Value::string("queued")),
            (
                "note",
                Value::string("Queued only. agiw-orchestrator never executes tasks."),
            ),
        ]);
        let path = inbox.join(format!("{identifier}.json"));
        let mut encoded = String::new();
        dump_queue_value(&record, self.queue_dump_depth, &mut encoded)?;
        let (tmp, mut handle) = urandom::temporary(&inbox, ".queue-", 238_328, |tmp| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(tmp)
        })
        .map_err(|error| match error {
            urandom::TempError::Entropy(e) | urandom::TempError::Create(_, e) => io_refused(e),
            urandom::TempError::Exhausted => PoolRefused("QUEUE_COLLISION"),
        })?;
        let publish = || -> std::io::Result<()> {
            handle.write_all(encoded.as_bytes())?;
            handle.sync_all()?;
            agiw_posix_sys::peer_feed::finish_write(handle)?;
            std::fs::hard_link(&tmp, &path)
        };
        let result = publish();
        let _ = std::fs::remove_file(&tmp);
        result.map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => PoolRefused("QUEUE_COLLISION"),
            _ => io_refused(error),
        })?;
        Ok(Value::object(vec![
            ("id", Value::string(identifier)),
            (
                "path",
                Value::string(crate::python_str::fsdecode(path.as_os_str())),
            ),
        ]))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def _safe_result_path(self, identifier: str, suffix: str) -> Path | None
    fn safe_result_path(
        &self,
        identifier: &PyStr,
        suffix: &str,
    ) -> Result<Option<PathBuf>, PoolRefused> {
        let results = self.results();
        let base = resolve_task_path(&results)?;
        let Ok(mut filename) = fsencode(identifier) else {
            return Ok(None);
        };
        filename.push(suffix);
        let path = results.join(filename);
        let Ok(resolved) = resolve_task_path(&path) else {
            return Ok(None);
        };
        if !resolved.starts_with(&base) || is_symlink(&path)? || !is_file(&resolved)? {
            return Ok(None);
        }
        Ok(Some(resolved))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any] listing branch
    fn task_listing(&self) -> Result<Value, PoolRefused> {
        let mut entries: Vec<(f64, PyStr)> = Vec::new();
        for directory in [self.inbox(), self.results()] {
            let Ok(listing) = std::fs::read_dir(&directory) else {
                continue;
            };
            let Ok(paths) = listing
                .map(|entry| entry.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()
            else {
                continue;
            };
            for path in paths {
                let Ok(task_file) = is_task_file(&path) else {
                    break;
                };
                let suffix_ok = matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("json" | "md")
                );
                if !(task_file && suffix_ok) {
                    continue;
                }
                let Ok(meta) = path.metadata() else {
                    break;
                };
                let mtime = meta.mtime() as f64 + meta.mtime_nsec() as f64 * 1e-9;
                if let Some(stem) = path.file_stem() {
                    entries.push((mtime, crate::python_str::fsdecode(stem)));
                }
            }
        }
        entries.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut answer: Vec<Value> = Vec::new();
        let mut seen: Vec<PyStr> = Vec::new();
        for (_, item_id) in entries {
            if seen.contains(&item_id) {
                continue;
            }
            let exists = self.safe_result_path(&item_id, ".json")?.is_some()
                || self.safe_result_path(&item_id, ".md")?.is_some();
            answer.push(Value::object(vec![
                ("id", Value::String(item_id.clone())),
                (
                    "status",
                    Value::string(if exists { "done" } else { "queued" }),
                ),
            ]));
            seen.push(item_id);
            if answer.len() == 20 {
                break;
            }
        }
        Ok(Value::object(vec![("tasks", Value::Array(answer))]))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any]
    pub fn task_result(&self, arguments: &Value) -> Result<Value, PoolRefused> {
        let identifier = match arguments.get("id") {
            None | Some(Value::Null) => return self.task_listing(),
            Some(Value::String(id)) if is_task_id(id) => id.clone(),
            Some(_) => return Err(PoolRefused("ID_INVALID")),
        };
        for suffix in [".json", ".md"] {
            if let Some(path) = self.safe_result_path(&identifier, suffix)? {
                let bytes = std::fs::read(&path).map_err(|_| PoolRefused("RESULT_UNREADABLE"))?;
                let text =
                    String::from_utf8(bytes).map_err(|_| PoolRefused("UNICODEDECODEERROR"))?;
                let content: String = universal_newlines(&text).chars().take(20000).collect();
                return Ok(Value::object(vec![
                    ("id", Value::string(identifier)),
                    ("status", Value::string("done")),
                    ("result", Value::string(content)),
                ]));
            }
        }
        let inbox_path = self.inbox().join(format!(
            "{}.json",
            identifier.as_str().ok_or(PoolRefused("ID_INVALID"))?
        ));
        let status = if is_task_file(&inbox_path)? {
            "queued"
        } else {
            "unknown"
        };
        Ok(Value::object(vec![
            ("id", Value::string(identifier)),
            ("status", Value::string(status)),
        ]))
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def call_tool(self, name: str, arguments: Any) -> dict[str, Any]
    pub fn call_tool(&self, name: impl Into<PyStr>, arguments: &Value) -> Value {
        let Value::Object(pairs) = arguments else {
            return tool_error("ARGUMENTS_INVALID");
        };
        let name = name.into();
        let Some(name) = name.as_str() else {
            return tool_error("TOOL_NOT_FOUND");
        };
        let allowed: &[&str] = match name {
            "status" => &["include_github"],
            "plan" => &["request", "project", "model"],
            "queue_task" => &["title", "brief", "project", "lane_hint"],
            "task_result" => &["id"],
            _ => return tool_error("TOOL_NOT_FOUND"),
        };
        if pairs
            .iter()
            .any(|(key, _)| !key.as_str().is_some_and(|key| allowed.contains(&key)))
        {
            return tool_error("ARGUMENTS_INVALID");
        }
        let outcome = match name {
            "status" => self.status(arguments),
            "plan" => self.plan(arguments),
            "queue_task" => self.queue_task(arguments),
            _ => self.task_result(arguments),
        };
        match outcome {
            Ok(result) if exceeds_int_digits(&result) => tool_error("VALUEERROR"),
            Ok(result) => tool_result(result, false),
            Err(PoolRefused(code)) => tool_error(code),
        }
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: def _parser() -> argparse.ArgumentParser
pub fn parser(home: impl Into<PyStr>) -> ArgumentParser {
    let home = home.into();
    let mut parser = ArgumentParser::new("agiw-orchestrator", None);
    parser.add_argument(&["--stdio"], Kind::StoreTrue);
    parser.add_argument(&["--host"], Kind::Store).default =
        Some(argparse::Value::Str("127.0.0.1".into()));
    let port = parser.add_argument(&["--port"], Kind::Store);
    port.type_func = Type::Int;
    port.default = Some(argparse::Value::Int(PyInt::from_i128(18795)));
    parser.add_argument(&["--token-file"], Kind::Store).default = Some(argparse::Value::Str(
        home.clone() + "/.config/agiw/orchestrator-mcp.token",
    ));
    parser.add_argument(&["--no-auth"], Kind::StoreTrue);
    parser.add_argument(&["--allow-origin"], Kind::Append).dest = "allow_origins".to_string();
    parser.add_argument(&["--root"], Kind::Store).default = Some(argparse::Value::Str(
        home + "/pending-review/dot-orchestrator",
    ));
    parser.add_argument(&["--free-pool-call"], Kind::Store);
    parser
        .add_argument(&["--fleet-config"], Kind::Append)
        .default = Some(argparse::Value::List(Vec::new()));
    parser.add_argument(&["--gh"], Kind::Store).default = Some(argparse::Value::Str("gh".into()));
    parser.add_argument(&["--repo"], Kind::Append).dest = "repos".to_string();
    parser
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_removed_before_it_is_resolved_is_absent() {
        let (server, root) = orchestrator();
        let results = server.results();
        let path = results.join("task.md");
        let lookup = |id: &str| server.safe_result_path(&PyStr::from(id), ".md").unwrap();
        std::fs::create_dir(&results).unwrap();
        std::fs::write(&path, "done").unwrap();
        assert_eq!(lookup("task"), Some(path.canonicalize().unwrap()));
        assert!(lookup("missing/task").is_none());

        let outside = root.join("task.md");
        std::fs::rename(&path, &outside).unwrap();
        assert!(lookup("task").is_none());
        assert!(lookup("../task").is_none());
        std::fs::remove_dir(&results).unwrap();
        assert!(lookup("task").is_none());
        assert!(lookup("../task").is_none());
        std::fs::remove_file(outside).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    fn parse(text: &str) -> Value {
        match json::loads(text, json::LOADS) {
            Parsed::Value(v) => v,
            other => panic!("{other:?}"),
        }
    }

    // agiw-suite, agiw/orchestrator_mcp.py: def __init__(self, config: Config)
    fn orchestrator() -> (Orchestrator, PathBuf) {
        let root = urandom::mkdtemp("agiw-orchestrator-test-").expect("mkdtemp");
        let config = Config {
            root: root.clone(),
            free_pool_call: Some("/nonexistent/free_pool_call.py".into()),
            fleet_configs: vec!["/etc/fleet/a.json".into()],
            gh: "/nonexistent/gh".into(),
            repos: vec!["o/r".into()],
        };
        (Orchestrator::new(&root, config), root)
    }

    #[test]
    fn slug_matches_python() {
        assert_eq!(slug("Hello, World!"), "hello-world");
        assert_eq!(slug("!!!"), "task");
        assert_eq!(slug("a".repeat(50)), "a".repeat(40));
        assert_eq!(slug("\u{212a}elvin"), "kelvin");
    }

    #[test]
    fn task_ids() {
        assert!(is_task_id("20261214T115211Z-hello-world-0a1b2c"));
        assert!(is_task_id("20261214T115211Z---0a1b2c"));
        assert!(!is_task_id("20261214T115211Z--0a1b2c"));
        assert!(!is_task_id("20261214T115211Z-UPPER-0a1b2c"));
        assert!(!is_task_id(&format!(
            "20261214T115211Z-{}-0a1b2c",
            "a".repeat(41)
        )));
        assert!(is_task_id(&format!(
            "20261214T115211Z-{}-0a1b2c",
            "a".repeat(40)
        )));
    }

    #[test]
    fn ci_status_cases() {
        assert_eq!(ci_status(None), Ok("none"));
        assert_eq!(
            ci_status(Some(&parse("[{\"conclusion\":\"failure\"}]"))),
            Ok("failure")
        );
        assert_eq!(
            ci_status(Some(&parse("[{\"status\":\"IN_PROGRESS\"}]"))),
            Ok("pending")
        );
        assert_eq!(
            ci_status(Some(&parse(
                "[{\"status\":\"COMPLETED\",\"conclusion\":\"SUCCESS\"}]"
            ))),
            Ok("success")
        );
        assert_eq!(
            ci_status(Some(&parse("[{\"state\":\"SUCCESS\"}]"))),
            Ok("success")
        );
        assert_eq!(ci_status(Some(&parse("5"))), Err(PoolRefused("TYPEERROR")));
    }

    #[test]
    fn ci_status_failure_is_not_hidden() {
        for rollup in [
            "[{\"status\":\"IN_PROGRESS\"},{\"status\":\"COMPLETED\",\"conclusion\":\"FAILURE\"}]",
            "[5,{\"conclusion\":\"FAILURE\"}]",
            "[{\"state\":\"FAILURE\"}]",
            "[{\"state\":\"PENDING\"},{\"state\":\"ERROR\"}]",
        ] {
            assert_eq!(ci_status(Some(&parse(rollup))), Ok("failure"), "{rollup}");
        }
    }

    #[test]
    fn plan_brief_contract() {
        let good = "{\"title\":\"t\",\"goal\":\"g\",\"steps\":[\"s\"],\"acceptance\":[],\"risks\":[],\"lane_hint\":\"human\"}";
        assert!(parse_plan_brief(good).is_ok());
        assert_eq!(
            parse_plan_brief(&good.replace("human", "robot")),
            Err(PoolRefused("OUTPUT_INVALID"))
        );
        assert_eq!(
            parse_plan_brief(&good.replace("\"g\"", "\" \"")),
            Err(PoolRefused("OUTPUT_INVALID"))
        );
    }

    #[test]
    fn queue_then_result() {
        let (orchestrator, root) = orchestrator();
        let queued = orchestrator.call_tool(
            "queue_task",
            &parse("{\"title\":\"Fix it\",\"brief\":{\"b\":1},\"project\":\"nisi\"}"),
        );
        assert_eq!(queued.get("isError"), Some(&Value::Bool(false)));
        let id = match queued.get("structuredContent").and_then(|c| c.get("id")) {
            Some(Value::String(id)) => id.clone(),
            other => panic!("{other:?}"),
        };
        assert!(is_task_id(&id));
        let state = orchestrator
            .task_result(&Value::object(vec![("id", Value::String(id.clone()))]))
            .expect("state");
        assert_eq!(state.get("status"), Some(&Value::string("queued")));
        std::fs::create_dir_all(orchestrator.results()).expect("results");
        std::fs::write(
            orchestrator
                .results()
                .join(format!("{}.md", id.as_str().expect("generated task ID"))),
            "done\r\n",
        )
        .expect("write");
        let done = orchestrator
            .task_result(&Value::object(vec![("id", Value::String(id))]))
            .expect("done");
        assert_eq!(done.get("result"), Some(&Value::string("done\n")));
        let listing = orchestrator
            .task_result(&Value::Object(Vec::new()))
            .expect("listing");
        assert_eq!(
            json::dumps(&listing, json::DUMPS_COMPACT)
                .matches("\"done\"")
                .count(),
            1
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn refusals() {
        let (orchestrator, root) = orchestrator();
        let code = |name: &str, args: &str| {
            let reply = orchestrator.call_tool(name, &parse(args));
            reply
                .get("structuredContent")
                .and_then(|c| c.get("code"))
                .cloned()
        };
        assert_eq!(code("nope", "{}"), Some(Value::string("TOOL_NOT_FOUND")));
        assert_eq!(
            code("status", "{\"x\":1}"),
            Some(Value::string("ARGUMENTS_INVALID"))
        );
        assert_eq!(
            code(
                "queue_task",
                "{\"title\":\"t\",\"brief\":\"b\",\"project\":[1]}"
            ),
            Some(Value::string("TYPEERROR"))
        );
        assert_eq!(
            code(
                "queue_task",
                "{\"title\":\"t\",\"brief\":\"token=abcdefghijklmnopq\",\"project\":\"none\"}"
            ),
            Some(Value::string("SECRET_VALUE_REFUSED"))
        );
        assert_eq!(
            code(
                "plan",
                "{\"request\":\"see notion.so page\",\"project\":\"nisi\"}"
            ),
            Some(Value::string("SOURCE_REFUSED"))
        );
        assert_eq!(
            code(
                "plan",
                "{\"request\":\"x\",\"project\":\"nisi\",\"model\":{}}"
            ),
            Some(Value::string("TYPEERROR"))
        );
        assert_eq!(
            code("plan", "{\"request\":\"x\",\"project\":\"nisi\"}"),
            Some(Value::string("FREE_POOL_UNAVAILABLE"))
        );
        assert_eq!(
            code("task_result", "{\"id\":\"../x\"}"),
            Some(Value::string("ID_INVALID"))
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn status_without_github() {
        let (orchestrator, root) = orchestrator();
        let reply = orchestrator
            .status(&parse("{\"include_github\":false}"))
            .expect("status");
        let text = json::dumps(&reply, json::DUMPS_COMPACT);
        assert!(
            text.starts_with(
                "{\"lanes\":{\"dot-orchestrator\":{\"models\":{\"terra\":\"gpt-5.6-terra\""
            ),
            "{text}"
        );
        assert!(
            text.contains("\"machines\":[{\"config\":\"a.json\",\"error\":\"FILENOTFOUNDERROR\"}]"),
            "{text}"
        );
        assert!(
            text.contains("\"pool_today\":{\"error\":\"FREE_POOL_UNAVAILABLE\"}"),
            "{text}"
        );
        assert!(!text.contains("github"));
        let with_github = orchestrator
            .status(&Value::Object(Vec::new()))
            .expect("status");
        assert_eq!(
            with_github.get("github"),
            Some(&parse("{\"o/r\":{\"error\":\"FILENOTFOUNDERROR\"}}"))
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
