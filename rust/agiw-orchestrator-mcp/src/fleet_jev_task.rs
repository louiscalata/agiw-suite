use crate::fleet_state::{text, FleetError};
use crate::json::{PyStr, Value};
use crate::python_str::{fs_text, fsdecode, fsencode, fsencode_with_message};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn resolve_jev_task_bin(
    configured: Option<&PyStr>,
    env: &Value,
) -> Result<Option<PyStr>, FleetError> {
    resolve_jev_task_bin_with(configured, env, |path| {
        fsencode(path).is_ok_and(|raw| Path::new(&raw).is_file())
    })
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn keyword(value: &str) -> String {
    value.to_lowercase()
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn resolve_jev_task_bin_with(
    configured: Option<&PyStr>,
    env: &Value,
    is_file: impl FnOnce(&PyStr) -> bool,
) -> Result<Option<PyStr>, FleetError> {
    let Some(value) = configured.or_else(|| env.get("AGIW_JEV_TASK").and_then(Value::as_pystr))
    else {
        return Ok(None);
    };
    let value = value.strip();
    Ok(match value.to_lowercase().as_str() {
        Some("" | "off" | "0" | "false") => None,
        Some("auto") => {
            let path = std::env::var_os("PATH")
                .as_deref()
                .map(fsdecode)
                .unwrap_or_else(|| free_pool_lane::CS_PATH.into());
            free_pool_lane::which_text("jev-task", &path)
        }
        _ => {
            let path = crate::posix_path::try_expanduser_text(
                &value,
                std::env::var_os("HOME").as_deref().map(fsdecode).as_ref(),
            )
            .map_err(|message| FleetError {
                code: "VALUEERROR",
                message: message.into(),
            })?;
            is_file(&path).then_some(path)
        }
    })
}

use crate::json::{self, Parsed};
use crate::python_str::{decimal_value, float_from_str, is_word, isspace, lstrip};
use crate::{free_pool_lane, process::SurrogateOutcome as Outcome, urandom};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT: f64 = 30.0;
const UNAVAILABLE: &str = "JEV_UNAVAILABLE";
const INVALID: &str = "JEV_INVALID_OUTPUT";

// fleet_jev_task.py: def _unavailable(code="JEV_UNAVAILABLE", stage="no_analyzer")
pub fn unavailable(code: impl Into<PyStr>, stage: impl Into<PyStr>) -> Value {
    Value::object(vec![
        ("status", Value::string("unavailable")),
        ("stage", Value::string(stage)),
        ("errorCode", Value::string(code)),
    ])
}

// fleet_jev_task.py: def _timeout_seconds(timeout)
pub fn timeout_seconds(timeout: &Value, env: &Value) -> f64 {
    let n = match timeout {
        Value::Null => env
            .get("AGIW_JEV_TASK_TIMEOUT")
            .and_then(text)
            .and_then(float_from_str),
        Value::String(s) => s.as_str().and_then(float_from_str),
        Value::Bool(b) => Some(f64::from(*b)),
        v => crate::mem_guard_common::number(Some(v)),
    };
    n.filter(|s| *s > 0.0 && *s <= f64::from(i32::MAX) / 1000.0)
        .unwrap_or(DEFAULT_TIMEOUT)
}

// fleet_jev_task.py: def _command(bin_path, args)
pub fn command(bin_path: &PyStr, args: Vec<PyStr>, python: &str) -> Vec<PyStr> {
    let mut cmd = Vec::new();
    if bin_path.to_lowercase().ends_with(".py") {
        cmd.push(python.into())
    }
    cmd.push(bin_path.to_owned());
    cmd.extend(args);
    cmd
}

// fleet_jev_task.py: def _child_env(workdir=None, name=os.name, environ=os.environ)
pub fn child_env(workdir: Option<&PyStr>, windows: bool, env: &Value) -> Value {
    let lookup = |k| env.get(k).and_then(Value::as_pystr);
    let mut out = Value::object(vec![(
        "PATH",
        Value::string(lookup("PATH").cloned().unwrap_or_default()),
    )]);
    if windows {
        let root = lookup("SYSTEMROOT")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| r"C:\Windows".into());
        out.set("SYSTEMROOT", Value::string(&root));
        out.set(
            "WINDIR",
            Value::string(lookup("WINDIR").filter(|s| !s.is_empty()).unwrap_or(&root)),
        );
    }
    let dir = workdir.filter(|v| !v.is_empty());
    for k in if windows {
        &["TEMP", "TMP", "USERPROFILE"][..]
    } else {
        &["TMPDIR"][..]
    } {
        if let Some(v) = dir.or_else(|| if *k == "USERPROFILE" { None } else { lookup(k) }) {
            out.set(*k, Value::string(v))
        }
    }
    if windows {
        for k in ["COMSPEC", "PATHEXT"] {
            if let Some(v) = lookup(k) {
                out.set(k, Value::string(v))
            }
        }
    }
    out
}

// fleet_jev_task.py: def _write_text(workdir, text)
fn write_text(dir: &Path, value: &[u8]) -> io::Result<PathBuf> {
    let path = dir.join("input.txt");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .write_all(value)?;
    Ok(path)
}

struct Workdir(PathBuf);
impl Drop for Workdir {
    // fleet_jev_task.py: def _cleanup(workdir)
    fn drop(&mut self) {
        if free_pool_lane::cleanup(&self.0).is_err() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

pub struct Invocation<'a> {
    pub argv: Vec<PyStr>,
    pub cwd: &'a Path,
    pub env: Value,
    pub timeout: f64,
}

impl Invocation<'_> {
    // fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None)
    pub fn run(self) -> Outcome {
        self.try_run().unwrap_or_else(Outcome::NotStarted)
    }

    // fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None)
    fn try_run(&self) -> Result<Outcome, io::ErrorKind> {
        let invalid = io::ErrorKind::InvalidInput;
        let argv = self
            .argv
            .iter()
            .map(|s| fsencode(s).map_err(|_| invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let Value::Object(items) = &self.env else {
            return Err(invalid);
        };
        if argv.is_empty() {
            return Err(invalid);
        }
        let mut env = Vec::new();
        for (k, v) in items {
            env.push((
                fsencode(k).map_err(|_| invalid)?,
                fsencode(v.as_pystr().ok_or(invalid)?).map_err(|_| invalid)?,
            ));
        }
        Ok(crate::process::run_surrogateescape(
            &argv,
            Some(self.cwd),
            &env,
            std::time::Duration::try_from_secs_f64(self.timeout).map_err(|_| invalid)?,
        ))
    }
}

pub struct Analyzers<'a> {
    bin: Option<PyStr>,
    seconds: f64,
    pre_id: Option<String>,
    pub python: &'a str,
    pub env: &'a Value,
    pub windows: bool,
    pub run: &'a mut dyn FnMut(Invocation<'_>) -> Outcome,
}

// fleet_jev_task.py: def make_analyzers(bin_path, timeout=30)
pub fn make_analyzers<'a>(
    bin_path: Option<&PyStr>,
    timeout: &Value,
    python: &'a str,
    env: &'a Value,
    windows: bool,
    run: &'a mut dyn FnMut(Invocation<'_>) -> Outcome,
) -> Analyzers<'a> {
    Analyzers {
        bin: bin_path
            .and_then(|s| fsencode(s).ok())
            .filter(|s| Path::new(s).is_file())
            .and_then(|s| crate::posix_path::absolute_path(Path::new(&s)).ok())
            .map(|path| fsdecode(path.as_os_str())),
        seconds: timeout_seconds(timeout, env),
        pre_id: None,
        python,
        env,
        windows,
        run,
    }
}

