mod eci_job_support;
#[path = "eci_jobs/engine.rs"]
mod engine;
mod fuzz_support;

use agiw_orchestrator_mcp::civil_time::from_unix_seconds;
use agiw_orchestrator_mcp::eci_fast_check::{self as fast, values::*};
use agiw_orchestrator_mcp::eci_jobs::*;
use agiw_orchestrator_mcp::json::{
    self, Value,
    Value::{Array, Bool, Null},
};
use eci_job_support::Temp;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

const SCRIPT: &str = include_str!("eci_jobs.pyfragment");
const LANE: &str = "registry:bench:lane-a";
static CHILD_PROCESSES: RwLock<()> = RwLock::new(());

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn oracle(script: &str, inputs: &[Value]) -> Vec<Value> {
    let _child = CHILD_PROCESSES.read().unwrap();
    eci_job_support::oracle(script, inputs)
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |v| v.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128, |v| v.parse().unwrap());
    (XorShift64Star::new(seed), count)
}

// test_eci_jobs.py: def request(**changes)
fn request() -> Value {
    Value::object(vec![
        ("submission_id", s("submission-0001")),
        ("target", s(LANE)),
        ("model_id", s("synthetic/candidate")),
        ("sample_set", s("screening")),
        ("count", num(4)),
    ])
}

// test_eci_jobs.py: def setUp(self)
fn policy() -> Policy {
    Policy {
        gate: Arc::new(|| Ok(true)),
        ..Policy::new(&Array(vec![s(LANE)]), &s("600"), &s("60")).unwrap()
    }
}

// eci_jobs.py: def _stamp(now)
fn now() -> Now {
    Arc::new(|| from_unix_seconds(0))
}

// test_eci_jobs.py: def refused(self, code, call, *args, **kwargs)
fn refused(err: Refused) -> Value {
    Array(vec![
        s(err.wire_code()),
        s(err.message),
        if err.wire_code() == "REFUSED" {
            s(err.code)
        } else {
            Null
        },
    ])
}

// test_eci_jobs.py: def refused(self, code, call, *args, **kwargs)
fn failed(err: JobError) -> Value {
    Array(vec![s(err.code()), s(&err.message), Null])
}

// test_eci_jobs.py: def request(**changes)
fn case(name: &str, args: Value) -> Value {
    Array(vec![s(name), args])
}

// test_eci_jobs.py: def refused(self, code, call, *args, **kwargs)
fn compare(cases: &[Value], run: impl Fn(&str, &Value) -> Value) {
    for (i, (input, expected)) in cases.iter().zip(oracle(SCRIPT, cases)).enumerate() {
        let args = array(input);
        let actual = run(text(&args[0]), &args[1]);
        assert_eq!(
            fast::canonical(&actual),
            fast::canonical(&expected),
            "case {i} {}",
            text(&args[0])
        );
    }
}

// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn values(args: &[Value]) -> Value {
    let [raw, item, limits, attempt] = args else {
        unreachable!()
    };
    let limits = array(limits);
    let settings = Policy::new(&limits[0], &limits[1], &limits[2])
        .map(|p| {
            Array(vec![
                Array(p.allowed_targets.iter().map(s).collect()),
                Bool(p.gate_open()),
            ])
        })
        .unwrap_or_else(failed);
    let amount = budget(item).map_or(Null, |v| {
        Array(vec![
            Value::Integer(v.numerator().lexeme()),
            Value::Integer(v.denominator().lexeme()),
        ])
    });
    let id = job_id_for(raw);
    Array(vec![
        Bool(closed()),
        amount,
        s(reason(item)),
        Bool(result_ok(item, false)),
        Bool(result_ok(item, true)),
        settings,
        normalize_request(raw, &policy()).unwrap_or_else(refused),
        s(&id),
        s(review_digest(&id, count(attempt), raw)),
        stamp(&|| from_unix_seconds(count(attempt) as i64)),
    ])
}

#[test]
// eci_jobs.py: def normalize_request(request, policy=CLOSED)
fn requests_policies_and_review_identity() {
    let (mut rng, n) = corpus();
    let odd = [
        Null,
        Bool(true),
        num(0),
        num(1),
        Value::Float(2.0),
        s(""),
        s("0.0001"),
        s("01"),
        s("600.00"),
        s("600.01"),
        s("1e6"),
        s("-1"),
        s("1".repeat(32)),
        s("1".repeat(33)),
        s("A bad\nreason"),
        s("x".repeat(200)),
        Array(vec![]),
        Value::object(vec![
            ("record_id", Null),
            ("post_decision", Null),
            ("benchmarks", Array(vec![])),
        ]),
    ];
    let mut cases = vec![];
    for i in 0..64 + n {
        let mut raw = request();
        let item = if i < 64 || i % 2 == 0 {
            odd[i % odd.len()].clone()
        } else {
            s(soup(&mut rng, 10))
        };
        let k = *rng.choice(REQUEST_FIELDS);
        let mut facts = Value::Object(vec![]);
        match i % 16 {
            0 => {}
            1 => raw = item.clone(),
            2 => raw.set("extra", Null),
            3 => raw.set("wall_budget_s", item.clone()),
            4 => raw.set("count", num(rng.below(1050))),
            5 => raw.set("disable_thinking", item.clone()),
            6 => raw.set("target", s("registry:bad:x!")),
            7 => raw.set("model_id", s("bad/../model")),
            8 => raw.set("max_tokens", num(rng.below(70000))),
            9 => raw.set("request_timeout_s", num(rng.below(605))),
            10 => raw.set("sample_set", item.clone()),
            11 => raw.set("submission_id", s("a".repeat(rng.below(70)))),
            12 => raw.set(k, item.clone()),
            13 => raw.set(
                "facts",
                Value::object(vec![
                    ("model_sha256", s("a".repeat(64))),
                    ("quantization", s("Q4_K_M")),
                    ("gpu", s("sample gpu")),
                    ("memory_bytes", num(64)),
                ]),
            ),
            _ => {
                facts.set(rng.choice(FACT_FIELDS), item.clone());
                raw.set("facts", facts);
            }
        }
        let lanes = Array(vec![s(LANE)]);
        let limits = match i % 5 {
            0 => vec![lanes, s("600"), s("60")],
            1 => vec![lanes, item.clone(), Null],
            2 => vec![lanes, s("60"), item.clone()],
            3 => vec![Array(vec![item.clone()]), Null, Null],
            _ => vec![item.clone(), Null, Null],
        };
        cases.push(case(
            "values",
            Array(vec![raw, item, Array(limits), num(i + 1)]),
        ));
    }
    for key in ["submission_id", "target", "sample_set"] {
        let mut raw = request();
        let mut value = pytext(at(&raw, key)).clone();
        value.push_codepoint(0xd800);
        raw.set(key, s(value));
        let limits = Array(vec![Array(vec![s(LANE)]), s("600"), s("60")]);
        cases.push(case("values", Array(vec![raw, Null, limits, num(1)])));
    }
    compare(&cases, |_, arg| values(array(arg)));
}

