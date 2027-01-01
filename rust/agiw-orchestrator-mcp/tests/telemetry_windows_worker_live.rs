pub mod suite_oracle;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::online_code_repair::{windows_worker_held, WINDOWS_WORKER_IO_LOCK};
use agiw_orchestrator_mcp::telemetry_windows_probe::{ProbeObserved, ProbeSignal};
use agiw_orchestrator_mcp::telemetry_windows_worker_live::{WindowsWorker, WindowsWorkerHold};

const LIMIT: Duration = Duration::from_secs(30);
const WALL: f64 = 1_000_000.0;
static TESTS: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
enum Outcome {
    Observed,
    Missing,
    Condition(&'static str),
    Paused(Option<usize>),
    Error,
    FromProbe,
}

impl Outcome {
    // telemetry.py: def _windows_worker_probe_locked()
    fn reply(self) -> Result<Option<ProbeObserved>, ProbeSignal> {
        match self {
            Self::Observed => Ok(Some(ProbeObserved {
                heartbeat_unix: WALL - 50.0,
                models_advertised: vec!["gemma".to_owned(), "qwen".to_owned()],
                model_count: 2,
                lanes: None,
                hardware: Value::Null,
            })),
            Self::Missing | Self::FromProbe => Ok(None),
            Self::Condition(kind) => Err(ProbeSignal::Condition {
                kind,
                age: 5.0,
                lanes: None,
                hardware: Value::Null,
            }),
            Self::Paused(count) => Err(ProbeSignal::Paused(count)),
            Self::Error => Err(ProbeSignal::Unexpected),
        }
    }

    // telemetry.py: def _windows_worker_refresh(cache)
    fn request(self) -> Value {
        let (kind, reason) = match self {
            Self::Observed => ("observed", None),
            Self::Missing => ("missing", None),
            Self::Condition(kind) => (kind, None),
            Self::Paused(count) => ("paused", count),
            Self::Error => ("error", None),
            Self::FromProbe => ("self", None),
        };
        Value::Array(vec![
            Value::string("finish"),
            Value::string(kind),
            reason.map_or(Value::Null, |count| Value::integer(count as i128)),
        ])
    }
}

#[derive(Default)]
struct Clocks {
    mono: f64,
    reads: Vec<Value>,
}

impl Clocks {
    // telemetry.py: def _windows_worker_refresh(cache)
    fn read(&mut self, name: &str) -> f64 {
        self.reads.push(Value::Array(vec![
            Value::string(name),
            Value::Bool(WINDOWS_WORKER_IO_LOCK.try_lock().is_err()),
        ]));
        if name == "mono" {
            self.mono
        } else {
            WALL
        }
    }
}

struct Session {
    oracle: suite_oracle::Oracle,
    worker: Arc<WindowsWorker>,
    clocks: Arc<Mutex<Clocks>>,
    entered: Receiver<bool>,
    release: Sender<Outcome>,
    reports: Receiver<Value>,
}

impl Session {
    // telemetry.py: def _windows_worker_probe_locked()
    fn new() -> Self {
        let (started, entered) = mpsc::channel();
        let (release, replies) = mpsc::channel::<Outcome>();
        let replies = Mutex::new(replies);
        let (report, reports) = mpsc::channel();
        let slot = Arc::new(OnceLock::<Weak<WindowsWorker>>::new());
        let current = Arc::clone(&slot);
        let clocks = Arc::new(Mutex::new(Clocks::default()));
        let mono = Arc::clone(&clocks);
        let wall = Arc::clone(&clocks);
        let worker = WindowsWorker::new(
            Box::new(move |cancel| {
                started
                    .send(WINDOWS_WORKER_IO_LOCK.try_lock().is_err())
                    .expect("probe entered");
                let outcome = replies
                    .lock()
                    .expect("probe replies")
                    .recv_timeout(LIMIT)
                    .expect("probe release");
                let mut values = Vec::new();
                if matches!(outcome, Outcome::FromProbe) {
                    let worker = current
                        .get()
                        .and_then(Weak::upgrade)
                        .expect("current probe");
                    values.push(Value::Bool(worker.stop(Duration::from_secs(5))));
                    let held = worker.hold(Duration::from_secs(5));
                    values.push(Value::Bool(held.finished()));
                }
                values.push(Value::Bool(cancel.load(Ordering::SeqCst)));
                report.send(Value::Array(values)).expect("probe report");
                outcome.reply()
            }),
            Box::new(move || mono.lock().expect("clock").read("mono")),
            Box::new(move || wall.lock().expect("clock").read("wall")),
        );
        slot.set(Arc::downgrade(&worker)).expect("worker slot");
        Self {
            oracle: suite_oracle::Oracle::new(include_str!(
                "telemetry_windows_worker_live.pyfragment"
            )),
            worker,
            clocks,
            entered,
            release,
            reports,
        }
    }

