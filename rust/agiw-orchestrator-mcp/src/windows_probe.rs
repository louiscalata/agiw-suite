use crate::inference_stats::{record, StatsError};
use crate::json::{self, Value};
use crate::python_str::{int_from_str, is_word, isspace, lstrip};
use std::io::{self, Write};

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
    pub job_id: Option<String>,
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

type Output = (u8, String, String);

enum Response {
    Emitted(Output),
    Reply(Value),
}

// windows_probe.py: def _emit(value: dict) -> int
pub fn emit(value: &Value) -> Output {
    let out = json::dumps(value, json::DUMPS_COMPACT) + "\n";
    if let Err(StatsError::AttributeError(message)) = record(value) {
        let mut stdout = io::stdout().lock();
        stdout.write_all(out.as_bytes()).expect("write result");
        stdout.flush().expect("flush result");
        panic!("AttributeError: {message}");
    }
    let code = if value.get("status") == Some(&Value::string("success")) {
        0
    } else {
        3
    };
    (code, out, String::new())
}

// windows_probe.py: def probe_answered(output: object) -> bool
pub fn probe_answered(output: &Value) -> bool {
    let Value::String(text) = output else {
        return false;
    };
    let text = crate::python_str::fs_text(text, Some(char::REPLACEMENT_CHARACTER)).to_uppercase();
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
    text.contains("READY")
}

// windows_probe.py: def main(argv: list[str]) -> int
fn not_run(code: &str) -> Output {
    emit(&Value::object(vec![
        ("status", Value::string("not-run")),
        ("code", Value::string(code)),
    ]))
}

// windows_probe.py: def main(argv: list[str]) -> int
fn failed(error: &Failure, request: bool, job: Option<String>) -> Output {
    if !request && !error.transport {
        return not_run("PROBE_FAILED");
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
    emit(&Value::object(vec![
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
    ]))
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
fn request(owner: &mut impl Owner, seconds: u8) -> Result<Response, Failure> {
    let Some(model) = ready_model(&owner.status()?) else {
        return Ok(Response::Emitted(not_run("WORKER_NOT_READY")));
    };
    match owner.request(PROMPT, model, seconds) {
        Ok(reply) => Ok(Response::Reply(reply)),
        Err(mut error) => {
            let id = error.job_id.take().or_else(|| {
                let pending = owner.pending().ok()?;
                match pending.get("id") {
                    Some(Value::String(id)) => id.as_str().map(str::to_owned),
                    _ => None,
                }
            });
            Ok(Response::Emitted(failed(&error, true, id)))
        }
    }
}

// windows_probe.py: def main(argv: list[str]) -> int
pub fn main(argv: &[String], owner: &mut impl Owner) -> Output {
    let seconds = argv.get(1).map_or(60, |arg| int_from_str(arg).unwrap_or(0));
    if !(10..=120).contains(&seconds) {
        return not_run("INVALID_TIMEOUT");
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
        return not_run(code);
    }
    if let Err(err) = owner.enter() {
        return failed(&err, false, None);
    }
    let response = request(owner, seconds as u8);
    if let Err(err) = owner.exit() {
        let (code, out, stderr) = failed(&err, false, None);
        return match response {
            Ok(Response::Emitted((_, prior, _))) => (code, prior + &out, stderr),
            _ => (code, out, stderr),
        };
    }
    let result = match response {
        Err(err) => return failed(&err, false, None),
        Ok(Response::Emitted(out)) => return out,
        Ok(Response::Reply(value)) => value,
    };
    let Some(Value::String(status)) = result.get("status") else {
        return not_run("RESULT_INVALID");
    };
    if !matches!(status.as_str(), Some("success") | Some("error")) {
        return not_run("RESULT_INVALID");
    }
    let field = |key| result.get(key).cloned().unwrap_or(Value::Null);
    emit(&Value::object(vec![
        ("status", Value::string(status)),
        ("jobId", field("id")),
        ("model", field("model")),
        ("elapsedSeconds", field("elapsed_seconds")),
        (
            "answered",
            Value::Bool(status == "success" && result.get("output").is_some_and(probe_answered)),
        ),
    ]))
}