impl Analyzers<'_> {
    // fleet_jev_task.py: def pre(text)
    pub fn pre(&mut self, value: &(impl json::text::Text + ?Sized)) -> Result<Value, &'static str> {
        self.try_invoke("pre", value).map_err(|e| e.code)
    }

    // fleet_jev_task.py: def post(text)
    pub fn post(
        &mut self,
        value: &(impl json::text::Text + ?Sized),
    ) -> Result<Value, &'static str> {
        self.try_invoke("post", value).map_err(|e| e.code)
    }

    // fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None), PEP 383 surrogateescape
    pub fn try_invoke(
        &mut self,
        phase: &str,
        value: &(impl json::text::Text + ?Sized),
    ) -> Result<Value, FleetError> {
        let Some(bin) = &self.bin else {
            return Ok(unavailable(UNAVAILABLE, "no_analyzer"));
        };
        if !self.seconds.is_finite() || self.seconds > i64::MAX as f64 * 1e-9 {
            return Ok(unavailable("JEV_ANALYZER_ERROR", phase));
        }
        let io_error = |e| crate::tool_programs::io_error(e, None);
        let id = urandom::token_hex(6).map_err(io_error)?;
        if phase == "pre" {
            self.pre_id = Some(id.clone());
        }
        let tmp = Workdir(
            urandom::mkdtemp("agiw-jev-")
                .map_err(|(code, message)| FleetError { code, message })?,
        );
        let bytes =
            fsencode_with_message(value).map_err(|(code, message)| FleetError { code, message })?;
        let path = write_text(&tmp.0, bytes.as_encoded_bytes()).map_err(io_error)?;
        let mut args = vec![
            phase.into(),
            "--id".into(),
            id.as_str().into(),
            "--text".into(),
            fsdecode(path.as_os_str()),
            "--driver".into(),
            "never".into(),
            "--kind".into(),
            if phase == "pre" {
                "draft".into()
            } else {
                "review".into()
            },
        ];
        if phase == "post" {
            args.extend([
                "--pre-id".into(),
                self.pre_id.as_deref().unwrap_or(&id).into(),
            ])
        }
        let request = Invocation {
            argv: command(bin, args, self.python),
            env: child_env(Some(&fsdecode(tmp.0.as_os_str())), self.windows, self.env),
            cwd: &tmp.0,
            timeout: self.seconds,
        };
        Ok(match (self.run)(request) {
            Outcome::TimedOut => unavailable("JEV_TIMEOUT", phase),
            Outcome::NotStarted(_) => unavailable(UNAVAILABLE, phase),
            Outcome::Undecodable => unavailable(INVALID, phase),
            Outcome::Exited {
                code,
                stdout,
                stderr,
            } => return interpret(phase, code.unwrap_or(-1), &stdout, &stderr, &path),
        })
    }
}

