pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Parsed, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common::{number, Error};
use agiw_orchestrator_mcp::mem_guard_embed::{Guard, GuardProbes};
use agiw_orchestrator_mcp::mem_guard_probes::{LevelFile, ProbeOptions, Probes};
use agiw_orchestrator_mcp::mem_guard_registry::{Registry, Tree};
use agiw_orchestrator_mcp::process::Outcome;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use suite_oracle::{corpus, Oracle};

const WAIT: Duration = Duration::from_secs(5);
const ORACLE: &str = include_str!("mem_guard_embed.pyfragment");
type Gate = (mpsc::Sender<()>, mpsc::Receiver<()>);

thread_local! {
    static NOW: Cell<f64> = const { Cell::new(1000.0) };
    static STEP: RefCell<Value> = const { RefCell::new(Value::Null) };
    static SIGNALS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    static CALLS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    static GATE: RefCell<Option<Gate>> = const { RefCell::new(None) };
    static UNREADABLE_RECORD: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn parse(text: &str) -> Value {
    let Parsed::Value(value) = json::loads(text, json::LOADS) else {
        panic!("invalid fixture {text}");
    };
    value
}

// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn array(value: &Value) -> &[Value] {
    let Value::Array(items) = value else {
        panic!("expected array {value:?}");
    };
    items
}

// mem_guard.py: def tick(self, state=None)
fn clock() -> f64 {
    NOW.get()
}

// mem_guard.py: def tree(self)
fn tree() -> Option<Tree> {
    if let Some((entered, release)) = GATE.take() {
        entered.send(()).expect("entered");
        release
            .recv_timeout(WAIT)
            .expect("close before tick finishes");
    }
    let uid = i128::from(agiw_posix_sys::getuid());
    Some(Tree::from([(42, (1, uid)), (999999, (1, uid))]))
}

// mem_guard.py: def identities(self, pids)
fn identities(pids: &[i128]) -> Option<BTreeMap<i128, Value>> {
    let identity = Value::object(vec![
        ("uid", Value::integer(agiw_posix_sys::getuid().into())),
        ("ppid", Value::integer(1)),
        ("comm", Value::string("worker")),
        ("startTime", Value::string("fixture")),
    ]);
    Some(
        pids.iter()
            .copied()
            .filter(|pid| matches!(pid, 42 | 999999))
            .map(|pid| (pid, identity.clone()))
            .collect(),
    )
}

// mem_guard.py: def _signal(self, pid, sig)
fn record_signal(pid: i32, sig: i32) -> std::io::Result<()> {
    SIGNALS.with_borrow_mut(|calls| {
        calls.push(Value::Array(vec![
            Value::integer(pid.into()),
            Value::integer(sig.into()),
        ]))
    });
    Ok(())
}

struct Fixture(Probes);

impl GuardProbes for Fixture {
    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu_alloc_bytes: Option<&Value>) -> Result<Value, Error> {
        if STEP.with_borrow(|s| s.get("fail").and_then(Value::as_str) == Some("read")) {
            return Err(Error::ValueError("OSERROR"));
        }
        GuardProbes::read(&self.0, gpu_alloc_bytes)
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(
        &self,
        models: Option<&[Value]>,
        gpu_alloc_bytes: Option<&Value>,
    ) -> Result<Vec<Value>, Error> {
        CALLS.with_borrow_mut(|calls| {
            calls.push(Value::Array(vec![
                Value::Float(clock()),
                models.map_or(Value::Null, |items| Value::Array(items.to_vec())),
                gpu_alloc_bytes.cloned().unwrap_or(Value::Null),
            ]))
        });
        if STEP.with_borrow(|s| s.get("fail").and_then(Value::as_str) == Some("consumers")) {
            return Err(Error::ValueError("OSERROR"));
        }
        if models.is_some() && STEP.with_borrow(|s| s.contains_key("empty")) {
            return Ok(Vec::new());
        }
        GuardProbes::consumers(&self.0, models, gpu_alloc_bytes)
    }
}