    // telemetry.py: def _windows_worker(now)
    fn ask(&mut self, op: &str) -> Value {
        self.oracle.ask(&Value::Array(vec![Value::string(op)]))
    }

    // telemetry.py: def _windows_worker(now)
    fn poll(&mut self, mono: f64, now: f64, busy: bool) {
        self.clocks.lock().expect("clock").mono = mono;
        let io = busy.then(|| WINDOWS_WORKER_IO_LOCK.try_lock().expect("busy owner"));
        let (worker, source) = self.worker.windows_worker(now);
        if busy {
            assert!(self.worker.hold(LIMIT).finished());
            assert!(self.entered.try_recv().is_err());
        }
        drop(io);
        let expected = self.oracle.ask(&Value::Array(vec![
            Value::string("poll"),
            Value::Float(mono),
            Value::Float(now),
            Value::Bool(busy),
        ]));
        assert_eq!(
            Value::Array(vec![worker, source]),
            expected,
            "poll at {mono}"
        );
    }

    // telemetry.py: def _windows_worker_probe()
    fn start(&mut self, mono: f64, now: f64) {
        self.poll(mono, now, false);
        assert!(self.entered.recv_timeout(LIMIT).expect("probe entered"));
        assert_eq!(self.ask("entered"), Value::Bool(true));
    }

    // telemetry.py: def _windows_worker_refresh(cache)
    fn finish(&mut self, outcome: Outcome) {
        self.release.send(outcome).expect("release probe");
        assert!(self.worker.hold(LIMIT).finished());
        let report = self.reports.recv_timeout(LIMIT).expect("probe report");
        let reads = std::mem::take(&mut self.clocks.lock().expect("clock").reads);
        let expected = self.oracle.ask(&outcome.request());
        assert_eq!(Value::Array(vec![report, Value::Array(reads)]), expected);
    }

    // telemetry.py: def _windows_worker(now)
    fn probe(&mut self, mono: f64, now: f64, outcome: Outcome) {
        self.start(mono, now);
        self.finish(outcome);
        self.idle_poll(mono, now);
    }

    // telemetry.py: def _windows_worker(now)
    fn idle_poll(&mut self, mono: f64, now: f64) {
        self.poll(mono, now, false);
        let held = self.hold();
        assert!(held.finished());
        self.end_hold(held);
    }

    // telemetry.py: def hold_windows_worker_probe(timeout)
    fn hold(&mut self) -> WindowsWorkerHold {
        let held = self.worker.hold(Duration::ZERO);
        assert_eq!(Value::Bool(held.finished()), self.ask("hold"));
        held
    }