// fleet_jev_task.py: def _json_object(stdout)
pub fn json_object(stdout: impl Into<PyStr>) -> Result<Option<Value>, FleetError> {
    let s = stdout.into().strip();
    let lines = s.splitlines();
    [
        Some(s),
        lines.last().map(PyStr::strip),
        lines.first().map(PyStr::strip),
    ]
    .into_iter()
    .flatten()
    .find_map(|v| match json::loads_unicode(&v, json::LOADS) {
        Parsed::Value(obj @ Value::Object(_)) => Some(Ok(obj)),
        Parsed::TooDeep => Some(Err(recursion_error())),
        _ => None,
    })
    .transpose()
}

// fleet_jev_task.py: def _json_object(stdout)
fn recursion_error() -> FleetError {
    FleetError {
        code: "RECURSIONERROR",
        message: "maximum recursion depth exceeded".into(),
    }
}

// fleet_jev_task.py: def _ok_value(phase, value)
fn verdict(value: &json::PyStr) -> Option<String> {
    let v = Value::String(json::text::take(&value.strip(), 64));
    free_pool_lane::token(Some(&v), "_.-", 63).ok()
}

// fleet_jev_task.py: def _ok_value(phase, value)
pub fn ok_value(phase: &str, value: impl Into<json::PyStr>) -> Value {
    let value = value.into();
    let (key, item) = if phase == "pre" {
        ("plan", Value::String(value))
    } else if let Some(v) = verdict(&value) {
        ("verdict", Value::string(v))
    } else {
        return unavailable(INVALID, phase);
    };
    Value::object(vec![("status", Value::string("ok")), (key, item)])
}

