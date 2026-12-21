use super::*;
use agiw_orchestrator_mcp::{json, process};
use std::io::Write;
use std::time::Duration;

const ENGINE: &str = include_str!("engine.pyfragment");
const FAILURES: [&str; 4] = [
    "KeyboardInterrupt",
    "SystemExit",
    "GeneratorExit",
    "RuntimeError",
];

// eci_jobs.py: def _view(job, progress=None)
pub(super) fn compare_views(cases: &[Value]) {
    let inputs: Vec<_> = cases
        .iter()
        .map(|c| case("progress_wire", c.clone()))
        .collect();
    let script = format!("{SCRIPT}\n{ENGINE}");
    for (input, expected) in cases.iter().zip(oracle(&script, &inputs)) {
        let args = array(&array(input)[1]);
        let actual = view(&args[0], Some(&args[1])).unwrap();
        let wire = json::dumps(&actual, json::DUMPS_COMPACT);
        let [decoded, encoded] = array(&expected) else {
            unreachable!()
        };
        assert_eq!(wire, text(encoded), "{input:?}");
        let mut decoded = decoded.clone();
        if let Array(items) = at(&decoded, "progress") {
            let entries = items
                .iter()
                .map(|item| {
                    let [key, value] = array(item) else {
                        unreachable!()
                    };
                    (key.as_pystr().unwrap().clone(), value.clone())
                })
                .collect();
            decoded.set("progress", Value::Object(entries));
        }
        assert_eq!(actual, decoded, "{input:?}");
    }
}

#[test]
// eci_jobs.py: def _view(job, progress=None)
fn distinct_progress_keys_in_insertion_order() {
    let (mut rng, n) = corpus();
    let mut cases = vec![];
    let mut add = |keys: Vec<Value>| {
        let progress = keys
            .into_iter()
            .enumerate()
            .map(|(i, k)| Array(vec![k, num(i)]))
            .collect();
        cases.push(view_case("running", Array(progress)));
    };
    let keys = [
        num(1),
        Bool(true),
        Null,
        Bool(false),
        Value::Float(-0.0),
        Value::Float(1.5),
    ];
    for key in &keys {
        let name = s(json::dumps(key, json::DUMPS_COMPACT));
        add(vec![name.clone(), key.clone(), name.clone()]);
        add(vec![key.clone(), name, key.clone()]);
    }
    add(vec![
        s("true"),
        Bool(true),
        num(1),
        s("1"),
        Value::Float(1.0),
    ]);
    for _ in 0..n {
        let key = rng.choice(&keys).clone();
        let mut input = vec![key.clone(), s(json::dumps(&key, json::DUMPS_COMPACT))];
        for _ in 0..rng.below(12) {
            let key = rng.choice(&keys);
            input.push(if rng.below(2) == 0 {
                key.clone()
            } else {
                s(json::dumps(key, json::DUMPS_COMPACT))
            });
        }
        add(input);
    }
    compare_views(&cases);
}

// eci_jobs.py: def run_next(self)
fn invoke(root: &Path, args: &[Value]) -> Value {
    let [operation, site, failure, message, record] = args else {
        unreachable!()
    };
    let failure = FAILURES
        .into_iter()
        .chain(["close", "refuse"])
        .find(|&name| name == text(failure))
        .unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let engine = Arc::new_cyclic(|weak: &Weak<Engine>| {
        let hook = |name: &'static str| {
            let armed = armed.clone();
            let weak = weak.clone();
            let selected = name == text(site);
            let message = text(message).to_owned();
            let events = root.join("events");
            move || {
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&events)
                    .unwrap();
                writeln!(file, "{name}").unwrap();
                if selected && armed.load(Ordering::SeqCst) {
                    if matches!(failure, "close" | "refuse") {
                        weak.upgrade().unwrap().close();
                        return Ok(failure == "close");
                    }
                    return Err(JobError::new(failure, &message));
                }
                Ok(true)
            }
        };
        let targets = hook("targets");
        let plan = hook("plan");
        let runner = hook("runner");
        let sink = hook("sink");
        let stamp = hook("now");
        let clock = hook("clock");
        let record = record.clone();
        let options = EngineOptions {
            policy: Policy {
                gate: Arc::new(hook("gate")),
                ..policy()
            },
            targets: Some(Arc::new(move || targets().map(|_| Array(vec![lane()])))),
            sample_sets: Value::object(vec![(
                "screening",
                Array(vec![s(root.join("sample.json").to_str().unwrap())]),
            )]),
            plan_size: Arc::new(move |_, n| plan().map(|_| n.clone())),
            runner: Some(Arc::new(move |_, _, _| runner().map(|_| record.clone()))),
            sink: Some(Arc::new(move |_| sink().map(drop).map_err(drop))),
            now: Arc::new(move || {
                stamp().unwrap();
                from_unix_seconds(0)
            }),
            clock: Arc::new(move || {
                clock().unwrap();
                0.0
            }),
        };
        Engine::new(root, options).unwrap()
    });
    let req = request();
    let normalized = normalize_request(&req, &policy()).unwrap();
    let id = job_id_for(&normalized);
    let review = |attempt| {
        Value::object(vec![
            ("reviewed", Bool(true)),
            ("review_sha256", s(review_digest(&id, attempt, &normalized))),
        ])
    };
    let op = text(operation);
    if matches!(op, "run_next" | "resume") {
        engine.submit(&req, &review(1)).unwrap();
    }
    if op == "resume" {
        engine.cancel(&id).unwrap();
    }
    armed.store(true, Ordering::SeqCst);
    match op {
        "preview" => engine.preview(&req),
        "submit" => engine.submit(&req, &review(1)),
        "resume" => engine.resume(&id, &review(2)),
        "run_next" => engine.run_next(),
        _ => unreachable!(),
    }
    .unwrap_or_else(refused)
}