// mem_guard_probes.py: def __init__(self, *, sysctl=None, runner=None, statvfs=None, clock=None, wall=None, vm_path=VM_PATH, background=False, level_file=None, memory_pressure=False)
fn probes(rows: String) -> Fixture {
    Fixture(Probes::new(ProbeOptions {
        sysctl: Box::new(|name, size| {
            let key = match name {
                "kern.memorystatus_vm_pressure_level" => "pressure",
                "kern.memorystatus_level" => "available",
                "hw.memsize" => return Some((16_u64 << 30).to_ne_bytes().to_vec()),
                "hw.pagesize" => return Some(4096_u64.to_ne_bytes().to_vec()),
                "vm.swapusage" => return Some(vec![0; size]),
                _ => return None,
            };
            let n = STEP.with_borrow(|s| number(s.get(key)))? as u64;
            Some(n.to_ne_bytes().to_vec())
        }),
        runner: Box::new(move |args, _, _| Outcome::Exited {
            code: Some(0),
            stdout: if args.first() == Some(&"/bin/ps") {
                rows.clone()
            } else {
                String::new()
            },
            stderr: String::new(),
        }),
        statvfs: Box::new(|_| Ok(32 << 30)),
        clock: Box::new(clock),
        wall: Box::new(clock),
        ..ProbeOptions::default()
    }))
}

// mem_guard.py: def close(self, timeout=1.0)
fn close_during_tick(guard: Arc<Guard>, step: Value, answers: &mut Vec<Value>) -> (Value, Value) {
    let (entered, started) = mpsc::channel();
    let (release, waiting) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    let worker = Arc::clone(&guard);
    let now = clock();
    std::thread::spawn(move || {
        NOW.set(now);
        STEP.set(step);
        GATE.set(Some((entered, waiting)));
        let pair = worker.sample(None, None, None, false);
        finished
            .send((pair, SIGNALS.take(), CALLS.take()))
            .expect("sample");
    });
    started.recv_timeout(WAIT).expect("tick reached pause");
    answers.push(Value::Array(guard.close(0.05)));
    release.send(()).expect("release tick");
    let (pair, signals, calls) = result.recv_timeout(WAIT).expect("tick finished");
    SIGNALS.with_borrow_mut(|out| out.extend(signals));
    CALLS.with_borrow_mut(|out| out.extend(calls));
    pair
}

// mem_guard.py: def unknown_block(now=None, reason="memory probes failed")
fn wall_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("wall time")
        .as_secs_f64()
}

// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn execute(root: &Path, case: &Value) -> Value {
    NOW.set(1000.0);
    let uid = agiw_posix_sys::getuid();
    let registry = Arc::new(
        Registry::new(root.into(), uid, 999999, clock).with_processes(
            tree,
            identities,
            record_signal,
        ),
    );
    let file = case.get("file").and_then(Value::as_str).expect("file");
    let level = || (!file.is_empty()).then(|| LevelFile::new(root.join(file), 3.0, clock, uid));
    let rows = case.get("rows").and_then(Value::as_str).expect("rows");
    let (send, delivered) = mpsc::channel();
    let guard = Arc::new(
        Guard::new(
            Some(Box::new(probes(rows.into()))),
            Arc::clone(&registry),
            clock,
            case.get("config").expect("config").clone(),
            level(),
            Arc::new(move |title, body| {
                send.send(Value::Array(vec![
                    Value::string(title),
                    Value::string(body),
                    Value::string(std::thread::current().name().unwrap_or_default()),
                ]))
                .map_err(|error| error.to_string())
            }),
            case.get("watchdog").is_some_and(Value::truthy),
        )
        .expect("guard"),
    );
    let mut answers = Vec::new();
    let mut notices = Vec::new();
    for (index, step) in array(case.get("steps").expect("steps")).iter().enumerate() {
        NOW.set(1000.0 + number(step.get("offset")).unwrap_or(index as f64));
        STEP.set(step.clone());
        if step.contains_key("close") {
            answers.push(Value::Array(guard.close(0.05)));
            assert!(registry
                .pause_all(&[], None)
                .expect("pause fence")
                .is_empty());
            continue;
        }
        let before = wall_time();
        let (mut block, source) = if step.contains_key("race") {
            close_during_tick(Arc::clone(&guard), step.clone(), &mut answers)
        } else {
            guard.sample(
                step.get("gpu"),
                step.get("models").map(array),
                step.get("pair"),
                step.get("live").is_some_and(Value::truthy),
            )
        };
        if step.contains_key("fail") {
            let sampled = number(block.get("sampledAt")).expect("failure timestamp");
            assert!((before..=wall_time()).contains(&sampled));
            block.set("sampledAt", Value::Null);
        }
        if !step.contains_key("direct") {
            answers.push(Value::Array(vec![
                block,
                source,
                level()
                    .and_then(|f| f.read().expect("level read"))
                    .unwrap_or(Value::Null),
            ]));
        }
        if step.contains_key("notice")
            || (step.contains_key("limit") && SIGNALS.with_borrow(|s| s.len() == 2))
        {
            notices.push(delivered.recv_timeout(WAIT).expect("notification"));
        }
    }
    drop(guard);
    assert!(matches!(
        delivered.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let journal = root.join("events.jsonl");
    let events = if journal.exists() {
        fs::read_to_string(journal)
            .expect("journal")
            .lines()
            .map(parse)
            .collect()
    } else {
        Vec::new()
    };
    Value::object(vec![
        ("answers", Value::Array(answers)),
        ("signals", Value::Array(SIGNALS.take())),
        ("consumers", Value::Array(CALLS.take())),
        ("notices", Value::Array(notices)),
        ("events", Value::Array(events)),
    ])
}

// mem_guard.py: def __init__(self, *, cfg=None, probes=None, registry=None, notifier=None, clock=None, watchdog=True, level_file=None)
fn compare(steps: Value, watchdog: bool, file: &str) -> Value {
    let mut oracle = Oracle::new(ORACLE);
    let root = oracle.home.join("state");
    let setup = || {
        fs::create_dir_all(root.join("pausable")).expect("entries");
        fs::write(
            root.join("pausable/42.json"),
            r#"{"schemaVersion":1,"pid":42,"label":"job","startTime":"fixture","comm":"worker"}"#,
        )
        .expect("entry");
        fs::write(root.join("blocked"), b"").expect("blocked directory");
    };
    let case = Value::object(vec![
        ("steps", steps),
        ("watchdog", Value::Bool(watchdog)),
        (
            "config",
            parse(r#"{"pause_after_seconds":1,"resume_after_seconds":1}"#),
        ),
        ("file", Value::string(file)),
        (
            "rows",
            Value::string("42 4096 /fixture/llama\n43 2048 /fixture/browser\n"),
        ),
    ]);
    setup();
    let expected = oracle.ask(&case);
    fs::remove_dir_all(&root).expect("reset fixture");
    setup();
    let actual = execute(&root, &case);
    assert_eq!(
        json::dumps(&actual, DUMPS_COMPACT_SORTED),
        json::dumps(&expected, DUMPS_COMPACT_SORTED)
    );
    expected
}

#[test]
// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn sample_pause_recover_and_close_match_python() {
    let steps = parse(
        r#"[
        {"pressure":1,"available":80},
        {"pressure":1,"available":30,"gpu":1073741824},
        {"pressure":0,"available":101},
        {"fail":"read"},
        {"pressure":2,"available":60,"fail":"consumers"},
        {"pressure":4,"available":7,"notice":true},
        {"pressure":4,"available":7,"models":[{"id":"alpha","state":"idle","loaded":true,"sizeBytes":1024}],"pair":{"ALPHA":"author"}},
        {"pressure":1,"available":90,"notice":true},
        {"pressure":1,"available":90,"models":[{"id":"alpha","state":"idle","loaded":true}],"pair":{"alpha":"reviewer"},"live":true},
        {"pressure":1,"available":50},
        {"pressure":4,"available":5},
        {"pressure":4,"available":5},
        {"close":true},
        {"pressure":2,"available":75},
        {"pressure":4,"available":1},
        {"pressure":4,"available":1},
        {"close":true}
    ]"#,
    );
    let python = compare(steps, true, "level.json");
    let answers = array(python.get("answers").expect("answers"));
    for level in ["ok", "watch", "tight", "critical", "unknown"] {
        assert!(
            answers.iter().any(|row| array(row)
                .first()
                .and_then(|block| block.get("level"))
                .and_then(Value::as_str)
                == Some(level)),
            "{level}"
        );
    }
    for state in ["live", "unavailable"] {
        assert!(
            answers.iter().any(|row| array(row)
                .get(1)
                .and_then(|source| source.get("state"))
                .and_then(Value::as_str)
                == Some(state)),
            "{state}"
        );
    }
    assert_eq!(
        array(&answers[0])[2].get("pressure"),
        Some(&Value::integer(1))
    );
    assert_eq!(
        array(&answers[2])[1].get("detail").and_then(Value::as_str),
        Some("macOS memory pressure is unreadable")
    );
    for answer in &answers[3..=4] {
        assert_eq!(
            array(answer)[1].get("detail").and_then(Value::as_str),
            Some("Memory probes failed")
        );
    }
    let events = array(python.get("events").expect("journal"));
    assert!(events
        .iter()
        .any(|e| e.get("type").and_then(Value::as_str) == Some("pause")));
    assert!(events
        .iter()
        .any(|e| e.get("type").and_then(Value::as_str) == Some("resume")
            && e.get("why").and_then(Value::as_str) == Some("recovered")));
    let paused = &array(&answers[6])[0];
    assert_eq!(array(paused.get("paused").expect("paused")).len(), 1);
    let tips = array(paused.get("suggestions").expect("pause tips"));
    assert!(tips[0].as_str().is_some_and(|s| s.contains("Nisi author")));
    assert_eq!(tips[1].as_str(), Some("1 background job paused"));
    let resumed = &array(&answers[8])[0];
    assert!(array(resumed.get("paused").expect("paused")).is_empty());
    let tips = array(resumed.get("suggestions").expect("resume tips"));
    assert_eq!(tips.len(), 1);
    assert!(tips[0]
        .as_str()
        .is_some_and(|s| s.contains("a Nisi route is running")));
    let shutdown = &array(&answers[12])[0];
    assert_eq!(
        shutdown.get("why").and_then(Value::as_str),
        Some("shutdown")
    );
    assert_eq!(array(shutdown.get("jobs").expect("jobs")).len(), 1);
    assert_eq!(
        events
            .last()
            .and_then(|e| e.get("why"))
            .and_then(Value::as_str),
        Some("shutdown")
    );
    assert!(array(&answers[16]).is_empty());
    assert_eq!(
        array(python.get("notices").expect("notifications")).len(),
        2
    );
}