// fleet_jev_task.py: def _last_line(stdout)
pub fn last_line(stdout: impl Into<PyStr>) -> PyStr {
    stdout
        .into()
        .strip()
        .splitlines()
        .last()
        .map(PyStr::strip)
        .unwrap_or_default()
}

// fleet_jev_task.py: def _strip_summary(stdout)
pub fn strip_summary(stdout: impl Into<PyStr>) -> PyStr {
    let mut lines = stdout.into().strip().splitlines();
    if let Some(last) = lines.last() {
        let line = last.strip();
        let prefix = if line.starts_with("[pre") {
            Some(4)
        } else if line.starts_with("[post") {
            Some(5)
        } else {
            None
        };
        if prefix.is_some_and(|n| {
            line.ends_with("]")
                && !line.slice(n, line.len() - 1).contains("]")
                && !line
                    .codepoints()
                    .nth(n)
                    .and_then(char::from_u32)
                    .is_some_and(is_word)
        }) {
            lines.pop();
        }
    }
    PyStr::join(&lines, "\n").strip()
}

// fleet_jev_task.py: def _sibling_paths(text_path)
pub fn sibling_paths(path: &Path) -> Vec<PathBuf> {
    let mut first = path.as_os_str().to_owned();
    first.push(".jevpost.json");
    let mut paths = vec![PathBuf::from(first)];
    let other = path.with_extension("jevpost.json");
    if other != paths[0] {
        paths.push(other)
    }
    paths
}

// fleet_jev_task.py: def _sibling_verdict(text_path), PEP 383 surrogateescape
pub fn sibling_verdict(path: &Path) -> Result<Option<String>, FleetError> {
    sibling_paths(path)
        .into_iter()
        .find_map(|file| {
            let info = fs::metadata(&file).ok()?;
            if !info.is_file() || info.len() > 65536 {
                return None;
            }
            let data = fs::read(file).ok()?;
            let text = crate::python_str::fsdecode(std::ffi::OsStr::from_bytes(&data));
            let row = match json::loads_unicode(&text, json::LOADS) {
                Parsed::Value(row) => row,
                Parsed::TooDeep => return Some(Err(recursion_error())),
                Parsed::Invalid => return None,
            };
            let s = row.get("statedVerdict")?.as_pystr()?.strip();
            if s.as_str().is_some_and(|s| s.eq_ignore_ascii_case("none")) {
                return None;
            }
            verdict(&s).map(Ok)
        })
        .transpose()
}

// fleet_jev_task.py: def _stderr_unavailable(phase, stderr)
pub fn stderr_unavailable(phase: &str, stderr: impl Into<PyStr>) -> Value {
    let raw = stderr.into();
    let stderr = fs_text(&raw, Some(char::REPLACEMENT_CHARACTER));
    for (_, tail) in stderr
        .match_indices("[unavailable")
        .map(|(i, s)| (i, &stderr[i + s.len()..]))
    {
        if !tail.starts_with(isspace) {
            continue;
        }
        let head = lstrip(tail);
        let Some(space) = head.find(isspace) else {
            continue;
        };
        let Some((prefix, rest)) = head[space..].split_once(':') else {
            continue;
        };
        if prefix.contains(']') {
            continue;
        }
        let Some((reason, _)) = rest.split_once(';') else {
            continue;
        };
        if reason.contains(']') {
            continue;
        }
        for (i, _) in reason.match_indices("at") {
            let code = &reason[..i];
            let stage = &reason[i + 2..];
            if !code.ends_with(isspace)
                || !stage.starts_with(isspace)
                || code.chars().count() < 2
                || stage.chars().count() < 2
            {
                continue;
            }
            let start = stderr[..stderr.len() - rest.len()].chars().count();
            let mid = start + code.chars().count();
            let code = raw.slice(start, mid).strip();
            let stage = raw.slice(mid + 2, mid + 2 + stage.chars().count()).strip();
            return unavailable(
                if code.is_empty() {
                    UNAVAILABLE.into()
                } else {
                    code
                },
                if stage.is_empty() {
                    phase.into()
                } else {
                    stage
                },
            );
        }
    }
    unavailable(UNAVAILABLE, phase)
}

// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
fn flagged(s: &str) -> Result<Option<&'static str>, FleetError> {
    let digit = |c| decimal_value(c).is_some();
    let mut tail = s;
    while let Some(i) = tail.find(digit) {
        let start = &tail[i..];
        tail = start.trim_start_matches(digit);
        let Some(rest) = lstrip(tail).strip_prefix('/') else {
            continue;
        };
        let total = lstrip(rest);
        let end = total.trim_start_matches(digit);
        if end.len() < total.len() && end.starts_with(isspace) && lstrip(end).starts_with("flagged")
        {
            let digits = &start[..start.len() - tail.len()];
            let count = digits.chars().count();
            if count > json::INT_MAX_STR_DIGITS {
                return Err(FleetError {
                    code: "VALUEERROR",
                    message: format!("Exceeds the limit ({} digits) for integer string conversion: value has {count} digits; use sys.set_int_max_str_digits() to increase the limit", json::INT_MAX_STR_DIGITS),
                });
            }
            let nonzero = digits.chars().any(|c| decimal_value(c) != Some(0));
            return Ok(Some(if nonzero { "FLAGGED" } else { "OK" }));
        }
    }
    Ok(None)
}

// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
pub fn interpret(
    phase: &str,
    code: i32,
    stdout: impl Into<PyStr>,
    stderr: impl Into<PyStr>,
    path: &Path,
) -> Result<Value, FleetError> {
    let stdout = stdout.into();
    let field = if phase == "pre" { "plan" } else { "verdict" };
    let data = json_object(&stdout)?;
    let invalid = || Ok(unavailable(INVALID, phase));
    if let Some(row) = &data {
        let lookup = |k| row.get(k).and_then(text);
        let clean = |k| {
            row.get(k)
                .and_then(Value::as_pystr)
                .map(PyStr::strip)
                .filter(|s| !s.is_empty())
        };
        match lookup("status") {
            Some("unavailable") => {
                return Ok(unavailable(
                    clean("errorCode").unwrap_or_else(|| UNAVAILABLE.into()),
                    clean("stage").unwrap_or_else(|| phase.into()),
                ))
            }
            Some("ok") => {
                if let Some(v) = row
                    .get(field)
                    .and_then(Value::as_pystr)
                    .filter(|v| !v.strip().is_empty())
                {
                    return Ok(ok_value(phase, v));
                } else if phase == "pre" || code != 0 {
                    return invalid();
                }
            }
            _ => return invalid(),
        }
    }
    if matches!(code, 2 | 3) {
        return Ok(stderr_unavailable(phase, stderr));
    }
    if code != 0 || data.is_none() && stdout.strip().starts_with("{") {
        return invalid();
    }
    if phase == "pre" {
        let plan = strip_summary(stdout);
        return if plan.is_empty() {
            invalid()
        } else {
            Ok(ok_value(phase, &plan))
        };
    }
    if let Some(value) = sibling_verdict(path)? {
        return Ok(ok_value(phase, value));
    }
    flagged(&fs_text(
        &last_line(stdout),
        Some(char::REPLACEMENT_CHARACTER),
    ))?
    .map_or_else(invalid, |v| Ok(ok_value(phase, v)))
}
