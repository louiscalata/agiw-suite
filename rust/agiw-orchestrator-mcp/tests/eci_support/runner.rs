use super::*;
use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Temporary(PathBuf);

impl Temporary {
    // test_eci_fast_check_run_check_golden.py: def replay_case(case, module=f)
    fn new() -> Self {
        Self(agiw_orchestrator_mcp::urandom::mkdtemp("eci-golden-").expect("mkdtemp"))
    }
}

impl Drop for Temporary {
    // test_eci_fast_check_run_check_golden.py: def replay_case(case, module=f)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// test_eci_fast_check_run_check_golden.py: def load_tests(loader, tests, pattern)
fn corpus() -> &'static [Value] {
    static CASES: OnceLock<Value> = OnceLock::new();
    let root = CASES.get_or_init(|| {
        let data =
            include_str!("../../../../test_support/eci_fast_check_run_check_golden/cases.json");
        let json::Parsed::Value(value) = json::loads(data, json::LOADS_UNIQUE) else {
            panic!("invalid corpus")
        };
        value
    });
    array(at(root, "cases"))
}

// test_eci_fast_check_run_check_golden.py: def decode(value)
fn decode(value: &Value) -> Value {
    match value {
        Value::Object(_) if value.contains_key("$float") => {
            Value::Float(text(at(value, "$float")).parse().unwrap())
        }
        Value::Object(_) if value.contains_key("$tuple") => decode(at(value, "$tuple")),
        Value::Object(items) => {
            Value::Object(items.iter().map(|(k, v)| (k.clone(), decode(v))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(decode).collect()),
        _ => value.clone(),
    }
}

// test_eci_fast_check_run_check_golden.py: def callback_result(action, module)
fn callback_result(action: &Value) -> AdapterResult {
    if let Some(error) = action.get("raise") {
        let name = text(at(error, "type"));
        if name == "ValidationError" {
            let message = error
                .get("message")
                .map_or("synthetic callback failure", text);
            return Err(AdapterError::Validation(ValidationError::new(message)));
        }
        return Err(AdapterError::Exception {
            name: name.to_owned(),
            attributes: decode(get(error, "attrs")),
            partial: None,
        });
    }
    let value = at(action, "return");
    for (kind, keys) in [
        (
            "$iter_error_dict",
            "parsed finish_reason prompt_tokens completion_tokens seconds",
        ),
        (
            "$contains_error_dict",
            "parsed finish_reason prompt_tokens completion_tokens seconds cut_off answer_value",
        ),
    ] {
        if let Some(evidence) = value.get(kind) {
            return Err(AdapterError::Exception {
                name: "OSError".to_owned(),
                attributes: Value::Null,
                partial: Some(subset(evidence, keys)),
            });
        }
    }
    Ok(decode(value))
}

const OBSERVER: &str = include_str!("runner_oracle.pyfragment");

// eci_fast_check.py: def json_value(value)
fn validate_tagged(value: &Value) -> EciResult<()> {
    match value {
        Value::Object(entries) if entries.len() == 1 && value.contains_key("$tuple") => {
            Err(ValidationError::new("expected JSON data"))
        }
        Value::Object(entries) => entries.iter().try_for_each(|(_, v)| validate_tagged(v)),
        Value::Array(items) => items.iter().try_for_each(validate_tagged),
        _ => Ok(()),
    }
}

struct Trace<'a> {
    path: &'a Path,
    events: RefCell<Vec<Value>>,
    opened: std::cell::Cell<bool>,
}

// test_eci_fast_check_run_check_golden.py: def raise_action(action, module)
fn inject(action: &Value) {
    let kind = text(at(action, "type"));
    let message = action
        .get("message")
        .map_or("synthetic callback failure", text);
    panic!("{kind}: {message}");
}

impl<'a> Trace<'a> {
    // test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            events: RefCell::default(),
            opened: std::cell::Cell::new(false),
        }
    }

    // test_eci_fast_check_run_check_golden.py: def checkpoint_patches(module, config, events, streams)
    fn checkpoint(&self, event: RunEvent<'_>, config: &Value) {
        let mut events = self.events.borrow_mut();
        match event {
            RunEvent::CheckpointOpen(binding, plan) => {
                events.push(Value::Array(vec![
                    s("checkpoint_open"),
                    binding.clone(),
                    plan.clone(),
                ]));
                if let Some(error) = config.get("open_error") {
                    inject(error);
                }
            }
            RunEvent::CheckpointPrior(prior, supersedes) => {
                assert!(!self.opened.replace(true));
                let writer = fs::File::options().append(true).open(self.path).unwrap();
                assert!(
                    matches!(writer.try_lock(), Err(fs::TryLockError::WouldBlock)),
                    "checkpoint must stay locked until the runner closes it"
                );
                let entries = supersedes
                    .iter()
                    .map(|((benchmark, id), hash)| {
                        Value::Array(vec![Value::Array(vec![s(benchmark), s(id)]), hash.clone()])
                    })
                    .collect();
                events.push(Value::Array(vec![
                    s("checkpoint_prior"),
                    Value::Array(prior.to_vec()),
                    Value::Array(entries),
                ]));
            }
            RunEvent::CheckpointAppend(binding, benchmark, observation) => {
                assert!(self.opened.get());
                events.push(Value::Array(vec![
                    s("checkpoint_append"),
                    binding.clone(),
                    benchmark.clone(),
                    observation.clone(),
                ]));
                if let Some(error) = config.get("append_error") {
                    inject(error);
                }
            }
            _ => unreachable!(),
        }
    }

    // test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
    fn receipt(&self) -> Value {
        let mut closed = Vec::new();
        let lines = if self.path.exists() {
            let stream = fs::File::options().append(true).open(self.path).unwrap();
            let released = match stream.try_lock() {
                Ok(()) => {
                    stream.unlock().unwrap();
                    true
                }
                Err(fs::TryLockError::WouldBlock) => false,
                Err(fs::TryLockError::Error(error)) => panic!("{error}"),
            };
            if self.opened.get() {
                closed.push(Value::Bool(released));
            } else {
                assert!(released, "checkpoint still locked after failed open");
            }
            let data = checkpoint_data(self.path);
            Value::Array(pytext(&data).splitlines().into_iter().map(s).collect())
        } else {
            Value::Null
        };
        Value::object(vec![
            ("events", Value::Array(self.events.take())),
            ("streams_closed", Value::Array(closed)),
            ("checkpoint_lines", lines),
        ])
    }
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn capture_run(
    input: &Value,
    config: &Value,
    calls: &[Value],
    trace: &Trace<'_>,
    mut on_answer: impl FnMut(&Value),
) -> EciResult<Value> {
    let mut inputs = input.clone();
    if let Some(overrides) = config.get("overrides") {
        for (key, value) in pairs(overrides) {
            inputs.set(key, decode(value));
        }
    }
    if !get(&inputs, "created_at").truthy() {
        inputs.set("created_at", s("2026-11-12T12:00:00+00:00"));
    }
    let events = &trace.events;
    let ticks = config.get("clock").map(array).unwrap_or(&[]);
    let mut ticks = ticks.iter();
    let mut last = num(0);
    let mut clock = || {
        if let Some(t) = ticks.next() {
            last = t.clone();
        }
        events
            .borrow_mut()
            .push(Value::Array(vec![s("clock"), last.clone()]));
        last.clone()
    };
    let calls = RefCell::new(calls.iter());
    let replay = |args: &[Value], context: &Value| {
        let call = calls.borrow_mut().next().expect("unexpected callback");
        assert_eq!(array(at(call, "args")), args, "callback arguments");
        assert_eq!(at(call, "kwargs"), context, "callback context");
        callback_result(call)
    };
    let mut actions = config.get("answers").map(array).unwrap_or(&[]).iter();
    let mutation = std::cell::Cell::new(None);
    let mut answer = |args: &mut [Value], context: Value| {
        let benchmark = context
            .get("benchmark")
            .cloned()
            .unwrap_or_else(|| s("legacy"));
        let mut spec = context
            .get("spec")
            .cloned()
            .unwrap_or_else(|| Value::object(vec![("item_ids", Value::Array(Vec::new()))]));
        events.borrow_mut().push(Value::Array(vec![
            s("answer"),
            args[0].clone(),
            benchmark,
            spec.clone(),
        ]));
        on_answer(&args[0]);
        let result = replay(args, &context);
        if let Some(action) = actions.next().or_else(|| config.get("default_answer")) {
            mutation.set(Some(action));
            if get(action, "mutate_row_spec").truthy() {
                args[0].set("answer", s("changed"));
                spec.set("item_ids", Value::Array(Vec::new()));
                events.borrow_mut().push(Value::Array(vec![
                    s("callback_mutated_copies"),
                    args[0].clone(),
                    spec,
                ]));
            }
        }
        result
    };
    let signature = match config.get("signature").map(text) {
        Some("legacy") => AdapterSignature::Legacy,
        Some("incompatible") => AdapterSignature::Incompatible,
        _ => AdapterSignature::Context,
    };
    let mut score = |args: &mut [Value], context: Value| {
        events.borrow_mut().push(Value::Array(vec![
            s("score"),
            args[0].clone(),
            args[1].clone(),
            at(&context, "benchmark").clone(),
            at(&context, "spec").clone(),
        ]));
        replay(args, &context)
    };
    let callbacks = RunCallbacks {
        answer: Adapter {
            signature,
            callback: &mut answer,
        },
        score: config.get("score_values").map(|_| Adapter {
            signature: AdapterSignature::Context,
            callback: &mut score,
        }),
        clock: Some(&mut clock),
        checkpoint: get(config, "checkpoint").truthy().then_some(trace.path),
    };
    let result = run_check_with(
        at(&inputs, "plan"),
        at(&inputs, "datasets"),
        &inputs,
        callbacks,
        |event| {
            match event {
                RunEvent::Provenance(value) => validate_tagged(value)?,
                RunEvent::Answered(spec, binding) => {
                    if let Some(action) = mutation.take() {
                        if let Some(updates) = action.get("mutate_plan_spec") {
                            for (key, value) in pairs(updates) {
                                spec.set(key, value.clone());
                            }
                        }
                        if let Some(updates) = action.get("mutate_inputs") {
                            for (key, values) in pairs(updates) {
                                if matches!(
                                    key.as_str(),
                                    Some("model") | Some("hardware") | Some("runtime_settings")
                                ) {
                                    let mut field = at(binding, key.as_str().unwrap()).clone();
                                    for (k, v) in pairs(values) {
                                        field.set(k, decode(v));
                                    }
                                    binding.set(key, field);
                                }
                            }
                        }
                    }
                }
                _ => trace.checkpoint(event, config),
            }
            Ok(())
        },
    );
    assert_eq!(calls.into_inner().len(), 0, "unconsumed callbacks");
    result
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn checkpoint_data(path: &Path) -> Value {
    if path.try_exists().unwrap() {
        let bytes = fs::read(path).unwrap();
        s(fsdecode(OsStr::from_bytes(&bytes)))
    } else {
        Value::Null
    }
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn write_checkpoint(path: &Path, data: &json::PyStr) {
    fs::write(path, fsencode(data).unwrap().as_bytes()).unwrap();
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn read_packet(data: &str) -> Value {
    let json::Parsed::Value(value) = json::loads(data, json::LOADS_UNIQUE) else {
        panic!("invalid callback fixture")
    };
    json_value(&value).unwrap();
    value
}

struct PanicTrace<'a>(Trace<'a>);

impl Drop for PanicTrace<'_> {
    // test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
    fn drop(&mut self) {
        use std::io::Write;
        let reply = Value::Array(vec![self.0.receipt(), checkpoint_data(self.0.path)]);
        writeln!(std::io::stdout().lock(), "\n{}", canonical(&reply)).unwrap();
    }
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn child_run() {
    let args = read_packet(&std::io::read_to_string(std::io::stdin().lock()).unwrap());
    let folder = Temporary::new();
    let path = folder.0.join("checkpoint.jsonl");
    if let Some(data) = at(&args, "checkpoint").as_pystr() {
        write_checkpoint(&path, data);
    }
    let trace = PanicTrace(Trace::new(&path));
    let _ = capture_run(
        at(&args, "input"),
        at(&args, "config"),
        array(at(&args, "calls")),
        &trace.0,
        |_| {},
    );
}

// test_eci_fast_check_run_check_golden.py: def capture_run(case, config, module, path)
fn panic_receipt(
    input: &Value,
    config: &Value,
    calls: &[Value],
    path: &Path,
    error: &Value,
) -> Value {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let folder = path.parent().unwrap();
    let args = Value::object(vec![
        ("input", input.clone()),
        ("config", config.clone()),
        ("calls", Value::Array(calls.to_vec())),
        ("checkpoint", checkpoint_data(path)),
    ]);
    let exchange = Temporary::new();
    let input = exchange.0.join("input.json");
    let output = exchange.0.join("output");
    fs::write(&input, canonical(&args)).unwrap();
    let mut child = agiw_orchestrator_mcp::process::ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runner::run_check_golden", "--nocapture"])
            .env_clear()
            .env("HOME", folder)
            .env("TMPDIR", folder)
            .env("ECI_PANIC_CASE", "stdin")
            .env("RUST_BACKTRACE", "0")
            .stdin(fs::File::open(input).unwrap())
            .stdout(fs::File::create_new(&output).unwrap())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stderr = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!child.0.wait().unwrap().success(), "expected a panic");
    let message = format!(
        "{}: {}",
        text(at(error, "type")),
        text(at(error, "message"))
    );
    assert!(
        stderr.lines().any(|line| line == message),
        "expected {message}, got {stderr}"
    );
    let stdout = fs::read_to_string(output).unwrap();
    let reply = read_packet(
        stdout
            .lines()
            .find(|line| line.starts_with('['))
            .expect("panic trace"),
    );
    let [receipt, checkpoint] = array(&reply) else {
        panic!("invalid panic trace")
    };
    if let Some(data) = checkpoint.as_pystr() {
        write_checkpoint(path, data);
    } else {
        assert!(!path.try_exists().unwrap());
    }
    receipt.clone()
}

// test_eci_fast_check_run_check_golden.py: def replay_case(case, module=f)
fn compare_run(case: &Value, expected: &Value, folder: &Path) {
    let name = text(at(case, "name"));
    fs::create_dir(folder).unwrap();
    let path = folder.join("checkpoint.jsonl");
    if let Some(start) = case.get("initial_checkpoint") {
        write_checkpoint(&path, pytext(start));
    }
    let runs = array(at(case, "runs"));
    assert_eq!(array(expected).len(), runs.len());
    for (config, receipt) in runs.iter().zip(array(expected)) {
        let input = at(case, "input");
        let want = &array(receipt)[0];
        let calls = array(&array(receipt)[1]);
        let trace = Trace::new(&path);
        let actual = match want.get("exception") {
            Some(error)
                if !matches!(
                    text(at(error, "type")),
                    "ValidationError" | "AttributeError"
                ) =>
            {
                panic_receipt(input, config, calls, &path, error)
            }
            error => {
                let result = capture_run(input, config, calls, &trace, |_| {});
                if let Some(error) = error {
                    let err = result.unwrap_err();
                    assert_eq!(err.code(), text(at(error, "type")).to_uppercase(), "{name}");
                    assert_eq!(err.0, text(at(error, "message")), "{name}");
                } else {
                    assert_eq!(
                        canonical(&result.unwrap()),
                        canonical(at(want, "return")),
                        "{name}"
                    );
                }
                trace.receipt()
            }
        };
        assert_eq!(
            canonical(&actual),
            canonical(&subset(want, "events streams_closed checkpoint_lines")),
            "{name} callback sequence and checkpoint"
        );
        let datasets = get(get(config, "overrides"), "datasets");
        assert_eq!(
            if datasets == &Value::Null {
                at(input, "datasets")
            } else {
                datasets
            },
            at(want, "datasets_after"),
            "{name} dataset changed"
        );
    }
}

#[test]
// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn run_check_golden() {
    if std::env::var("ECI_PANIC_CASE").as_deref() == Ok("stdin") {
        child_run();
        return;
    }
    let cases = corpus();
    assert_eq!(cases.len(), 283);
    let indexes: Vec<_> = (0..cases.len()).map(num).collect();
    let receipts = oracle(
        &format!(
            r#"{OBSERVER}
cases = json.loads(g.CORPUS.read_text(encoding="utf-8"))["cases"]
assert len(cases) == 283
def check(i):
    return replay(cases[i])
"#
        ),
        &indexes,
    );
    let dir = Temporary::new();
    let mut names = std::collections::BTreeSet::new();
    let mut count = 0;
    for (i, (case, receipt)) in cases.iter().zip(receipts).enumerate() {
        assert!(names.insert(text(at(case, "name"))));
        compare_run(case, &receipt, &dir.0.join(i.to_string()));
        count += array(&receipt).len();
    }
    assert_eq!((names.len(), count), (283, 289));
}

