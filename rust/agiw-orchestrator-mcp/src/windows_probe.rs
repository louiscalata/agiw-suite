use crate::inference_stats::{record, StatsError};
use crate::json::{self, PyStr, Value};
use crate::python_str::{int_from_str, is_word, isprintable, isspace, lstrip};
use std::io::Write;

pub const PROMPT: &str = "Reply with exactly the word READY and nothing else.";
pub const PREFERRED: [&str; 1] = ["gpt-oss-20b"];
pub const CODES: [&str; 17] = [
    "OWNER_BUSY",
    "OWNER_UNSAFE",
    "PENDING_EXISTS",
    "PUBLICATION_UNCERTAIN",
    "PUBLICATION_INVALID",
    "RESULT_INVALID",
    "TIMEOUT",
    "PENDING_INVALID",
    "LANE_BUSY",
    "LANE_UNKNOWN",
    "LANE_UNAVAILABLE",
    "LANE_UNSAFE",
    "PUBLICATION_INTERRUPTED",
    "PUBLICATION_BINDING_FAILED",
    "PUBLICATION_BUDGET_EXHAUSTED",
    "OWNER_LOCK_REPLACED",
    "PENDING_CHANGED",
];

#[derive(Default)]
pub struct Failure {
    pub transport: bool,
    pub code: Option<String>,
    pub job_id: Option<PyStr>,
}

pub trait Owner {
    // windows_probe.py: def main(argv: list[str]) -> int
    fn load(&mut self) -> Result<(), Failure>;
    // windows_probe.py: def main(argv: list[str]) -> int
    fn enter(&mut self) -> Result<(), Failure>;
    // windows_probe.py: def main(argv: list[str]) -> int
    fn status(&mut self) -> Result<Value, Failure>;
    // windows_probe.py: def main(argv: list[str]) -> int
    fn request(&mut self, prompt: &str, model: &str, timeout: u8) -> Result<Value, Failure>;
    // windows_probe.py: def main(argv: list[str]) -> int
    fn pending(&mut self) -> Result<Value, Failure>;
    // windows_probe.py: def main(argv: list[str]) -> int
    fn exit(&mut self) -> Result<(), Failure>;
}

pub type Output = Result<u8, (&'static str, String)>;

enum Response {
    Emitted(Output),
    Reply(Value),
}

// windows_probe.py: def _emit(value: dict) -> int
pub fn emit(value: &Value, stdout: &mut dyn Write) -> Output {
    let out = json::dumps(value, json::DUMPS_COMPACT);
    stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(|error| {
            if error.raw_os_error().is_some() {
                let exc = crate::mem_guard_common::os_error(&error, None, None);
                (exc.os_error_class(), exc.text())
            } else {
                (crate::http::socket_class(&error), error.to_string())
            }
        })?;
    if let Err(StatsError::AttributeError(message)) = record(value) {
        return Err(("AttributeError", message));
    }
    match value.get("status").and_then(Value::as_str) {
        Some("success") => Ok(0),
        _ => Ok(3),
    }
}

// windows_probe.py: def probe_answered(output: object) -> bool
fn probe_uppercase(output: &PyStr) -> String {
    let mut text = String::new();
    for point in output.codepoints() {
        let c = char::from_u32(point).unwrap_or(char::REPLACEMENT_CHARACTER);
        let upper = c.to_uppercase();
        // Case mappings involve printable characters. Ignore newer mappings if
        // either side is unassigned in Python 3.13's Unicode 15.1 tables.
        if c.is_ascii() || (isprintable(c) && upper.clone().all(isprintable)) {
            text.extend(upper);
        } else {
            text.push(c);
        }
    }
    text
}

// windows_probe.py: def probe_answered(output: object) -> bool
pub fn probe_answered(output: &Value) -> bool {
    let Value::String(text) = output else {
        return false;
    };
    let text = probe_uppercase(text);
    for (index, _) in text.match_indices("NOT") {
        let after = &text[index + 3..];
        if !text[..index].ends_with(is_word)
            && after.starts_with(isspace)
            && lstrip(after)
                .strip_prefix("READY")
                .is_some_and(|rest| !rest.starts_with(is_word))
        {
            return false;
        }
    }
    text.match_indices("READY").any(|(index, word)| {
        !text[..index].ends_with(is_word) && !text[index + word.len()..].starts_with(is_word)
    })
}

// windows_probe.py: def main(argv: list[str]) -> int
fn not_run(code: &str, stdout: &mut dyn Write) -> Output {
    let value = Value::object(vec![
        ("status", Value::string("not-run")),
        ("code", Value::string(code)),
    ]);
    emit(&value, stdout)
}

// windows_probe.py: def main(argv: list[str]) -> int
fn failed(error: &Failure, request: bool, job: Option<PyStr>, stdout: &mut dyn Write) -> Output {
    if !request && !error.transport {
        return not_run("PROBE_FAILED", stdout);
    }
    let code = error
        .code
        .as_deref()
        .filter(|code| CODES.contains(code))
        .unwrap_or(if error.transport {
            "TRANSPORT_ERROR"
        } else {
            "PROBE_FAILED"
        });
    let value = Value::object(vec![
        (
            "status",
            Value::string(if job.is_some() {
                "unresolved"
            } else {
                "not-run"
            }),
        ),
        ("code", Value::string(code)),
        ("jobId", job.map_or(Value::Null, Value::string)),
    ]);
    emit(&value, stdout)
}

// windows_probe.py: def main(argv: list[str]) -> int
fn ready_model(state: &Value) -> Option<&'static str> {
    let Value::Array(models) = state.get("models")? else {
        return None;
    };
    if state.get("ok") != Some(&Value::Bool(true))
        || !models
            .iter()
            .all(|m| matches!(m, Value::String(name) if !name.strip().is_empty()))
    {
        return None;
    }
    PREFERRED
        .into_iter()
        .find(|name| models.contains(&Value::string(name)))
}