// eci_jobs.py: def replay(raw)
fn bytes(raw: &[u8]) -> Value {
    Array(raw.iter().map(|&b| num(usize::from(b))).collect())
}

// eci_jobs.py: def replay(raw)
fn journal(raw: &[u8]) -> Value {
    let state = replay(raw);
    let first = raw.split(|b| *b == b'\n').next().unwrap();
    let parsed = parse_entry(first).unwrap_or_else(|| Array(vec![s("_CORRUPT"), s(""), Null]));
    Array(vec![
        Value::object(vec![
            ("jobs", state.jobs.clone()),
            ("seq", num(state.seq)),
            ("prev", state.prev.clone()),
            ("tail", bytes(&state.tail)),
            ("problem", state.problem.map_or(Null, s)),
        ]),
        parsed,
    ])
}

// eci_jobs.py: def _open(self)
fn restore(raw: &[u8]) -> Value {
    let dir = Temp::new();
    let path = dir.0.join("jobs.jsonl");
    fs::write(&path, raw).unwrap();
    let before = read_status(&dir.0).unwrap();
    let engine = Engine::new(
        &dir.0,
        EngineOptions {
            now: now(),
            ..EngineOptions::default()
        },
    )
    .unwrap();
    Array(vec![
        before,
        engine.status().unwrap(),
        read_status(&dir.0).unwrap(),
        bytes(&fs::read(&path).unwrap()),
    ])
}

// eci_jobs.py: def _entry_line(body)
fn queued() -> Value {
    let req = normalize_request(&request(), &policy()).unwrap();
    let id = job_id_for(&req);
    let review = review_digest(&id, 1, &req);
    Value::object(vec![
        ("v", num(1)),
        ("seq", num(1)),
        ("prev", Null),
        ("at", stamp(now().as_ref())),
        ("kind", s("job")),
        ("job_id", s(&id)),
        ("attempt", num(1)),
        ("state", s("queued")),
        (
            "detail",
            Value::object(vec![("request", req), ("review_sha256", s(&review))]),
        ),
    ])
}

#[test]
// eci_jobs.py: def replay(raw)
fn sequence_damage_and_crash_recovery() {
    let (mut rng, n) = corpus();
    let body = queued();
    let (line, entry) = entry_line(&body);
    let mut running = body.clone();
    running.set("seq", num(2));
    running.set("prev", at(&entry, "sha256").clone());
    running.set("state", s("running"));
    running.set(
        "detail",
        Value::object(vec![("cancel_requested", Bool(false))]),
    );
    let second = entry_line(&running).0;
    let mut cases = vec![];
    for i in 0..24 + n {
        let mut one = body.clone();
        let mut two = running.clone();
        let mut raw = line.clone();
        match i % 16 {
            0 => raw.clear(),
            1 => raw.extend_from_slice(&second),
            2 => raw.extend_from_slice(b"{cut"),
            3 => raw.extend_from_slice(&line),
            4 => {
                raw.pop();
            }
            5 => {
                raw.push(0xff);
                raw.push(b'\n');
                raw.extend_from_slice(&second);
            }
            6 => raw.truncate(rng.below(line.len())),
            7 => raw[rng.below(line.len())] ^= 1,
            8 => one.set("seq", Bool(true)),
            9 => one.set("kind", s("other")),
            10 => one.set("attempt", num(2)),
            11 => one.set("job_id", s("a".repeat(32))),
            12 => two.set("state", s("finished")),
            13 => two.set(
                "detail",
                Value::object(vec![("cancel_requested", Bool(true))]),
            ),
            14 => raw.extend_from_slice(soup(&mut rng, 8).as_bytes()),
            _ => raw = vec![b'{', b'}', b'\n', 0xff],
        }
        if one != body {
            raw = entry_line(&one).0;
        }
        if two != running {
            raw.extend(entry_line(&two).0);
        }
        cases.push(case("line", one));
        cases.push(case("journal", bytes(&raw)));
        if i < 24 {
            cases.push(case("restore", bytes(&raw)));
        }
    }
    compare(&cases, |kind, arg| {
        if kind == "line" {
            let (line, entry) = entry_line(arg);
            let matches = in_sequence(&entry, 1, &Null);
            return Array(vec![bytes(&line), entry, Bool(matches)]);
        }
        let raw: Vec<_> = array(arg).iter().map(|n| count(n) as u8).collect();
        if kind == "restore" {
            restore(&raw)
        } else {
            journal(&raw)
        }
    });
}

// eci_jobs.py: def replay(raw)
fn on_two_mib_stack(run: impl FnOnce() + Send) -> std::io::Result<()> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(scope, run)
            .map(|_| ())
    })
}