#[path = "gates.rs"]
mod gates;

#[test]
// test_eci_fast_check_run_check_gates_golden.py: def capture_case(case, module=adapter, directory=None)
fn run_check_gates_golden() {
    let indexes: Vec<_> = (0..341).map(num).collect();
    let receipts = oracle(
        &format!("{OBSERVER}\n{}", include_str!("gates_oracle.pyfragment")),
        &indexes,
    );
    let dir = Temporary::new();
    let mut names = std::collections::BTreeSet::new();
    for (i, receipt) in receipts.iter().enumerate() {
        assert!(names.insert(text(at(receipt, "name"))));
        gates::compare_gate(receipt, &dir.0.join(i.to_string()));
    }
    assert_eq!(names.len(), 341);
}

#[test]
// eci_fast_check.py: def checkpoint_open(path, binding, plan)
fn checkpoint_open_failure() {
    let dir = Temporary::new();
    let input = at(&corpus()[0], "input");
    let path = dir.0.join("missing/checkpoint.jsonl");
    let callbacks = RunCallbacks {
        answer: Adapter {
            signature: AdapterSignature::Legacy,
            callback: &mut |_, _| panic!("answer before checkpoint"),
        },
        score: None,
        clock: None,
        checkpoint: Some(&path),
    };
    let error = run_check(at(input, "plan"), at(input, "datasets"), input, callbacks).unwrap_err();
    assert_eq!(error.code(), "FILENOTFOUNDERROR");
}