// eci_jobs.py: def run_next(self)
fn callback_result(args: &Value) -> Value {
    let dir = Temp::new();
    let root = dir.0.to_str().unwrap();
    fs::write(
        dir.0.join("case.json"),
        json::dumps(args, json::DUMPS_COMPACT),
    )
    .unwrap();
    let _child = CHILD_PROCESSES.read().unwrap();
    let process::Outcome::Exited {
        code,
        stdout,
        stderr,
    } = process::run(
        &[
            std::env::current_exe().unwrap().to_str().unwrap().into(),
            "--exact".into(),
            "engine::callback_order_and_exceptions".into(),
            "--nocapture".into(),
        ],
        Some(&dir.0),
        &[
            ("HOME".into(), root.into()),
            ("TMPDIR".into(), root.into()),
            ("AGIW_ECI_CALLBACK_CASE".into(), "1".into()),
            ("RUST_BACKTRACE".into(), "0".into()),
        ],
        Duration::from_secs(10),
    )
    else {
        panic!("callback case did not complete")
    };
    let prefix = "\nrunning 1 test\ntest engine::callback_order_and_exceptions ... ";
    let stdout = stdout
        .strip_prefix(prefix)
        .expect("unexpected callback stdout");
    let result = if code == Some(101) {
        assert!(
            stdout.starts_with("FAILED\n\nfailures:")
                && stdout.contains("test result: FAILED. 0 passed; 1 failed;"),
            "{stdout}"
        );
        let (header, message) = stderr.trim_start().split_once('\n').unwrap();
        assert!(header.contains("panicked at"), "{stderr}");
        let note =
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n";
        s(message
            .strip_suffix(note)
            .unwrap_or(message)
            .strip_suffix('\n')
            .unwrap())
    } else {
        assert_eq!(code, Some(0), "{stderr}");
        assert_eq!(stderr, "");
        assert!(
            stdout.starts_with("ok\n\ntest result: ok. 1 passed;"),
            "{stdout}"
        );
        fast::load(&dir.0.join("result.json")).unwrap()
    };
    let events = fs::read_to_string(dir.0.join("events")).unwrap();
    let id = job_id_for(&normalize_request(&request(), &policy()).unwrap());
    Array(vec![
        result,
        Array(events.lines().map(s).collect()),
        Value::string(fs::read_to_string(dir.0.join("jobs.jsonl")).unwrap()),
        Bool(dir.0.join("runs").join(id).is_dir()),
    ])
}