// windows_probe.py: def main(argv: list[str]) -> int
fn request(
    owner: &mut impl Owner,
    seconds: u8,
    stdout: &mut dyn Write,
) -> Result<Response, Failure> {
    let Some(model) = ready_model(&owner.status()?) else {
        return Ok(Response::Emitted(not_run("WORKER_NOT_READY", stdout)));
    };
    match owner.request(PROMPT, model, seconds) {
        Ok(reply) => Ok(Response::Reply(reply)),
        Err(mut error) => {
            let id = error.job_id.take().or_else(|| {
                let pending = owner.pending().ok()?;
                pending.get("id")?.as_pystr().cloned()
            });
            Ok(Response::Emitted(failed(&error, true, id, stdout)))
        }
    }
}

// windows_probe.py: def main(argv: list[str]) -> int
pub fn main(argv: &[String], owner: &mut impl Owner, stdout: &mut dyn Write) -> Output {
    let seconds = argv.get(1).map_or(60, |arg| int_from_str(arg).unwrap_or(0));
    if !(10..=120).contains(&seconds) {
        return not_run("INVALID_TIMEOUT", stdout);
    }
    if let Err(error) = owner.load() {
        let code = error
            .code
            .as_deref()
            .filter(|value| {
                value.strip_prefix("ROUTER_INSTALL_").is_some_and(|tail| {
                    (1..=40).contains(&tail.len())
                        && tail
                            .bytes()
                            .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
                })
            })
            .unwrap_or("OWNER_UNAVAILABLE");
        return not_run(code, stdout);
    }
    if let Err(err) = owner.enter() {
        return failed(&err, false, None, stdout);
    }
    let response = request(owner, seconds as u8, stdout);
    if let Err(err) = owner.exit() {
        return failed(&err, false, None, stdout);
    }
    let result = match response {
        Err(err) => return failed(&err, false, None, stdout),
        Ok(Response::Emitted(Err(_))) => return not_run("PROBE_FAILED", stdout),
        Ok(Response::Emitted(Ok(code))) => return Ok(code),
        Ok(Response::Reply(value)) => value,
    };
    let Some(Value::String(status)) = result.get("status") else {
        return not_run("RESULT_INVALID", stdout);
    };
    if !matches!(status.as_str(), Some("success") | Some("error")) {
        return not_run("RESULT_INVALID", stdout);
    }
    let field = |key| result.get(key).cloned().unwrap_or(Value::Null);
    let value = Value::object(vec![
        ("status", Value::string(status)),
        ("jobId", field("id")),
        ("model", field("model")),
        ("elapsedSeconds", field("elapsed_seconds")),
        (
            "answered",
            Value::Bool(status == "success" && result.get("output").is_some_and(probe_answered)),
        ),
    ]);
    emit(&value, stdout)
}