#[test]
#[should_panic(expected = "TypeError")]
// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn missing_pre_check_argument() {
    let mut case = corpus()[0].clone();
    let mut input = at(&case, "input").clone();
    let mut pre = at(&input, "pre").clone();
    pre.set("inputs", without(at(&pre, "inputs"), "file_size_bytes"));
    input.set("pre", pre);
    case.set("input", input);
    let expected = oracle(
        r#"
import test_eci_fast_check_run_check_golden as g
def check(case):
    error = g.replay_case(case)[0]["exception"]
    assert error["type"] == "TypeError"
    return error["message"]
"#,
        std::slice::from_ref(&case),
    );
    assert_eq!(
        expected[0],
        s("pre_check() missing 1 required positional argument: 'file_size_bytes'")
    );
    let dir = Temporary::new();
    let _ = capture_run(
        at(&case, "input"),
        &array(at(&case, "runs"))[0],
        &[],
        &Trace::new(&dir.0.join("unused")),
        |_| {},
    );
}

#[test]
#[should_panic(expected = "AttributeError")]
// eci_fast_check.py: def demonstrations_for(benchmark, source)
fn demonstrations_non_object_source() {
    let args = [s("gsm8k"), Value::Null];
    let expected = oracle(
        r#"
def check(args):
    try:
        e.demonstrations_for(*args)
    except AttributeError as error:
        return str(error)
"#,
        &[Value::Array(args.to_vec())],
    );
    assert_eq!(expected[0], s("'NoneType' object has no attribute 'get'"));
    let _ = demonstrations_for(&args[0], &args[1]);
}

