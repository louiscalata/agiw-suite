use super::*;
use agiw_orchestrator_mcp::eci_fast_check_adapter::{PARSE_VERSION, SCORER_ID};

#[path = "discovery.rs"]
mod discovery;

const MODEL: &str = "fixture-model";

#[test]
fn screening_versions() {
    assert_eq!(SCORER_ID, "fast-check-screening-final-v4");
    assert_eq!(PARSE_VERSION, "fast-check-parse-v4");
}

#[derive(Debug)]
struct GateError {
    code: &'static str,
    message: String,
}

type GateResult<T> = Result<T, GateError>;

impl From<ValidationError> for GateError {
    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
    fn from(error: ValidationError) -> Self {
        Self {
            code: error.code(),
            message: error.0,
        }
    }
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn response(message: &str) -> GateError {
    GateError {
        code: "RESPONSEERROR",
        message: message.to_owned(),
    }
}

struct Replay<'a> {
    stages: std::slice::Iter<'a, Value>,
    calls: std::slice::Iter<'a, Value>,
    requests: Vec<Value>,
    template: &'a Value,
}

impl Replay<'_> {
    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
    fn stage(&mut self, method: &str, result: Result<Value, &GateError>) {
        let call = self.stages.next().expect("unexpected adapter call");
        assert_eq!(at(call, "method"), &s(method));
        assert!(array(at(call, "args")).is_empty());
        assert!(pairs(at(call, "kwargs")).is_empty());
        compare_outcome(method, call, result.as_ref().map_err(|&e| e));
    }

    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn request(&mut self, path: &str, array: bool) -> GateResult<Value> {
        let call = self.calls.next().expect("unexpected discovery request");
        let mut kwargs = Value::object(vec![("optional", Value::Bool(true))]);
        if array {
            kwargs.set("array", Value::Bool(true));
        }
        assert_eq!(at(call, "args"), &Value::Array(vec![s("GET"), s(path)]));
        assert_eq!(at(call, "kwargs"), &kwargs);
        self.requests
            .push(Value::Array(vec![s("GET"), s(path), Value::Null]));
        if let Some(error) = call.get("raise") {
            assert_eq!(at(error, "type"), &s("ResponseError"));
            return Err(response(text(at(error, "message"))));
        }
        Ok(at(call, "return").clone())
    }

    // eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
    fn settings(&self, ctx: &Value, backend_version: &Value) -> Value {
        let template = Value::object(vec![
            ("template", self.template.clone()),
            ("demonstrations", Value::Object(Vec::new())),
        ]);
        let hash = digest(&template);
        let max_tokens = if ctx == &Value::Null {
            16384
        } else {
            count(ctx).min(16384)
        };
        Value::object(vec![
            ("scorer_id", s(SCORER_ID)),
            ("parse_version", s(PARSE_VERSION)),
            ("prompt_template_id", s("fast-check-question-choices-v2")),
            ("prompt_template_version", s("fast-check-template-v2")),
            ("prompt_template", template),
            ("prompt_template_sha256", s(&hash)),
            ("evaluation_scope", s("screening; not an ECI score")),
            ("backend", s("openai-compatible")),
            ("backend_version", backend_version.clone()),
            ("temperature", num(0)),
            ("max_tokens", num(max_tokens)),
            ("ctx", ctx.clone()),
            ("seed", num(42)),
            ("stop", Value::Array(Vec::new())),
            (
                "system_message",
                at(self.template, "system_message").clone(),
            ),
            ("n_epochs", num(1)),
            ("request_timeout_s", num(180)),
            ("request_retry_limit", num(1)),
            ("context_cap_policy", s("utf8-bytes-plus-chat-framing-v1")),
            ("chat_template_kwargs", Value::Null),
        ])
    }

    // eci_fast_check_adapter.py: def answer(self, row, *, benchmark, spec)
    fn completion(&mut self, row: &Value, settings: &Value, reply: &Value) {
        let choices = array(at(row, "choices"))
            .iter()
            .enumerate()
            .map(|(i, v)| format!("{}. {}", char::from(b'A' + i as u8), text(v)))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = text(at(self.template, "choice"))
            .replace("{question}", text(at(row, "question")))
            .replace("{choices}", &choices);
        let system = at(settings, "system_message");
        let messages = Value::Array(vec![
            Value::object(vec![("role", s("system")), ("content", system.clone())]),
            Value::object(vec![("role", s("user")), ("content", s(&prompt))]),
        ]);
        let mut limit = count(at(settings, "max_tokens"));
        let ctx = at(settings, "ctx");
        if ctx != &Value::Null {
            limit = limit.min(count(ctx) - (16 + text(system).len() + 8 + prompt.len() + 8) - 1);
        }
        let payload = Value::object(vec![
            ("model", s(MODEL)),
            ("messages", messages),
            ("temperature", num(0)),
            ("seed", num(42)),
            ("max_tokens", num(limit)),
            ("stop", Value::Array(Vec::new())),
            ("stream", Value::Bool(false)),
        ]);
        let request = Value::Array(vec![s("POST"), s("/v1/chat/completions"), payload]);
        let call = self.calls.next().expect("unexpected completion request");
        assert_eq!(at(call, "args"), &request);
        assert!(pairs(at(call, "kwargs")).is_empty());
        assert_eq!(at(call, "return"), reply);
        self.requests.push(request);
    }
}