#[test]
// mem_guard.py: def _body(self, level, reasons, state)
fn warning_retries_empty_consumers_for_background_notification() {
    let steps = parse(
        r#"[
        {"pressure":2,"available":75,"gpu":1073741824,"models":[],"empty":true,"notice":true}
    ]"#,
    );
    let python = compare(steps, true, "");
    let calls = array(python.get("consumers").expect("consumer calls"));
    assert_eq!(calls.len(), 2);
    assert_eq!(array(&calls[1])[1], Value::Null);
    assert_eq!(array(&calls[1])[2], Value::integer(1 << 30));
    let notices = array(python.get("notices").expect("notifications"));
    let body = array(&notices[0])[1].as_str().expect("body");
    assert!(body.contains("macOS memory pressure: warning"));
    assert!(body.contains("Mac GPU allocation"));
}

#[test]
// mem_guard.py: def close(self, timeout=1.0)
fn close_fences_a_pause_while_tick_is_reading_the_tree() {
    let steps = parse(
        r#"[
        {"pressure":4,"available":5,"notice":true},
        {"pressure":4,"available":5,"race":true},
        {"pressure":1,"available":80}
    ]"#,
    );
    let python = compare(steps, true, "");
    assert!(array(python.get("signals").expect("signals")).is_empty());
    assert_eq!(array(python.get("events").expect("events")).len(), 1);
}