#[test]
// eci_fast_check.py: def run_check(plan, datasets, answer, *, model, hardware, runtime_settings, pre, ...)
fn run_check_fuzz() {
    let mut rng = XorShift64Star::new(0xb4cd5c72);
    let cases: Vec<_> = (0..512)
        .map(|i| {
            let mut input = at(&corpus()[0], "input").clone();
            let evidence = at(
                at(&array(at(&corpus()[0], "runs"))[0], "default_answer"),
                "return",
            );
            input.set("journal", s(format!("trial {i} {}", soup(&mut rng, 4))));
            let mut answers = Vec::new();
            for _ in 0..4 {
                let mut value = evidence.clone();
                value.set("seconds", Value::Float(rng.below(30) as f64 / 17.0));
                value.set("attempts", num(1 + rng.below(10)));
                value.set("completion_tokens", num(rng.below(65536)));
                match rng.below(12) {
                    0 => value.set("outcome", s("wrong")),
                    1 => value.set("answer_value", s(soup(&mut rng, 8))),
                    2 => value.set("finish_reason", s(rng.choice(TOKEN_LIMIT_REASONS))),
                    3 => value.set("parsed", Value::Bool(false)),
                    4 => value.set("cut_off", Value::Bool(true)),
                    5 => {
                        let kind = s(rng.choice(&["TimeoutError", "RuntimeError", "OSError"]));
                        let error = Value::object(vec![("type", kind)]);
                        answers.push(Value::object(vec![("raise", error)]));
                        continue;
                    }
                    7 => {
                        let error = Value::object(vec![
                            ("type", s("ValidationError")),
                            ("message", s(format!("trial {i} {}", soup(&mut rng, 7)))),
                        ]);
                        answers.push(Value::object(vec![("raise", error)]));
                        continue;
                    }
                    6 => {
                        value.set("parsed", Value::Bool(false));
                        value.set("answer_value", Value::Null);
                        value.set("cut_off", Value::Bool(true));
                    }
                    _ => {}
                }
                answers.push(Value::object(vec![("return", value)]));
            }
            let step = rng.below(16);
            let ticks = Value::Array(
                (0..18)
                    .map(|n| Value::Float((n * step) as f64 / 100.0))
                    .collect(),
            );
            let config = Value::object(vec![("clock", ticks), ("answers", Value::Array(answers))]);
            Value::object(vec![
                ("name", s(format!("fuzz {i}"))),
                ("input", input),
                ("runs", Value::Array(vec![config])),
            ])
        })
        .collect();
    let expected = oracle(&format!("{OBSERVER}\ncheck = replay"), &cases);
    let dir = Temporary::new();
    for (i, (case, want)) in cases.iter().zip(expected).enumerate() {
        compare_run(case, &want, &dir.0.join(i.to_string()));
    }
}