#[test]
// eci_jobs.py: def replay(raw)
fn deep_finished_journal_on_two_mib_stack() -> std::io::Result<()> {
    let cases = [
        ("array", 1504, "1", ""),
        ("array", 9998, "1", ""),
        ("array", 9999, "1", ""),
        ("object", 9996, "1", ""),
        ("object", 9997, "1", ""),
        ("object", 9996, "[[1]]", ""),
        ("array", 9995, "{}", ""),
        ("array", 9996, "{}", ""),
        ("array", 9998, "1e999", ""),
        ("object", 9996, "NaN", ""),
        ("array", 20000, "1", ""),
        ("array", 9999, "1", "repair"),
        ("object", 9997, "1", "job"),
    ];
    let inputs: Vec<_> = cases
        .iter()
        .map(|&(kind, depth, leaf, follow)| {
            case(
                "deep_journal",
                Array(vec![s(kind), num(depth), s(leaf), s(follow)]),
            )
        })
        .collect();
    let expected = oracle(SCRIPT, &inputs);
    on_two_mib_stack(|| {
        for (input, answer) in cases.iter().zip(&expected) {
            let [raw, state, seq, prev, tail, problem] = array(answer) else {
                unreachable!()
            };
            let raw = text(raw).as_bytes();
            let replayed = replay(raw);
            let null = Null;
            let job = pairs(&replayed.jobs).first().map_or(&null, |(_, job)| job);
            assert_eq!(get(job, "state"), state, "{input:?}");
            assert_eq!(replayed.seq, count(seq), "{input:?}");
            assert_eq!(&replayed.prev, prev, "{input:?}");
            assert_eq!(replayed.tail, text(tail).as_bytes(), "{input:?}");
            assert_eq!(replayed.problem, problem.as_str(), "{input:?}");
            let line = raw.split(|b| *b == b'\n').nth(2).unwrap();
            assert_eq!(
                parse_entry(line).is_some(),
                state == &s("finished"),
                "{input:?}"
            );
            if state == &s("finished") {
                let mut value = &array(at(at(job, "result"), "benchmarks"))[0];
                for _ in 4..input.1 {
                    value = match value {
                        Array(items) => &items[0],
                        _ => at(value, "x"),
                    };
                }
                assert_eq!(fast::canonical(value), input.2, "{input:?}");
            }
        }
    })
}

#[test]
// eci_jobs.py: def read_status(state_dir)
fn deep_finished_status_on_two_mib_stack() -> std::io::Result<()> {
    use agiw_orchestrator_mcp::eci_job_routes::{ReadOnlyRoutes, STATUS_PATH};
    let cases = [
        ("array", 497),
        ("array", 498),
        ("array", 499),
        ("object", 497),
        ("object", 498),
        ("object", 499),
        ("alternating", 497),
        ("alternating", 498),
        ("alternating", 499),
        ("object", 9996),
        ("array", 9998),
    ]
    .map(|(kind, depth)| Array(vec![s(kind), num(depth), s("1"), s("")]));
    let answers = oracle(&format!("{SCRIPT}\ncheck = deep_status"), &cases);
    on_two_mib_stack(|| {
        for answer in &answers {
            let [raw, id, expected] = array(answer) else {
                unreachable!()
            };
            let dir = Temp::new();
            let path = dir.0.join("jobs.jsonl");
            fs::write(&path, text(raw)).unwrap();
            let state = |status: Value| at(&array(at(&status, "jobs"))[0], "state").clone();
            assert_eq!(
                read_status(&dir.0).map(state).unwrap_or_else(refused),
                *expected
            );
            let gate = Arc::new(AtomicBool::new(false));
            let called = gate.clone();
            let mut options = EngineOptions::default();
            options.policy.gate = Arc::new(move || Ok(called.swap(true, Ordering::SeqCst)));
            let engine = Engine::new(&dir.0, options).unwrap();
            let job = engine.job(text(id)).map(|job| at(&job, "state").clone());
            assert_eq!(job.unwrap_or_else(refused), *expected);
            assert_eq!(
                engine.status().map(state).unwrap_or_else(refused),
                *expected
            );
            gate.store(false, Ordering::SeqCst);
            let routes = ReadOnlyRoutes::new(engine).unwrap();
            let endpoint = s(format!("{STATUS_PATH}/jobs/{}", text(id)));
            let job = routes
                .call(&endpoint, &s(""))
                .map(|(_, v)| at(&v, "state").clone());
            assert_eq!(job.unwrap_or_else(failed), *expected);
            let status = routes.call(&s(STATUS_PATH), &s("")).map(|(_, v)| state(v));
            assert_eq!(status.unwrap_or_else(failed), *expected);
            assert_eq!(gate.load(Ordering::SeqCst), expected == &s("finished"));
            assert_eq!(fs::read(&path).unwrap(), text(raw).as_bytes());
        }
    })
}