    // telemetry.py: def hold_windows_worker_probe(timeout)
    fn end_hold(&mut self, held: WindowsWorkerHold) {
        drop(held);
        assert_eq!(Value::Bool(windows_worker_held()), self.ask("drop"));
    }
}

#[test]
// telemetry.py: def _windows_worker(now)
fn polls_and_refreshes_match_python() {
    let _serial = TESTS.lock().expect("worker tests");
    let mut session = Session::new();
    session.start(0.0, WALL);
    session.poll(10.0, WALL, false);
    session.finish(Outcome::Observed);
    session.poll(10.0, WALL, true);
    session.idle_poll(19.99, WALL);
    session.probe(20.0, WALL, Outcome::Missing);
    session.idle_poll(79.99, WALL);
    session.probe(80.0, WALL, Outcome::Error);
    session.probe(140.0, WALL, Outcome::Condition("degraded"));
    session.probe(150.0, WALL, Outcome::Condition("stopped"));
    session.probe(160.0, WALL, Outcome::Observed);
    session.probe(170.0, WALL, Outcome::Paused(Some(2)));
    session.probe(180.0, WALL, Outcome::Paused(None));
    let (mut rng, cases) = suite_oracle::corpus(32);
    for index in 0..cases {
        let count = rng.below(10_002);
        let outcome = *rng.choice(&[
            Outcome::Observed,
            Outcome::Missing,
            Outcome::Error,
            Outcome::Paused(Some(count)),
            Outcome::Paused(None),
            Outcome::Condition("stopped"),
            Outcome::Condition("degraded"),
        ]);
        let now = WALL + *rng.choice(&[-51.0, -50.0, 0.0, 10.0, 10.001, 60.0, 61.0]);
        session.probe(240.0 + index as f64 * 60.0, now, outcome);
    }
}

#[test]
// telemetry.py: def hold_windows_worker_probe(timeout)
fn overlapping_holds_and_cancel_match_python() {
    let _serial = TESTS.lock().expect("worker tests");
    let mut session = Session::new();
    let first = session.hold();
    let second = session.hold();
    session.poll(0.0, WALL, false);
    session.end_hold(first);
    session.start(0.0, WALL);
    session.end_hold(second);
    let active = session.hold();
    assert!(!active.finished());
    session.poll(10.0, WALL, false);
    session.end_hold(active);
    session.worker.cancel();
    assert_eq!(session.ask("cancel"), Value::Bool(true));
    session.finish(Outcome::Observed);
    session.idle_poll(100.0, WALL + 100.0);
}

#[test]
// telemetry.py: def stop_windows_worker_probe(timeout)
fn repeated_stop_and_self_stop_match_python() {
    let _serial = TESTS.lock().expect("worker tests");
    for from_probe in [false, true] {
        let mut session = Session::new();
        session.start(0.0, WALL);
        if from_probe {
            session.finish(Outcome::FromProbe);
        } else {
            for _ in 0..2 {
                assert_eq!(
                    Value::Bool(session.worker.stop(Duration::ZERO)),
                    session.ask("stop")
                );
            }
            session.finish(Outcome::Missing);
        }
        assert_eq!(
            Value::Bool(session.worker.stop(Duration::ZERO)),
            session.ask("stop")
        );
        session.idle_poll(60.0, WALL);
    }
}

#[test]
fn panic_in_heartbeat_discards_previous_and_retries() {
    use std::sync::atomic::AtomicUsize;
    let _serial = TESTS.lock().unwrap();
    let step = Arc::new(AtomicUsize::new(0));
    let probe = step.clone();
    let timer = step.clone();
    let worker = WindowsWorker::new(
        Box::new(move |_| {
            assert_ne!(probe.load(Ordering::SeqCst), 1);
            Outcome::Observed.reply()
        }),
        Box::new(move || timer.load(Ordering::SeqCst) as f64 * 60.),
        Box::new(|| WALL),
    );
    for (i, state) in ["advertised", "unknown", "advertised"].iter().enumerate() {
        step.store(i, Ordering::SeqCst);
        worker.windows_worker(WALL);
        assert!(worker.hold(Duration::from_secs(2)).finished());
        let (reading, _) = worker.windows_worker(WALL);
        assert_eq!(reading.get("state").and_then(Value::as_str), Some(*state));
    }
}