#[test]
// eci_fast_check.py: def adapter_call(callback, args, spec)
fn adapter_call_fuzz() {
    let mut rng = XorShift64Star::new(0x7ed44297);
    let signatures = [
        AdapterSignature::Legacy,
        AdapterSignature::Benchmark,
        AdapterSignature::Spec,
        AdapterSignature::Context,
        AdapterSignature::Uninspectable,
    ];
    let inputs: Vec<_> = (0..256)
        .map(|_| {
            let args = Value::Array(
                (0..1 + rng.below(2))
                    .map(|_| s(soup(&mut rng, 5)))
                    .collect(),
            );
            let spec = Value::object(vec![
                ("benchmark", s(soup(&mut rng, 4))),
                ("seed", num(rng.below(1000))),
            ]);
            Value::Array(vec![num(rng.below(signatures.len())), args, spec])
        })
        .collect();
    parity_with(
        r#"
def invoke(mode, args, spec):
    def legacy(*args): return [args, {}]
    def benchmark(*args, benchmark): return [args, {"benchmark": benchmark}]
    def contextual(*args, spec): return [args, {"spec": spec}]
    def keywords(*args, **kwargs): return [args, kwargs]
    return e.adapter_call([legacy, benchmark, contextual, keywords, None][mode], args, spec)
"#,
        &inputs,
        |args| {
            let mut callback = |args: &mut [Value], context: Value| {
                Ok(Value::Array(vec![Value::Array(args.to_vec()), context]))
            };
            let mut adapter = Adapter {
                signature: signatures[count(&args[0])],
                callback: &mut callback,
            };
            adapter_call(&mut adapter, &mut array(&args[1]).to_vec(), &args[2]).map_err(|error| {
                match error {
                    AdapterError::Validation(error) => error,
                    AdapterError::Exception { .. } => panic!("unexpected callback exception"),
                }
            })
        },
    );
}