#[test]
// server.py: def check_jobs(self, path)
fn deep_finished_http_status_and_job() -> std::io::Result<()> {
    use agiw_orchestrator_mcp::agiw_monitor::live_services;
    use agiw_orchestrator_mcp::server::{
        handler::{Handler, Options},
        Services, SnapshotStore,
    };

    let cases: Vec<_> = ["array", "object", "alternating"]
        .into_iter()
        .flat_map(|kind| {
            [498, 495, 496, 497, 491, 492, 493]
                .map(|depth| Array(vec![s(kind), num(depth), s("1"), s("")]))
        })
        .collect();
    let script = format!("{SCRIPT}\n{}", include_str!("eci_jobs/depth.pyfragment"));
    let answers = oracle(&script, &cases);
    on_two_mib_stack(|| {
        for (case, answer) in cases.iter().zip(&answers) {
            let [raw, id, direct, threaded] = array(answer) else {
                unreachable!()
            };
            for (worker, expected) in [(false, direct), (true, threaded)] {
                // A child forked by another test can hold the previous host's engine.lock until exec.
                let dir = Temp::new();
                let live = live_services(&dir.0, &dir.0).unwrap();
                let config = dir.0.join("config.json");
                let path = dir.0.join("jobs.jsonl");
                let root = dir.0.display();
                fs::write(&config, format!(r#"{{"state_dir":"{root}","dataset_dir":"{root}/dataset","allowed_targets":[],"max_wall_budget_s":"120","default_wall_budget_s":"60","sample_sets":{{"screen":["{root}/sample"]}}}}"#)).unwrap();
                fs::write(&path, text(raw)).unwrap();
                let host = if worker {
                    live.open_monitor_host(&config)
                } else {
                    live.open_host(&config)
                };
                assert!(host.available);
                let mut options = Options::new(&dir.0);
                options.check_jobs = Some(host.routes);
                let handler = Handler::new(0, SnapshotStore::new().into(), options);
                let job = format!("/api/eci-jobs/jobs/{}", text(id));
                for (target, reply) in ["/api/eci-jobs", &job].into_iter().zip(array(expected)) {
                    let response = handler
                        .dispatch(
                            "GET",
                            target,
                            &[("Host".into(), "127.0.0.1:0".into())],
                            |_| None,
                        )
                        .unwrap();
                    assert_eq!(
                        num(response.status.into()),
                        array(reply)[0],
                        "{case:?} {target} worker={worker}"
                    );
                    assert_eq!(response.payload, text(&array(reply)[1]).as_bytes());
                }
                (host.close)();
                assert_eq!(fs::read(&path).unwrap(), text(raw).as_bytes());
            }
        }
    })
}

// eci_jobs.py: def _view(job, progress=None)
fn view_case(state: impl Into<json::PyStr>, progress: Value) -> Value {
    let mut job = apply(None, &queued()).unwrap();
    job.set("state", s(state));
    case("view", Array(vec![job, progress]))
}

#[test]
// eci_jobs.py: def _view(job, progress=None)
fn progress_mappings_and_pair_sequences() {
    let (mut rng, n) = corpus();
    let pair = |key, value| Array(vec![key, value]);
    let done = pair(s("done"), num(1));
    let mut cases = vec![
        view_case("running", Array(vec![done.clone()])),
        view_case(
            "running",
            json::loads_with_message(r#"["\ud800a","b\udfff"]"#).unwrap(),
        ),
        view_case("running", Array(vec![done, pair(s("done"), num(2))])),
        view_case("running", Value::object(vec![("done", num(1))])),
        view_case(
            "running",
            Array(vec![
                s("😀é"),
                Value::object(vec![("x", Null), ("y", Null)]),
            ]),
        ),
        view_case(
            "running",
            Array(vec![
                pair(Bool(true), num(0)),
                pair(num(1), num(1)),
                pair(Value::Float(1.0), num(2)),
            ]),
        ),
        view_case(
            "running",
            Array(vec![
                pair(Null, num(1)),
                pair(Value::Float(-0.0), num(2)),
                pair(Bool(false), num(3)),
            ]),
        ),
        view_case("running", Array(vec![])),
        view_case("running", Value::Object(vec![])),
        view_case("running", num(0)),
        view_case("queued", Array(vec![Null])),
        view_case(
            pytext(&json::loads_with_message(r#""running\ud800""#).unwrap()),
            Array(vec![Null]),
        ),
    ];
    for _ in 0..n {
        let name = s(soup(&mut rng, 5));
        let key = rng
            .choice(&[Bool(true), Null, num(1), Value::Float(0.5), name.clone()])
            .clone();
        let value = s(soup(&mut rng, 5));
        cases.push(view_case(
            "running",
            Array(vec![
                pair(name.clone(), Null),
                pair(key, value.clone()),
                pair(name, Array(vec![value])),
            ]),
        ));
    }
    engine::compare_views(&cases);
}

macro_rules! invalid_progress {
    ($name:ident, $progress:expr, $exception:literal) => {
        #[test]
        #[should_panic(expected = $exception)]
        // eci_jobs.py: def _view(job, progress=None)
        fn $name() {
            let input = view_case("running", $progress);
            let expected = oracle(SCRIPT, std::slice::from_ref(&input));
            assert!(expected == [s($exception)], "unexpected Python exception");
            let args = array(&array(&input)[1]);
            view(&args[0], Some(&args[1])).unwrap();
        }
    };
}

invalid_progress!(
    non_iterable_progress,
    num(1),
    "TypeError: 'int' object is not iterable"
);
invalid_progress!(
    invalid_progress_element,
    Array(vec![Null]),
    "TypeError: cannot convert dictionary update sequence element #0 to a sequence"
);
invalid_progress!(
    surrogate_progress_pair,
    json::loads_with_message(r#"["\ud800"]"#).unwrap(),
    "ValueError: dictionary update sequence element #0 has length 1; 2 is required"
);
invalid_progress!(
    short_progress_pair,
    Array(vec![s("ab"), Array(vec![s("done")])]),
    "ValueError: dictionary update sequence element #1 has length 1; 2 is required"
);
invalid_progress!(
    long_progress_pair,
    Array(vec![s("abc")]),
    "ValueError: dictionary update sequence element #0 has length 3; 2 is required"
);
invalid_progress!(
    string_progress,
    s("ab"),
    "ValueError: dictionary update sequence element #0 has length 1; 2 is required"
);
invalid_progress!(
    unhashable_progress_list,
    Array(vec![Array(vec![Array(vec![]), Null])]),
    "TypeError: unhashable type: 'list'"
);
invalid_progress!(
    unhashable_progress_dict,
    Array(vec![Array(vec![Value::Object(vec![]), Null])]),
    "TypeError: unhashable type: 'dict'"
);

// test_eci_jobs.py: def reviewed(self, value=None, engine=None)
fn reviewed(preview: &Value) -> Value {
    Value::object(vec![
        ("reviewed", Bool(true)),
        ("review_sha256", at(preview, "review_sha256").clone()),
    ])
}

// test_eci_jobs.py: def targets(port=18300)
fn lane() -> Value {
    Value::object(vec![("id", s(LANE)), ("base", s("http://127.0.0.1:18300"))])
}

#[test]
// eci_jobs.py: def _preview(self, job_id, attempt, request)
fn registry_and_admission() {
    let (mut rng, n) = corpus();
    let mut cases = vec![];
    let mut guarded = lane();
    let mut address = json::PyStr::from("http://127.0.0.1:8081/");
    address.push_codepoint(0xd800);
    guarded.set("base", s(address));
    for (lanes, gate) in [
        (Array(vec![guarded]), Bool(true)),
        (Array(vec![lane()]), Null),
        (Null, Bool(true)),
        (Null, Null),
    ] {
        cases.push(case(
            "admission",
            Array(vec![lanes, Array(vec![s(LANE)]), gate, Bool(true), num(4)]),
        ));
    }
    for i in 0..16 + n {
        let mut target = lane();
        let context = match i % 8 {
            0 => Null,
            1 => Bool(true),
            2 => Value::integer(-1),
            3 => num(16384),
            4 => num(16383),
            5 => s(soup(&mut rng, 6)),
            _ => num(rng.below(32000)),
        };
        if i % 3 != 0 {
            target.set("contextTokens", context);
        }
        match i % 12 {
            0 => target.set("base", Null),
            1 => target.set("base", s("http://127.0.0.1:18082")),
            2 => target.set("base", s("http://example.invalid:9988")),
            3 => target.set("base", s("http://127.0.0.1:invalid")),
            4 => target.set("base", s(soup(&mut rng, 4))),
            _ => {}
        }
        let lanes = match i % 13 {
            0 => vec![],
            1 => vec![target.clone(), target],
            _ => vec![target],
        };
        let allowed = if i % 6 == 0 { vec![] } else { vec![s(LANE)] };
        let planned = match i % 6 {
            0 => num(0),
            1 => Null,
            2 => Bool(true),
            _ => num(rng.below(999) + 1),
        };
        cases.push(case(
            "admission",
            Array(vec![
                Array(lanes),
                Array(allowed),
                Bool(i % 4 != 0),
                Bool(i % 5 != 0),
                planned,
            ]),
        ));
    }
    compare(&cases, |_, args| {
        let [lanes, allowed, opened, configured, planned] = array(args) else {
            unreachable!()
        };
        let dir = Temp::new();
        let unavailable = || JobError::new("RuntimeError", "fixture unavailable");
        let lanes = (lanes != &Null).then(|| lanes.clone());
        let planned = planned.clone();
        let opened = (opened != &Null).then(|| opened.truthy());
        let mut options = EngineOptions {
            policy: Policy {
                gate: Arc::new(move || opened.ok_or_else(unavailable)),
                ..Policy::new(allowed, &s("600"), &s("60")).unwrap()
            },
            targets: Some(Arc::new(move || lanes.clone().ok_or_else(unavailable))),
            sample_sets: Value::object(vec![(
                "screening",
                Array(vec![s(dir.0.join("a").to_str().unwrap())]),
            )]),
            now: now(),
            plan_size: Arc::new(move |_, _| Ok(planned.clone())),
            ..EngineOptions::default()
        };
        if configured.truthy() {
            options.runner = Some(Arc::new(|_, _, _| unreachable!()));
            options.sink = Some(Arc::new(|_| unreachable!()));
        }
        let engine = Engine::new(&dir.0, options).unwrap();
        let preview = engine.preview(&request()).unwrap();
        let result = engine
            .submit(&request(), &reviewed(&preview))
            .unwrap_or_else(refused);
        Array(vec![preview, result, engine.status().unwrap()])
    });
}

// test_eci_jobs.py: def open(self, state=None, **changes)
fn configured_options(root: &Path) -> EngineOptions {
    EngineOptions {
        policy: policy(),
        targets: Some(Arc::new(|| Ok(Array(vec![lane()])))),
        sample_sets: Value::object(vec![(
            "screening",
            Array(vec![s(root.join("a").to_str().unwrap())]),
        )]),
        runner: Some(Arc::new(|_, _, _| unreachable!())),
        sink: Some(Arc::new(|_| unreachable!())),
        now: now(),
        plan_size: Arc::new(|_, n| Ok(n.clone())),
        ..EngineOptions::default()
    }
}

fn configured_engine(root: &Path) -> Engine {
    Engine::new(root, configured_options(root)).unwrap()
}

#[test]
// eci_jobs.py: def status(self)
fn status_snapshots_jobs_before_reentrant_gate() {
    let cases = [
        case("reentrant", s("close")),
        case("reentrant", s("cancel")),
    ];
    compare(&cases, |_, action| {
        let dir = Temp::new();
        let mut engine = configured_engine(&dir.0);
        let preview = engine.preview(&request()).unwrap();
        engine.submit(&request(), &reviewed(&preview)).unwrap();
        let cancel = action == &s("cancel");
        let engine = Arc::new_cyclic(|weak: &Weak<Engine>| {
            let weak = weak.clone();
            engine.policy_mut().gate = Arc::new(move || {
                let engine = weak.upgrade().unwrap();
                if cancel {
                    engine.cancel(text(at(&preview, "job_id"))).unwrap();
                } else {
                    engine.close();
                }
                Ok(true)
            });
            engine
        });
        Array(vec![engine.status().unwrap(), engine.status().unwrap()])
    });
}

// test_eci_jobs.py: def record_for(spec, **changes)
fn records() -> Vec<Value> {
    let args = [
        Value::Object(vec![]),
        Value::object(vec![("step", num(61))]),
        Value::object(vec![("max_tokens", num(8192))]),
        Value::object(vec![("wall_budget_s", s("20"))]),
    ];
    oracle(
        SCRIPT,
        &args
            .into_iter()
            .map(|v| case("record", v))
            .collect::<Vec<_>>(),
    )
}

#[test]
// eci_jobs.py: def __call__(self, record)
fn dataset_replacement_and_review_binding() {
    let records = records();
    let normalized = normalize_request(&request(), &policy()).unwrap();
    let mut cases = vec![];
    for record in &records {
        for facts in [
            Value::Object(vec![]),
            Value::object(vec![("model_label", s("other"))]),
            Value::object(vec![("model_sha256", s("a".repeat(64)))]),
            Value::object(vec![("model_sha256", s("b".repeat(64)))]),
        ] {
            let mut req = normalized.clone();
            req.set("facts", facts);
            cases.push(case("bound", Array(vec![record.clone(), req])));
        }
    }
    let initial = Value::object(vec![
        ("schema_version", num(1)),
        ("runs", Array(vec![])),
        ("items", Array(vec![])),
    ]);
    let mut conflict = records[0].clone();
    conflict.set("kind", s("different"));
    let mut unchanged = initial.clone();
    unchanged.set("fast_checks", Array(vec![records[0].clone()]));
    let mut existing = initial.clone();
    existing.set("fast_checks", Array(vec![conflict]));
    let mut many = initial.clone();
    many.set("fast_checks", Array(vec![Null; 65]));
    let mut malformed = initial.clone();
    malformed.set("items", Array(vec![Null]));
    for document in [
        Null,
        s("{broken"),
        s("{\"a\":1,\"a\":2}"),
        s("[]"),
        s("{}"),
        s(fast::canonical(&initial)),
        s(fast::canonical(&unchanged)),
        s(fast::canonical(&existing)),
        s(fast::canonical(&many)),
        s(fast::canonical(&malformed)),
    ] {
        cases.push(case("sink", Array(vec![document, records[0].clone()])));
    }
    cases.push(case("sink", Array(vec![Null, Null])));
    compare(&cases, |kind, args| {
        let [a, b] = array(args) else { unreachable!() };
        if kind == "bound" {
            return Bool(bound(a, b));
        }
        let dir = Temp::new();
        let path = dir.0.join("dataset.json");
        if a != &Null {
            fs::write(&path, text(a)).unwrap();
        }
        let sink = DatasetSink::with_clock(&dir.0, now()).unwrap();
        let result = sink.ingest(b).map(s).unwrap_or_else(failed);
        assert!(fs::read_dir(&dir.0)
            .unwrap()
            .all(|p| p.unwrap().path() == path));
        Array(vec![
            result,
            fs::read_to_string(path).map_or(Null, Value::string),
        ])
    });
}

#[test]
// eci_jobs.py: def adapter_runner(spec, should_stop, progress)
fn adapter_binding_and_local_plan() {
    let dir = Temp::new();
    let sample = dir.0.join("a.json");
    let bad = dir.0.join("bad.json");
    let missing = dir.0.join("missing.json");
    let data = oracle(SCRIPT, &[case("samples", Null)]).pop().unwrap();
    fs::write(&sample, fast::canonical(&data)).unwrap();
    fs::write(&bad, "{bad").unwrap();
    let mut cases = vec![];
    for paths in [
        vec![],
        vec![&sample],
        vec![&sample, &sample],
        vec![&bad],
        vec![&missing],
    ] {
        for n in [num(1), num(0), num(7)] {
            cases.push(case(
                "plan",
                Array(vec![
                    Array(paths.iter().map(|path| s(path.to_str().unwrap())).collect()),
                    n,
                ]),
            ));
        }
    }
    let mut spec = normalize_request(&request(), &policy()).unwrap();
    spec.set("sample_files", Array(vec![s(sample.to_str().unwrap())]));
    spec.set("output_dir", s(dir.0.to_str().unwrap()));
    spec.set("base_url", at(&lane(), "base").clone());
    for key in FACT_FIELDS {
        let mut updated = spec.clone();
        updated.set("facts", Value::object(vec![(key, s("fixture"))]));
        cases.push(case("adapter", Array(vec![updated, Null])));
    }
    let mut escaped = spec.clone();
    let mut path = pytext(at(&spec, "output_dir")).clone() + "/./sample";
    path.push_codepoint(0xdcff);
    escaped.set("sample_files", Array(vec![s(&path)]));
    escaped.set("output_dir", s(path.clone() + "/result"));
    cases.push(case("adapter", Array(vec![escaped, Null])));
    cases.push(case("adapter", Array(vec![spec, s("cancel")])));
    for files in [
        Null,
        Bool(true),
        Array(vec![num(1)]),
        Array(vec![s("relative")]),
        json::loads_with_message(r#""/\ud800""#).unwrap(),
        Array(vec![s(sample.to_str().unwrap())]),
        Array(vec![s(path.clone())]),
        Array(vec![s(path + "/..")]),
        Array(vec![]),
    ] {
        cases.push(case("engine", Value::object(vec![("a", files)])));
    }
    compare(&cases, |kind, args| {
        if kind == "engine" {
            let temp = Temp::new();
            return Engine::new(
                &temp.0,
                EngineOptions {
                    sample_sets: args.clone(),
                    ..EngineOptions::default()
                },
            )
            .map(|e| {
                e.close();
                Null
            })
            .unwrap_or_else(failed);
        }
        let [a, b] = array(args) else { unreachable!() };
        if kind == "plan" {
            let paths = array(a)
                .iter()
                .map(|v| PathBuf::from(text(v)))
                .collect::<Vec<_>>();
            return default_plan_size(&paths, b).unwrap_or_else(failed);
        }
        if b.truthy() {
            return adapter_runner(a, &|| Some("cancel"), &|_, _| unreachable!())
                .unwrap_or_else(failed);
        }
        adapter_runner_with(a, &|| None, |url, model, paths, out, options| {
            Ok(Array(vec![
                url.clone(),
                model.clone(),
                Array(
                    paths
                        .iter()
                        .map(|p| s(agiw_orchestrator_mcp::python_str::fsdecode(p.as_os_str())))
                        .collect(),
                ),
                s(agiw_orchestrator_mcp::python_str::fsdecode(out.as_os_str())),
                options.clone(),
            ]))
        })
        .unwrap()
    });
}

struct Fixture {
    mode: String,
    root: PathBuf,
    engine: Mutex<Weak<Engine>>,
    events: Mutex<Vec<Value>>,
    lanes: Mutex<Vec<Value>>,
    ticks: AtomicUsize,
    gate: AtomicBool,
    record: Value,
    sink: DatasetSink,
}

impl Fixture {
    // test_eci_jobs.py: def open(self, state=None, **changes)
    fn open(self: &Arc<Self>) -> Engine {
        let target = self.clone();
        let policy_source = self.clone();
        let clock = self.clone();
        let runner = self.clone();
        let sink = self.clone();
        let options = EngineOptions {
            policy: Policy {
                gate: Arc::new(move || Ok(policy_source.gate.load(Ordering::SeqCst))),
                ..policy()
            },
            targets: Some(Arc::new(move || {
                Ok(Array(target.lanes.lock().unwrap().clone()))
            })),
            sample_sets: Value::object(vec![(
                "screening",
                Array(vec![s(self.root.join("sample.json").to_str().unwrap())]),
            )]),
            clock: Arc::new(move || clock.ticks.load(Ordering::SeqCst) as f64),
            now: now(),
            plan_size: Arc::new(|_, n| Ok(n.clone())),
            runner: Some(Arc::new(move |spec, stop, progress| {
                runner.run(spec, stop, progress)
            })),
            sink: Some(Arc::new(move |candidate| {
                sink.push(
                    sink.engine
                        .lock()
                        .unwrap()
                        .upgrade()
                        .unwrap()
                        .status()
                        .unwrap(),
                );
                if sink.mode == "sink" {
                    return Err(());
                }
                sink.push(s(sink.sink.ingest(candidate).unwrap()));
                sink.push(s(sink.sink.ingest(candidate).unwrap()));
                Ok(())
            })),
        };
        Engine::new(&self.root.join("state"), options).unwrap()
    }

    // test_eci_jobs.py: def __call__(self, spec, should_stop, progress)
    fn push(&self, event: Value) {
        self.events.lock().unwrap().push(event);
    }

    // test_eci_jobs.py: def __call__(self, spec, should_stop, progress)
    fn run(
        &self,
        spec: &Value,
        stop: &ShouldStop<'_>,
        progress: &Progress<'_>,
    ) -> Result<Value, JobError> {
        let engine = self.engine.lock().unwrap().upgrade().unwrap();
        let id = text(at(spec, "job_id"));
        self.push(without(spec, "output_dir sample_files"));
        let output = Path::new(text(at(spec, "output_dir")));
        assert!(output.is_dir());
        assert_eq!(output, self.root.join("state/runs").join(id));
        assert_eq!(
            at(spec, "sample_files"),
            &Array(vec![s(self.root.join("sample.json").to_str().unwrap())])
        );
        self.push(stop().map_or(Null, s));
        self.push(engine.status().unwrap());
        self.push(engine.run_next().unwrap_or_else(refused));
        progress(&num(1), &num(4));
        progress(&num(9), &num(4));
        progress(&Bool(true), &num(4));
        self.push(engine.job(id).unwrap());
        match self.mode.as_str() {
            "cancel" => {
                self.push(engine.cancel(id).unwrap());
                self.push(engine.cancel(id).unwrap());
                self.push(stop().map_or(Null, s));
            }
            "expired" => {
                self.ticks.store(60, Ordering::SeqCst);
                self.push(stop().map_or(Null, s));
                return Err(JobError::new("Stopped", ""));
            }
            "stopped" => return Err(JobError::new("Stopped", "")),
            "interrupt" => return Err(JobError::new("KeyboardInterrupt", "")),
            "unsafe" => return Err(JobError::validation("untrusted\ntext")),
            "error" => return Err(JobError::validation("unavailable")),
            "other" => return Err(JobError::new("OSError", "untrusted")),
            _ => {}
        }
        Ok(self.record.clone())
    }
}

// eci_jobs.py: def run_next(self)
fn trace(mode: &str, record: &Value) -> Value {
    let dir = Temp::new();
    let state = dir.0.join("state");
    let fixture = Arc::new(Fixture {
        mode: mode.into(),
        root: dir.0.clone(),
        engine: Mutex::new(Weak::new()),
        events: Mutex::new(vec![]),
        lanes: Mutex::new(vec![lane()]),
        ticks: AtomicUsize::new(0),
        gate: AtomicBool::new(true),
        record: record.clone(),
        sink: DatasetSink::with_clock(&dir.0, now()).unwrap(),
    });
    let mut engine = fixture.open();
    let req = request();
    let preview = engine.preview(&req).unwrap();
    let id = text(at(&preview, "job_id")).to_owned();
    let review = reviewed(&preview);
    let push = |event| fixture.push(event);
    push(engine.status().unwrap());
    push(engine.run_next().unwrap());
    push(preview);
    push(engine.job(&id).unwrap_or_else(refused));
    push(engine.submit(&req, &Null).unwrap_or_else(refused));
    let mut mismatch = review.clone();
    mismatch.set("review_sha256", s("x"));
    push(engine.submit(&req, &mismatch).unwrap_or_else(refused));
    push(engine.submit(&req, &review).unwrap());
    push(engine.submit(&req, &review).unwrap());
    push(engine.preview_resume(&id).unwrap_or_else(refused));
    let other = Engine::new(&state, EngineOptions::default()).unwrap();
    push(other.status().unwrap());
    push(other.job(&id).unwrap_or_else(refused));
    other.close();
    match mode {
        "restart" => {
            let _no_inherited_flock = CHILD_PROCESSES.write().unwrap();
            engine.close();
            engine = fixture.open();
        }
        "queue_cancel" => {
            push(engine.cancel(&id).unwrap());
            push(engine.cancel(&id).unwrap());
        }
        "gate" => fixture.gate.store(false, Ordering::SeqCst),
        "lanes" => fixture.lanes.lock().unwrap().clear(),
        "context" => fixture.lanes.lock().unwrap()[0].set("contextTokens", Null),
        "cap" => engine.policy_mut().max_wall_budget_s = s("5"),
        _ => {}
    }
    let engine = Arc::new(engine);
    *fixture.engine.lock().unwrap() = Arc::downgrade(&engine);
    push(engine.run_next().unwrap_or_else(refused));
    push(engine.status().unwrap());
    push(engine.job(&id).unwrap());
    push(read_status(&state).unwrap());
    push(engine.resume(&id, &review).unwrap_or_else(refused));
    if at(&engine.job(&id).unwrap(), "resumable").truthy() {
        let preview = engine.preview_resume(&id).unwrap();
        let review = reviewed(&preview);
        push(preview);
        push(engine.resume(&id, &review).unwrap_or_else(refused));
        if at(&engine.job(&id).unwrap(), "state") == &s("queued") {
            push(engine.resume(&id, &review).unwrap());
            push(engine.cancel(&id).unwrap());
        }
    }
    push(engine.cancel(&id).unwrap_or_else(refused));
    engine.close();
    push(engine.status().unwrap());
    push(engine.job(&id).unwrap_or_else(refused));
    push(engine.preview(&req).unwrap_or_else(refused));
    push(Value::string(
        fs::read_to_string(state.join("jobs.jsonl")).unwrap(),
    ));
    push(fs::read_to_string(dir.0.join("dataset.json")).map_or(Null, Value::string));
    let events = fixture.events.lock().unwrap().clone();
    Array(events)
}

#[test]
// eci_jobs.py: def run_next(self)
fn lifecycle_and_exact_journal() {
    let records = records();
    let cases: Vec<_> = [
        "success",
        "invalid",
        "incomplete",
        "mismatch",
        "error",
        "unsafe",
        "other",
        "sink",
        "interrupt",
        "cancel",
        "expired",
        "stopped",
        "queue_cancel",
        "restart",
        "gate",
        "lanes",
        "context",
        "cap",
    ]
    .iter()
    .map(|&mode| {
        let record = match mode {
            "invalid" => Null,
            "incomplete" => records[1].clone(),
            "mismatch" => records[2].clone(),
            _ => records[0].clone(),
        };
        case("trace", Array(vec![s(mode), record]))
    })
    .collect();
    for (input, expected) in cases.iter().zip(oracle(SCRIPT, &cases)) {
        let args = array(&array(input)[1]);
        let mode = text(&args[0]);
        let actual = trace(mode, &args[1]);
        for (i, (left, right)) in array(&actual).iter().zip(array(&expected)).enumerate() {
            assert_eq!(
                fast::canonical(left),
                fast::canonical(right),
                "{mode}: event {i}"
            );
        }
        assert_eq!(array(&actual).len(), array(&expected).len(), "{mode}");
    }
}

#[test]
// eci_jobs.py: def _admit(self, request)
fn queue_and_attempt_limits_and_unsafe_journals() {
    let cases: Vec<_> = [
        "full",
        "attempts",
        "symlink",
        "hardlink",
        "large",
        "directory",
    ]
    .into_iter()
    .map(|mode| case("limits", s(mode)))
    .collect();
    compare(&cases, |_, arg| {
        let root = Temp::new();
        let mode = text(arg);
        let path = root.0.join("jobs.jsonl");
        match mode {
            "symlink" => std::os::unix::fs::symlink(root.0.join("missing"), path).unwrap(),
            "hardlink" => {
                fs::write(&path, []).unwrap();
                fs::hard_link(path, root.0.join("linked")).unwrap();
            }
            "large" => fs::File::create(path)
                .unwrap()
                .set_len(MAX_JOURNAL_BYTES as u64 + 1)
                .unwrap(),
            "directory" => fs::create_dir(path).unwrap(),
            _ => {}
        }
        let engine = configured_engine(&root.0);
        let mut events = vec![read_status(&root.0).unwrap(), engine.status().unwrap()];
        for i in 0..if mode == "full" { 9 } else { 1 } {
            let mut req = request();
            req.set("submission_id", s(format!("fixture-{i}")));
            let preview = engine.preview(&req).unwrap();
            let id = text(at(&preview, "job_id"));
            let mut review = reviewed(&preview);
            events.push(engine.submit(&req, &review).unwrap_or_else(refused));
            if mode == "attempts" {
                for _ in 0..MAX_ATTEMPTS {
                    events.push(engine.cancel(id).unwrap());
                    let next = engine.preview_resume(id);
                    if let Ok(preview) = &next {
                        review = reviewed(preview);
                    }
                    events.push(next.unwrap_or_else(refused));
                    events.push(engine.resume(id, &review).unwrap_or_else(refused));
                }
            }
        }
        events.push(engine.status().unwrap());
        Array(events)
    });
}

#[test]
// eci_jobs.py: def _utc_now()
fn utc_clock_uses_aware_seconds() {
    let instant = utc_now();
    let expected = oracle(SCRIPT, &[case("clock", s(instant.iso()))]);
    assert_eq!(stamp(&|| instant), expected[0]);
}

#[test]
fn journal_recovery_must_fit_before_writing() {
    for remaining in [0, 1, 200, 350] {
        let dir = Temp::new();
        let path = dir.0.join("jobs.jsonl");
        let mut raw = entry_line(&queued()).0;
        raw.resize(MAX_JOURNAL_BYTES - remaining, b'x');
        fs::write(&path, &raw).unwrap();
        let engine = Engine::new(&dir.0, EngineOptions::default()).unwrap();
        let status = engine.status().unwrap();
        assert_eq!(status.get("status"), Some(&s("unknown")));
        assert_eq!(
            status.get("reason"),
            Some(&s("The job journal exceeds its size limit."))
        );
        assert!(fs::read(&path).unwrap() == raw);
        engine.close();
    }
}

#[test]
fn journal_recovery_rechecks_ownership_before_flush() {
    let dir = Temp::new();
    let path = dir.0.join("jobs.jsonl");
    let raw = entry_line(&queued()).0;
    fs::write(&path, &raw).unwrap();
    let root = dir.0.clone();
    let mut options = configured_options(&root);
    options.now = Arc::new(move || {
        fs::rename(root.join("engine.lock"), root.join("old")).unwrap();
        from_unix_seconds(0)
    });
    let engine = Engine::new(&dir.0, options).unwrap();
    let status = engine.status().unwrap();
    assert_eq!(at(&status, "owner"), &Bool(false));
    assert_eq!(at(&status, "reason"), &s("The job engine lock changed."));
    assert_eq!(fs::read(path).unwrap(), raw);
}

#[test]
fn panic_in_gate_releases_callback_owner() {
    let dir = Temp::new();
    let mut engine = configured_engine(&dir.0);
    engine.policy_mut().gate = Arc::new(|| panic!("gate"));
    std::thread::scope(|scope| {
        assert!(scope.spawn(|| engine.status()).join().is_err());
    });
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        engine.close();
        done.send(()).unwrap();
    });
    wait.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        at(&configured_engine(&dir.0).status().unwrap(), "owner"),
        &Bool(true)
    );
}

#[test]
fn replaced_engine_lock_cannot_claim_ownership() {
    let dir = Temp::new();
    let engine = configured_engine(&dir.0);
    let lock = dir.0.join("engine.lock");
    fs::rename(&lock, dir.0.join("old")).unwrap();
    let other = configured_engine(&dir.0);
    assert_eq!(at(&other.status().unwrap(), "owner"), &Bool(true));
    assert_eq!(at(&engine.status().unwrap(), "owner"), &Bool(false));
    assert_eq!(engine.run_next().unwrap_err().code, "not_owner");
    engine.close();
    assert_eq!(
        at(&configured_engine(&dir.0).status().unwrap(), "owner"),
        &Bool(false)
    );
}

#[test]
fn engine_lock_stays_exclusive_until_runner_returns() {
    let dir = Temp::new();
    let acquired = Arc::new(AtomicBool::new(true));
    let engine = Arc::new_cyclic(|weak: &Weak<Engine>| {
        let current = weak.clone();
        let acquired = acquired.clone();
        let root = dir.0.clone();
        let mut options = configured_options(&dir.0);
        options.runner = Some(Arc::new(move |_, _, _| {
            current.upgrade().unwrap().close();
            let other = configured_engine(&root);
            acquired.store(
                at(&other.status().unwrap(), "owner").truthy(),
                Ordering::SeqCst,
            );
            Ok(Null)
        }));
        Engine::new(&dir.0, options).unwrap()
    });
    let preview = engine.preview(&request()).unwrap();
    engine.submit(&request(), &reviewed(&preview)).unwrap();
    assert_eq!(engine.run_next().unwrap_err().code, "not_owner");
    assert!(!acquired.load(Ordering::SeqCst));
    assert_eq!(
        at(&configured_engine(&dir.0).status().unwrap(), "owner"),
        &Bool(true)
    );
}

#[test]
fn panic_in_runner_cannot_finish_job_or_keep_lock() {
    let dir = Temp::new();
    let mut options = configured_options(&dir.0);
    options.runner = Some(Arc::new(|_, _, _| panic!("runner")));
    let engine = Engine::new(&dir.0, options).unwrap();
    let preview = engine.preview(&request()).unwrap();
    engine.submit(&request(), &reviewed(&preview)).unwrap();
    std::thread::scope(|scope| {
        assert!(scope.spawn(|| engine.run_next()).join().is_err());
    });
    assert_eq!(at(&engine.status().unwrap(), "status"), &s("unknown"));
    let reopened = configured_engine(&dir.0);
    let job = reopened.job(text(at(&preview, "job_id"))).unwrap();
    assert_eq!(at(&job, "state"), &s("interrupted"));
}