fn paused_record_fixture() -> (suite_oracle::Cleanup, Registry) {
    let root = suite_oracle::Cleanup(
        agiw_orchestrator_mcp::urandom::mkdtemp("agiw-guard-record-").expect("fixture root"),
    );
    let registry = Registry::new(root.0.clone(), agiw_posix_sys::getuid(), 999998, clock)
        .with_processes(
            || {
                if let Some(path) = UNREADABLE_RECORD.take() {
                    // Make the locked open fail with O_NOFOLLOW after the unlocked read.
                    let saved = path.with_file_name("saved.json");
                    fs::rename(&path, &saved).expect("save paused record");
                    std::os::unix::fs::symlink(&saved, &path).expect("unreadable paused path");
                }
                tree()
            },
            identities,
            record_signal,
        );
    fs::create_dir(root.0.join("pausable")).expect("entries");
    fs::write(
        root.0.join("pausable/42.json"),
        r#"{"schemaVersion":1,"pid":42,"label":"first","startTime":"fixture","comm":"worker"}"#,
    )
    .expect("first entry");
    (root, registry)
}

fn add_second_entry(root: &Path) {
    fs::write(
        root.join("pausable/999999.json"),
        r#"{"schemaVersion":1,"pid":999999,"label":"second","startTime":"fixture","comm":"worker"}"#,
    )
    .expect("second entry");
}

#[test]
fn locked_open_failure_preserves_recovery_record() {
    let (root, registry) = paused_record_fixture();
    let path = root.0.join("paused.json");
    let saved = root.0.join("saved.json");
    assert_eq!(registry.pause_all(&[], None).expect("first pause").len(), 1);
    let original = fs::read(&path).expect("first recovery record");
    add_second_entry(&root.0);
    UNREADABLE_RECORD.set(Some(path.clone()));
    let added = registry.pause_all(&[], None).expect("retryable pause");
    let preserved = fs::symlink_metadata(&path)
        .expect("paused path")
        .file_type()
        .is_symlink();
    if preserved {
        fs::rename(&saved, &path).expect("restore readable paused record");
    }
    assert_eq!(
        fs::read(&path).expect("preserved recovery record"),
        original
    );
    let recorded = registry.paused().expect("recorded jobs");
    registry.resume(None, 2.0).expect("resume all");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].get("pid"), Some(&Value::integer(42)));
    assert!(preserved);
    assert!(added.is_empty());
    assert_eq!(
        SIGNALS.take(),
        vec![
            parse(&format!("[42,{}]", agiw_posix_sys::SIGSTOP)),
            parse(&format!("[42,{}]", agiw_posix_sys::SIGCONT)),
        ]
    );
    assert!(registry.paused().expect("remaining jobs").is_empty());
}

#[test]
fn corrupt_record_allows_pausing() {
    let (root, registry) = paused_record_fixture();
    fs::write(root.0.join("paused.json"), b"{").expect("corrupt record");
    assert_eq!(registry.pause_all(&[], None).expect("pause").len(), 1);
    assert_eq!(registry.paused().expect("recorded jobs").len(), 1);
    assert_eq!(SIGNALS.take().len(), 1);
}

#[test]
fn partly_invalid_record_keeps_valid_jobs_and_allows_pausing() {
    let (root, registry) = paused_record_fixture();
    let path = root.0.join("paused.json");
    assert_eq!(registry.pause_all(&[], None).expect("first pause").len(), 1);
    let mut mixed = parse(&fs::read_to_string(&path).expect("first recovery record"));
    let mut jobs = array(mixed.get("jobs").expect("jobs")).to_vec();
    jobs.push(Value::Null);
    mixed.set("jobs", Value::Array(jobs));
    fs::write(&path, json::dumps(&mixed, DUMPS_COMPACT_SORTED)).expect("mixed record");
    add_second_entry(&root.0);
    assert_eq!(
        registry.pause_all(&[], None).expect("second pause").len(),
        1
    );
    let jobs = registry.paused().expect("recorded jobs");
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].get("pid"), Some(&Value::integer(42)));
    assert_eq!(jobs[1].get("pid"), Some(&Value::integer(999999)));
    assert_eq!(SIGNALS.take().len(), 2);
}