#[test]
// eci_fast_check.py: def checkpoint_append(stream, binding, benchmark, observation)
fn checkpoint_append_and_open_fuzz() {
    let mut rng = XorShift64Star::new(0x4f2807ac);
    let input = at(&corpus()[0], "input");
    let plan = at(input, "plan");
    let inputs: Vec<_> = (0..64)
        .map(|i| {
            let mut binding = subset(input, "model hardware runtime_settings");
            binding.set("plan_id", at(plan, "plan_id").clone());
            binding.set("provenance", s(soup(&mut rng, 10)));
            let mut observation = at(
                at(&array(at(&corpus()[0], "runs"))[0], "default_answer"),
                "return",
            )
            .clone();
            observation = without(&observation, "prediction");
            observation.set("item_id", s("3"));
            observation.set("correct", Value::Bool(true));
            observation.set("seconds", Value::Float(rng.below(10000) as f64 / 87.0));
            if i % 3 == 0 {
                observation.set("outcome", s("error"));
                observation.set("error", s("TimeoutError"));
                observation.set("correct", Value::Bool(false));
            }
            Value::Array(vec![binding, plan.clone(), observation, num(i % 8)])
        })
        .collect();
    let expected = oracle(
        r#"
import tempfile
from pathlib import Path
def check(inputs):
    binding, plan, observation, mode = inputs
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "checkpoint.jsonl"
        stream, _ = e.checkpoint_open(path, binding, plan)
        with stream:
            try:
                second, _ = e.checkpoint_open(path, binding, plan)
            except e.ValidationError as exc:
                locked = str(exc)
            else:
                second.close()
                raise AssertionError("second writer")
            e.checkpoint_append(stream, binding, "arc", observation)
        line = path.read_text()
        entry = json.loads(line)
        if mode == 1: entry["previous_sha256"] = "-"
        if mode == 2: entry["binding"] = {}
        if mode == 3: entry["observation"]["item_id"] = "0"
        if mode == 4: entry["supersedes_sha256"] = "missing"
        if mode == 5: entry["observation"]["correct"] = None
        if mode in (3, 4, 5):
            del entry["entry_sha256"]
            entry["entry_sha256"] = e.digest(entry)
        data = e.canonical(entry) + "\n"
        if mode == 6: data = '{"a":1,"a":2}\n'
        path.write_text(data)
        try:
            stream, prior = e.checkpoint_open(path, binding, plan)
            stream.close()
            return line, data, prior, locked
        except e.ValidationError as error:
            return line, data, str(error), locked
"#,
        &inputs,
    );
    let dir = Temporary::new();
    for (i, (given, want)) in inputs.iter().zip(expected).enumerate() {
        let path = dir.0.join(i.to_string());
        let args = array(given);
        let want = array(&want);
        let (mut stream, prior) = checkpoint_open(&path, &args[0], &args[1]).unwrap();
        assert!(prior.is_empty());
        let locked = checkpoint_open(&path, &args[0], &args[1])
            .err()
            .expect("second writer");
        assert_eq!(locked.0, text(&want[3]));
        checkpoint_append(&mut stream, &args[0], &s("arc"), &args[2]).unwrap();
        drop(stream);
        assert_eq!(fs::read_to_string(&path).unwrap(), text(&want[0]));
        fs::write(&path, text(&want[1])).unwrap();
        let actual = match checkpoint_open(&path, &args[0], &args[1]) {
            Ok((_, entries)) => Value::Array(entries),
            Err(error) => Value::string(error.0),
        };
        assert_eq!(canonical(&actual), canonical(&want[2]), "case {i}");
    }
}

