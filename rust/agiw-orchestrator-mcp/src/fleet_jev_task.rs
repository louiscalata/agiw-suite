use crate::fleet_state::{text, FleetError};
use crate::json::Value;
use crate::python_str::strip;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn resolve_jev_task_bin(
    configured: Option<&str>,
    env: &Value,
) -> Result<Option<String>, FleetError> {
    resolve_jev_task_bin_with(configured, env, |path| Path::new(path).is_file())
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn keyword(value: &str) -> String {
    value.to_lowercase()
}

// fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
pub fn resolve_jev_task_bin_with(
    configured: Option<&str>,
    env: &Value,
    is_file: impl FnOnce(&str) -> bool,
) -> Result<Option<String>, FleetError> {
    let Some(value) = configured.or_else(|| env.get("AGIW_JEV_TASK").and_then(text)) else {
        return Ok(None);
    };
    let value = strip(value);
    Ok(match keyword(value).as_str() {
        "" | "off" | "0" | "false" => None,
        "auto" => crate::free_pool_lane::which("jev-task", std::env::var("PATH").ok().as_deref()),
        _ => {
            let path =
                crate::posix_path::try_expanduser(value, std::env::var("HOME").ok().as_deref())
                    .map_err(|message| FleetError {
                        code: "VALUEERROR",
                        message: message.into(),
                    })?;
            is_file(&path).then_some(path)
        }
    })
}

use crate::json::{self, Parsed};
use crate::python_str::{decimal_value, float_from_str, is_word, isspace, lstrip, splitlines};
use crate::{free_pool_lane, process::Outcome, urandom};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT: f64 = 30.0;
const UNAVAILABLE: &str = "JEV_UNAVAILABLE";
const INVALID: &str = "JEV_INVALID_OUTPUT";

// fleet_jev_task.py: def _unavailable(code="JEV_UNAVAILABLE", stage="no_analyzer")
pub fn unavailable(code: &str, stage: &str) -> Value {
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
    n.filter(|s| *s > 0.0).unwrap_or(DEFAULT_TIMEOUT)
}

// fleet_jev_task.py: def _command(bin_path, args)
pub fn command(bin_path: &str, args: Vec<String>, python: &str) -> Vec<String> {
    let mut cmd = Vec::new();
    if bin_path.to_ascii_lowercase().ends_with(".py") {
        cmd.push(python.to_owned())
    }
    cmd.push(bin_path.to_owned());
    cmd.extend(args);
    cmd
}

// fleet_jev_task.py: def _child_env(workdir=None, name=os.name, environ=os.environ)
pub fn child_env(workdir: Option<&str>, windows: bool, env: &Value) -> Value {
    let lookup = |k| env.get(k).and_then(text);
    let mut out = Value::object(vec![("PATH", Value::string(lookup("PATH").unwrap_or("")))]);
    if windows {
        let root = lookup("SYSTEMROOT")
            .filter(|s| !s.is_empty())
            .unwrap_or(r"C:\Windows");
        out.set("SYSTEMROOT", Value::string(root));
        out.set(
            "WINDIR",
            Value::string(lookup("WINDIR").filter(|s| !s.is_empty()).unwrap_or(root)),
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
fn write_text(dir: &Path, value: &[u8]) -> PathBuf {
    let path = dir.join("input.txt");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .expect("create input")
        .write_all(value)
        .expect("write input");
    path
}

struct Workdir(PathBuf);
impl Drop for Workdir {
    // fleet_jev_task.py: def _cleanup(workdir)
    fn drop(&mut self) {
        free_pool_lane::cleanup(&self.0).expect("remove analyzer directory")
    }
}

pub struct Invocation<'a> {
    pub argv: Vec<String>,
    pub cwd: &'a Path,
    pub env: Value,
    pub timeout: f64,
}
pub struct Analyzers<'a> {
    bin: Option<String>,
    seconds: f64,
    pre_id: Option<String>,
    pub python: &'a str,
    pub env: &'a Value,
    pub windows: bool,
    pub run: &'a mut dyn FnMut(Invocation<'_>) -> Outcome,
}

// fleet_jev_task.py: def make_analyzers(bin_path, timeout=30)
pub fn make_analyzers<'a>(
    bin_path: Option<&str>,
    timeout: &Value,
    python: &'a str,
    env: &'a Value,
    windows: bool,
    run: &'a mut dyn FnMut(Invocation<'_>) -> Outcome,
) -> Analyzers<'a> {
    Analyzers {
        bin: bin_path
            .filter(|s| Path::new(s).is_file())
            .map(crate::posix_path::abspath),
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
    pub fn pre(&mut self, value: &(impl json::text::Text + ?Sized)) -> Value {
        let id = urandom::token_hex(6);
        self.pre_id = Some(id.clone());
        self.invoke("pre", value, &id)
    }

    // fleet_jev_task.py: def post(text)
    pub fn post(&mut self, value: &(impl json::text::Text + ?Sized)) -> Value {
        self.invoke("post", value, &urandom::token_hex(6))
    }

    // fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None), PEP 383 surrogateescape
    fn invoke(&mut self, phase: &str, value: &(impl json::text::Text + ?Sized), id: &str) -> Value {
        let Some(bin) = &self.bin else {
            return unavailable(UNAVAILABLE, "no_analyzer");
        };
        let tmp = Workdir(urandom::mkdtemp("agiw-jev-"));
        let Ok(bytes) = crate::python_str::fsencode(value) else {
            return unavailable("JEV_ANALYZER_ERROR", phase);
        };
        let path = write_text(&tmp.0, bytes.as_encoded_bytes());
        let mut args = vec![
            phase.into(),
            "--id".into(),
            id.into(),
            "--text".into(),
            path.display().to_string(),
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
                self.pre_id.as_deref().unwrap_or(id).into(),
            ])
        }
        let request = Invocation {
            argv: command(bin, args, self.python),
            env: child_env(tmp.0.to_str(), self.windows, self.env),
            cwd: &tmp.0,
            timeout: self.seconds,
        };
        match (self.run)(request) {
            Outcome::TimedOut => unavailable("JEV_TIMEOUT", phase),
            Outcome::NotStarted(_) => unavailable(UNAVAILABLE, phase),
            Outcome::Undecodable => unavailable(INVALID, phase),
            Outcome::Exited {
                code,
                stdout,
                stderr,
            } => interpret(phase, code.unwrap_or(-1), &stdout, &stderr, &path),
        }
    }
}