#[test]
// eci_jobs.py: def run_next(self)
fn callback_order_and_exceptions() {
    if std::env::var_os("AGIW_ECI_CALLBACK_CASE").is_some() {
        let root = std::env::temp_dir();
        assert!(root
            .file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b"eci-jobs-"));
        let args = fast::load(&root.join("case.json")).unwrap();
        let result = invoke(&root, array(&args));
        fs::write(
            root.join("result.json"),
            json::dumps(&result, json::DUMPS_COMPACT),
        )
        .unwrap();
        return;
    }
    let (mut rng, n) = corpus();
    let record = oracle(SCRIPT, &[case("record", Value::Object(vec![]))])
        .pop()
        .unwrap();
    let mut cases = vec![];
    for (op, site, failure) in [
        ("submit", "gate", "close"),
        ("resume", "gate", "close"),
        ("run_next", "gate", "close"),
        ("run_next", "gate", "refuse"),
        ("run_next", "runner", "close"),
        ("run_next", "sink", "close"),
    ] {
        cases.push(case(
            "callback",
            Array(vec![s(op), s(site), s(failure), s(""), record.clone()]),
        ));
    }
    let sites = ["gate", "targets", "plan"];
    for i in 0..sites.len() * FAILURES.len() + n {
        let site = sites[i % sites.len()];
        let failure = FAILURES[i / sites.len() % FAILURES.len()];
        let message = if i < sites.len() {
            String::new()
        } else {
            format!("fixture {}\nΔ", rng.next_u64())
        };
        cases.push(case(
            "callback",
            Array(vec![s("preview"), s(site), s(failure), s(&message), Null]),
        ));
    }
    let script = format!("{SCRIPT}\n{ENGINE}");
    for (input, expected) in cases.iter().zip(oracle(&script, &cases)) {
        let args = &array(input)[1];
        assert_eq!(callback_result(args), expected, "{:?}", &array(args)[..4]);
    }
}

#[test]
// eci_jobs.py: def run_next(self)
fn surrogate_state_and_sample_names() {
    use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
    let script = format!("{SCRIPT}\n{}", include_str!("surrogates.pyfragment"));
    let inputs = [
        s("state"),
        json::loads_with_message(r#""state\udcfe""#).unwrap(),
    ]
    .map(|path| case("path_run", path));
    for (input, expected) in inputs.iter().zip(oracle(&script, &inputs)) {
        let home = Temp::new();
        let root = home.0.clone();
        let state = root.join(fsencode(pytext(&array(input)[1])).unwrap());
        let mut sample = fsdecode(root.as_os_str()) + "/samples";
        sample.push_codepoint(0xdcff);
        sample.push_str(".json");
        let observed = Arc::new(Mutex::new(vec![]));
        let events = observed.clone();
        let options = EngineOptions {
            policy: policy(),
            targets: Some(Arc::new(|| Ok(Array(vec![lane()])))),
            sample_sets: Value::object(vec![("screening", Array(vec![s(sample)]))]),
            now: now(),
            clock: Arc::new(|| 0.0),
            plan_size: Arc::new(|_, n| Ok(n.clone())),
            runner: Some(Arc::new(move |spec, _, _| {
                let relative = |path: &Value| {
                    let path = PathBuf::from(fsencode(pytext(path)).unwrap());
                    s(fsdecode(path.strip_prefix(&root).unwrap().as_os_str()))
                };
                events.lock().unwrap().push(Array(vec![
                    relative(at(spec, "output_dir")),
                    Array(
                        array(at(spec, "sample_files"))
                            .iter()
                            .map(relative)
                            .collect(),
                    ),
                ]));
                Err(JobError::new("Stopped", ""))
            })),
            sink: Some(Arc::new(|_| unreachable!())),
        };
        let engine = Engine::new(&state, options).unwrap();
        let req = request();
        let preview = engine.preview(&req).unwrap();
        let submission = engine
            .submit(&req, &reviewed(&preview))
            .unwrap_or_else(refused);
        let result = engine.run_next().unwrap_or_else(refused);
        engine.close();
        let actual = Array(vec![
            preview,
            submission,
            result,
            Array(observed.lock().unwrap().clone()),
        ]);
        assert_eq!(fast::canonical(&actual), fast::canonical(&expected));
    }
}

#[test]
// eci_jobs.py: def _apply(jobs, entry)
fn surrogate_previous_state_is_corruption() {
    let script = format!("{SCRIPT}\n{}", include_str!("surrogates.pyfragment"));
    let first = queued();
    let mut job = apply(None, &first).unwrap();
    job.set(
        "state",
        json::loads_with_message(r#""queued\ud800""#).unwrap(),
    );
    let mut next = first.clone();
    next.set("state", s("running"));
    next.set(
        "detail",
        Value::object(vec![("cancel_requested", Bool(false))]),
    );
    let cases = [first, next].map(|entry| case("apply_state", Array(vec![job.clone(), entry])));
    for (input, expected) in cases.iter().zip(oracle(&script, &cases)) {
        let [before, entry] = array(&array(input)[1]) else {
            unreachable!()
        };
        let actual = apply(Some(before), entry)
            .map_or_else(|| Array(vec![s("_CORRUPT"), s(""), Null]), |_| Null);
        assert_eq!(actual, expected);
    }
}