#[test]
// eci_fast_check.py: def run_check(plan, datasets, answer, **kwargs)
fn surrogate_budget_clock() {
    let case = at(&corpus()[0], "input");
    let lone = json::loads_with_message(r#""\ud800""#).unwrap();
    let low = json::loads_with_message(r#""1.2\udcff""#).unwrap();
    let cases = [[lone, num(0), num(0)], [num(0), num(0), low]]
        .map(|ticks| Value::Array(vec![case.clone(), Value::Array(ticks.into())]));
    let expected = oracle(include_str!("../eci_surrogate_clock.pyfragment"), &cases);
    for (args, want) in cases.iter().zip(expected) {
        let mut ticks = array(&array(args)[1]).iter();
        let callbacks = RunCallbacks {
            answer: Adapter {
                signature: AdapterSignature::Legacy,
                callback: &mut |_, _| panic!("unexpected answer"),
            },
            score: None,
            clock: Some(&mut || ticks.next().unwrap().clone()),
            checkpoint: None,
        };
        let err = run_check(at(case, "plan"), at(case, "datasets"), case, callbacks).unwrap_err();
        assert_eq!(Value::Array(vec![s(err.code()), s(err.0)]), want);
    }
}

#[test]
// eci_fast_check.py: def checkpoint_open(path, binding, plan)
fn surrogate_input_and_checkpoint_paths() {
    let dir = Temporary::new();
    let blocked = dir.0.join("blocked");
    fs::write(&blocked, b"").unwrap();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5a11ce, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(32, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    for i in 0..count + 2 {
        let mut path = fsdecode(blocked.as_os_str()) + "//./input-";
        path.push_codepoint(match i {
            0 => 0xdc80,
            1 => 0xdcff,
            _ => 0xdc80 + rng.below(128) as u32,
        });
        for op in ["load", "checkpoint_open"] {
            cases.push(Value::Array(vec![s(op), s(&path)]));
        }
    }
    let expected = oracle(include_str!("../eci_surrogate_files.pyfragment"), &cases);
    for (case, want) in cases.iter().zip(expected) {
        let args = array(case);
        let path = PathBuf::from(fsencode(pytext(&args[1])).unwrap());
        let error = if args[0] == s("load") {
            load(&path).unwrap_err()
        } else {
            checkpoint_open(&path, &Value::Null, &Value::Null)
                .err()
                .expect("file blocks parent")
        };
        assert_eq!(Value::Array(vec![s(error.code()), s(error.0)]), want);
    }
}