// fleet_jev_task.py: def _json_object(stdout)
pub fn json_object(stdout: &str) -> Option<Value> {
    let s = strip(stdout);
    let lines = splitlines(s);
    [
        Some(s),
        lines.last().copied().map(strip),
        lines.first().copied().map(strip),
    ]
    .into_iter()
    .flatten()
    .find_map(|v| match json::loads(v, json::LOADS) {
        Parsed::Value(obj @ Value::Object(_)) => Some(obj),
        _ => None,
    })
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
pub fn last_line(stdout: &str) -> &str {
    splitlines(stdout.trim_end_matches(isspace))
        .last()
        .map_or("", |s| strip(s))
}

// fleet_jev_task.py: def _strip_summary(stdout)
pub fn strip_summary(stdout: &str) -> String {
    let mut lines = splitlines(stdout.trim_end_matches(isspace));
    if let Some(last) = lines.last() {
        let line = strip(last);
        let suffix = line
            .strip_prefix("[pre")
            .or_else(|| line.strip_prefix("[post"));
        if suffix
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|s| !s.contains(']') && !s.starts_with(is_word))
        {
            lines.pop();
        }
    }
    strip(&lines.join("\n")).to_owned()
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
pub fn sibling_verdict(path: &Path) -> Option<String> {
    sibling_paths(path).into_iter().find_map(|file| {
        let info = fs::metadata(&file).ok()?;
        if !info.is_file() || info.len() > 65536 {
            return None;
        }
        let data = fs::read(file).ok()?;
        let text = crate::python_str::fsdecode(std::ffi::OsStr::from_bytes(&data));
        let Parsed::Value(row) = json::loads_unicode(&text, json::LOADS) else {
            return None;
        };
        let s = row.get("statedVerdict")?.as_pystr()?.strip();
        if s.as_str().is_some_and(|s| s.eq_ignore_ascii_case("none")) {
            return None;
        }
        verdict(&s)
    })
}

// fleet_jev_task.py: def _stderr_unavailable(phase, stderr)
pub fn stderr_unavailable(phase: &str, stderr: &str) -> Value {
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
            let code = strip(code);
            let stage = strip(stage);
            return unavailable(
                if code.is_empty() { UNAVAILABLE } else { code },
                if stage.is_empty() { phase } else { stage },
            );
        }
    }
    unavailable(UNAVAILABLE, phase)
}

// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
fn flagged(s: &str) -> Option<&'static str> {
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
            let nonzero = start[..start.len() - tail.len()]
                .chars()
                .any(|c| decimal_value(c) != Some(0));
            return Some(if nonzero { "FLAGGED" } else { "OK" });
        }
    }
    None
}

// fleet_jev_task.py: def _interpret(phase, code, stdout, stderr, text_path)
pub fn interpret(phase: &str, code: i32, stdout: &str, stderr: &str, path: &Path) -> Value {
    let field = if phase == "pre" { "plan" } else { "verdict" };
    let data = json_object(stdout);
    let invalid = || unavailable(INVALID, phase);
    if let Some(row) = &data {
        let lookup = |k| row.get(k).and_then(text);
        let clean = |k| lookup(k).map(strip).filter(|s| !s.is_empty());
        match lookup("status") {
            Some("unavailable") => {
                return unavailable(
                    clean("errorCode").unwrap_or(UNAVAILABLE),
                    clean("stage").unwrap_or(phase),
                )
            }
            Some("ok") => {
                if let Some(v) = row
                    .get(field)
                    .and_then(Value::as_pystr)
                    .filter(|v| !v.strip().is_empty())
                {
                    return ok_value(phase, v);
                } else if phase == "pre" || code != 0 {
                    return invalid();
                }
            }
            _ => return invalid(),
        }
    }
    if matches!(code, 2 | 3) {
        return stderr_unavailable(phase, stderr);
    }
    if code != 0 || data.is_none() && lstrip(stdout).starts_with('{') {
        return invalid();
    }
    if phase == "pre" {
        let plan = strip_summary(stdout);
        return if plan.is_empty() {
            invalid()
        } else {
            ok_value(phase, &plan)
        };
    }
    sibling_verdict(path)
        .or_else(|| flagged(last_line(stdout)).map(String::from))
        .map_or_else(invalid, |v| ok_value(phase, &v))
}