#[test]
// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn disabled_watchdog_and_unwritable_level_file_match_python() {
    let steps = parse(
        r#"[
        {"pressure":2,"available":75},
        {"pressure":4,"available":10},
        {"pressure":4,"available":9},
        {"close":true}
    ]"#,
    );
    let python = compare(steps, false, "blocked/level.json");
    for field in ["events", "signals", "notices"] {
        assert!(array(python.get(field).expect("recording")).is_empty());
    }
    let first = array(&array(python.get("answers").expect("answers"))[0]);
    assert_eq!(first[0].get("level").and_then(Value::as_str), Some("tight"));
    assert_eq!(first[2], Value::Null);
}

#[test]
// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn generated_readings_models_and_routes_match_python() {
    let (mut rng, count) = corpus(128);
    let mut steps = Vec::new();
    for _ in 0..count {
        let mut step = Value::object(vec![
            ("pressure", Value::integer(*rng.choice(&[0, 1, 2, 3, 4]))),
            ("available", Value::integer(rng.below(105) as i128)),
            ("live", Value::Bool(rng.below(2) == 1)),
        ]);
        if rng.below(2) == 1 {
            step.set(
                "gpu",
                Value::integer(*rng.choice(&[-1, 0, 1 << 30, 1 << 53])),
            );
        }
        if rng.below(2) == 1 {
            let mut models = Vec::new();
            for id in ["alpha", "beta", "embed"].iter().take(rng.below(4)) {
                models.push(Value::object(vec![
                    ("id", Value::string(*id)),
                    ("state", Value::string(*rng.choice(&["idle", "busy"]))),
                    ("loaded", Value::Bool(rng.below(3) != 0)),
                    ("sizeBytes", Value::integer(rng.below(1 << 32) as i128)),
                ]));
            }
            step.set("models", Value::Array(models));
        }
        if rng.below(2) == 1 {
            step.set("pair", parse(r#"{"alpha":"author","beta":"reviewer"}"#));
        }
        steps.push(step);
    }
    compare(Value::Array(steps), false, "");
}

#[test]
// mem_guard.py: def tick(self, state=None)
fn failed_probes_still_resume_at_pause_limit() {
    for direct in [false, true] {
        let mut steps = parse(
            r#"[
                {"pressure":4,"available":5,"notice":true},
                {"pressure":4,"available":5},
                {"fail":"read","offset":1200},
                {"fail":"read","offset":1201,"limit":true}
            ]"#,
        );
        if direct {
            if let Value::Array(rows) = &mut steps {
                rows[3].set("direct", Value::Bool(true));
            }
        }
        let result = compare(steps, true, "");
        assert_eq!(array(result.get("signals").unwrap()).len(), 2);
        assert!(!array(result.get("events").unwrap())
            .iter()
            .any(|e| e.get("to").and_then(Value::as_str) == Some("unknown")));
        assert!(array(result.get("events").unwrap())
            .iter()
            .any(|e| e.get("why").and_then(Value::as_str) == Some("limit")));
    }
}

#[test]
fn panic_in_watchdog_does_not_reuse_poisoned_state() {
    use agiw_orchestrator_mcp::{mem_guard_policy, urandom};
    use std::sync::atomic::{AtomicBool, Ordering};
    static FIRST: AtomicBool = AtomicBool::new(true);
    let root = urandom::mkdtemp("guard-test-").unwrap();
    let registry = Registry::new(root.clone(), agiw_posix_sys::getuid(), 999999, clock)
        .with_processes(tree, identities, record_signal);
    let guard = Guard::new(
        Some(Box::new(probes(String::new()))),
        Arc::new(registry),
        || {
            assert!(!FIRST.swap(false, Ordering::Relaxed));
            clock()
        },
        mem_guard_policy::default_config(),
        None,
        Arc::new(|_, _| Ok(())),
        true,
    )
    .unwrap();
    let sample = || {
        STEP.set(parse(r#"{"pressure":1,"available":80}"#));
        guard.sample(None, None, None, false)
    };
    std::thread::scope(|scope| {
        assert!(scope.spawn(sample).join().is_err());
    });
    let (block, source) = sample();
    fs::remove_dir_all(root).unwrap();
    assert_eq!(block.get("level"), Some(&Value::string("unknown")));
    assert_eq!(source.get("state"), Some(&Value::string("unavailable")));
}