// eci_fast_check_adapter.py: def atomic_json(path, value)
fn write_json(path: &Path, value: &Value) {
    let settings = json::Dumps {
        indent: Some(2),
        ..json::DUMPS_INDENT_1
    };
    fs::write(path, format!("{}\n", json::dumps(value, settings))).unwrap();
}

// eci_fast_check_adapter.py: def run(base_url, model_id, sample_files, output_dir, **kwargs)
fn run_adapter(receipt: &Value, replay: &mut Replay<'_>, folder: &Path) -> GateResult<Value> {
    let call = at(receipt, "call");
    assert_eq!(
        array(at(call, "args")),
        &[
            s("http://127.0.0.1:1"),
            s(MODEL),
            Value::Array(vec![s("sample.json")]),
            s("output")
        ]
    );
    let trace = at(receipt, "trace");
    let inputs = discovery::gate_inputs(replay, at(trace, "datasets"), at(call, "kwargs"))?;
    assert_eq!(&inputs, at(trace, "input"), "arguments to run_check");
    fs::create_dir(folder).unwrap();
    let lock = fs::File::create_new(folder.join("adapter.lock")).unwrap();
    lock.try_lock().unwrap();
    write_json(&folder.join("plan.json"), at(&inputs, "plan"));
    let checkpoint = folder.join("checkpoint.jsonl");
    let runner = Trace::new(&checkpoint);
    let config = Value::object(vec![
        ("checkpoint", Value::Bool(true)),
        ("clock", at(trace, "clock").clone()),
    ]);
    let result = capture_run(
        &inputs,
        &config,
        array(at(trace, "answers")),
        &runner,
        |row| {
            replay.completion(
                row,
                at(&inputs, "runtime_settings"),
                at(receipt, "completion"),
            );
        },
    );
    let actual = runner.receipt();
    assert_eq!(
        canonical(&actual),
        canonical(at(trace, "runner")),
        "checkpoint and clock trace"
    );
    let record = result?;
    write_json(&folder.join("result.json"), &record);
    Ok(record)
}

// test_eci_fast_check_run_check_gates_golden.py: def capture_case(case, module=adapter, directory=None)
fn compare_outcome(name: &str, call: &Value, actual: Result<&Value, &GateError>) {
    if let Some(error) = call.get("raise") {
        let err = actual.unwrap_err();
        assert_eq!(err.code, text(at(error, "type")).to_uppercase(), "{name}");
        assert_eq!(err.message, text(at(error, "message")), "{name}");
    } else {
        assert_eq!(
            canonical(actual.unwrap()),
            canonical(at(call, "return")),
            "{name}"
        );
    }
}

// test_eci_fast_check_run_check_gates_golden.py: def capture_case(case, module=adapter, directory=None)
pub(super) fn compare_gate(receipt: &Value, folder: &Path) {
    let name = text(at(receipt, "name"));
    let call = at(receipt, "call");
    let trace = at(receipt, "trace");
    let mut replay = Replay {
        stages: array(at(trace, "stages")).iter(),
        calls: array(at(trace, "requests")).iter(),
        requests: Vec::new(),
        template: at(receipt, "template"),
    };
    let actual = run_adapter(receipt, &mut replay, folder);
    compare_outcome(name, call, actual.as_ref());
    assert_eq!(replay.stages.len(), 0, "{name} unconsumed adapter stages");
    assert_eq!(replay.calls.len(), 0, "{name} unconsumed adapter calls");
    assert_eq!(
        canonical(&Value::Array(replay.requests)),
        canonical(at(receipt, "requests")),
        "{name} HTTP trace"
    );
    assert_eq!(
        folder.exists(),
        trace.contains_key("input"),
        "{name} run_check reached"
    );
    let mut files = Value::Object(Vec::new());
    if folder.exists() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            files.set(
                entry.file_name().to_str().unwrap(),
                Value::string(fs::read_to_string(entry.path()).unwrap()),
            );
        }
    }
    assert_eq!(
        canonical(&files),
        canonical(at(receipt, "files")),
        "{name} file bytes"
    );
}
