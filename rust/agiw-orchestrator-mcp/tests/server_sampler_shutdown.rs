#[path = "server/findings.rs"]
mod findings;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    eci_fast_check::values::{get, num, s, subset},
    inference_collect::ProbeError,
    json::Value::{self, Array, Bool, Float, Null},
    live_feed_sources::Probes,
    mem_guard_common::Error,
    mem_guard_embed::GuardProbes,
    model_control::{
        self,
        journal::{DurableModelJournal, Identity},
        ControlError, ModelControl, Runner,
    },
    remote_machines::BackgroundProbes,
    server::{
        handler::{Handler, MonitorServer, Options},
        sample,
        sample::Runtime,
        SampleContext, SnapshotStore,
    },
    server_runtime_live::{LiveServices, Readers, Snapshot},
    telemetry_live::{CommandOutcome, TelemetryRoots},
};
use findings::{options, Running, WAIT};
use std::{
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant},
};
use suite_oracle::{corpus, Oracle};

const NOW: f64 = 1_700_000_000.;
const ORACLE: &str = include_str!("server_sampler_shutdown.pyfragment");
const FIELDS: &str =
    "sequence sampledAt fullSampledAt models history events activityKnown collectorDiagnostics";

// telemetry.py: def collect_snapshot()
fn inventory(loaded: bool) -> Value {
    let sources = ["lms-ps", "lmstudio-api"].map(|id| {
        Value::object(vec![
            ("id", s(id)),
            ("state", s("live")),
            ("ageSeconds", num(0)),
        ])
    });
    let row = Value::object(vec![
        ("id", s("m")),
        ("name", s("m")),
        ("host", s("mac")),
        ("ageSeconds", num(0)),
        ("modelKey", s("m")),
        ("source", s(if loaded { "lms-ps" } else { "lmstudio-api" })),
        ("instanceId", s("m")),
        ("state", s(if loaded { "idle" } else { "unloaded" })),
        ("loaded", Bool(loaded)),
        ("queued", num(0)),
        (
            "loadedInstanceIds",
            Array(if loaded { vec![s("m")] } else { vec![] }),
        ),
    ]);
    Value::object(vec![
        ("sampledAt", Float(if loaded { NOW } else { NOW + 0.25 })),
        ("sources", Array(sources.into())),
        ("models", Array(vec![row])),
    ])
}

struct Memory;

impl GuardProbes for Memory {
    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, _: Option<&Value>) -> Result<Value, Error> {
        Err(Error::ValueError("fixture"))
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, _: Option<&[Value]>, _: Option<&Value>) -> Result<Vec<Value>, Error> {
        Ok(vec![])
    }
}

// server.py: def main()
fn services(home: &Path, snapshot: Snapshot) -> LiveServices {
    let roots = TelemetryRoots {
        home: home.into(),
        current_dir: home.into(),
        default_search_path: home.into(),
        router_root: home.join("router"),
        router_script: home.join("script"),
        system_applications: home.into(),
        uid: home.metadata().unwrap().uid(),
    };
    let mut services = LiveServices::new(
        home,
        roots,
        Box::new(|| Ok(vec![])),
        snapshot,
        Box::new(|| {}),
        Box::new(|_| true),
    );
    services.guard_probes = Arc::new(|| Some(Box::new(Memory)));
    services.notifier = Arc::new(|_, _| Err("fixture".into()));
    services.probes = |_| Probes {
        wall: Box::new(|| NOW),
        monotonic: Box::new(|| 0.),
        alive: Box::new(|_| false),
        runner: Box::new(|_| CommandOutcome::TimedOut),
        reader_blocked: Box::new(|_| true),
    };
    services.readers = Box::new(|| Readers {
        wall: || NOW,
        monotonic: Box::new(|| 0.),
        wait: Box::new(|stop, _| stop.store(true, Ordering::Release)),
        gpu: Box::new(|| {
            Ok((
                Null,
                Value::object(vec![("id", s("mac-gpu")), ("state", s("unavailable"))]),
            ))
        }),
        config: Box::new(|| Ok(Null)),
        tunnels: Box::new(|| Ok((Null, Array(vec![])))),
        clients: Box::new(|_| Ok((vec![], vec![]))),
        fetch: Box::new(|_, _| Err(ProbeError::new("unavailable"))),
        remote: BackgroundProbes::with_fetch(
            3.,
            |_, _| Err(ProbeError::new("unavailable")),
            || NOW,
        ),
        veritas_url: Some(String::new()),
    });
    services
}

// server.py: def sample(store, stop, feed=None, **kwargs)
fn context(stop: Arc<AtomicBool>, server: Weak<MonitorServer>) -> SampleContext {
    SampleContext {
        stop,
        server,
        auto: None,
        publisher: None,
    }
}

// server.py: def sample(store, stop, feed=None, **kwargs)
fn detached(
    services: &LiveServices,
    stop: Arc<AtomicBool>,
    handler: &Handler,
) -> impl Runtime + Send + 'static {
    services.runtime_for(context(stop, Weak::new()), Some(handler))
}

// model_control.py: def read(self)
fn state(mut row: Value) -> Value {
    if get(&row, "operationId").truthy() {
        row.set("operationId", s("current"));
    }
    row
}

// model_control.py: def reconcile(self, operation_id)
fn operations(oracle: &mut Oracle, case: &'static str, stale: Value) {
    let expected = oracle.ask(&Array(vec![
        s(case),
        inventory(true),
        inventory(false),
        stale.clone(),
    ]));
    let store = Arc::new(SnapshotStore::with_clock(|| NOW));
    store.publish(&inventory(true), false).unwrap();
    let (entered, ready) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let blocked = Mutex::new(blocked);
    let snapshots = store.clone();
    let runner = Runner::Injected(Box::new(move |_, _| {
        if case == "running" {
            entered.send(()).unwrap();
            blocked.lock().expect("gate").recv_timeout(WAIT).unwrap();
        }
        if case == "settled" {
            snapshots.publish(&inventory(false), false).unwrap();
            return Ok(());
        }
        Err(ControlError::exception("OSError", "fixture"))
    }));
    let samples = store.clone();
    let mut control = model_control::Options::new(move || store.read_model(), runner);
    control.now = Box::new(|| NOW);
    control.memory_config = Box::new(|| None);
    control.verify_timeout = Duration::from_secs(1);
    let controller = ModelControl::new(control).unwrap();
    let mut handler = Handler::new(0, samples, options(&oracle.home));
    handler.model_control = controller.clone();
    let services = services(&oracle.home, Arc::new(|_| Ok(inventory(false))));
    let mut runtime = detached(&services, Arc::new(AtomicBool::new(true)), &handler);
    if case != "idle" {
        controller
            .request(&s("unload"), &s("m"), None, None)
            .unwrap();
        if case == "running" {
            ready.recv_timeout(WAIT).unwrap();
        } else {
            assert!(controller.join(&Float(3.), None).unwrap());
        }
    }
    drop(handler);
    let current = get(&controller.read(), "operationId").clone();
    let mut actual = vec![state(runtime.model_state().unwrap())];
    for id in [stale, current] {
        actual.push(match runtime.reconcile(&id) {
            Ok(()) => Null,
            Err(error) => Array(vec![s(error.code), s(error.message)]),
        });
    }
    actual.push(state(runtime.model_state().unwrap()));
    if case == "running" {
        controller.cancel(None).unwrap();
        let start = Instant::now();
        actual.push(Bool(controller.join(&Float(0.45), None).unwrap()));
        assert!(
            (Duration::from_millis(400)..Duration::from_millis(1500)).contains(&start.elapsed())
        );
        release.send(()).unwrap();
        assert!(controller.join(&Float(3.), None).unwrap());
    }
    assert_eq!(Array(actual), expected, "{case}");
}

#[test]
// model_control.py: def read(self)
fn idle_after_drop() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, n) = corpus(5);
    operations(&mut oracle, "idle", s(""));
    for _ in 0..n {
        operations(&mut oracle, "idle", s(rng.next_u64().to_string()));
    }
}

#[test]
// model_control.py: def join(self, timeout, *, operation_id=None)
fn running_after_drop() {
    operations(&mut Oracle::new(ORACLE), "running", s("stale"));
}

#[test]
// model_control.py: def reconcile(self, operation_id)
fn failed_after_drop() {
    operations(&mut Oracle::new(ORACLE), "failed", s("stale"));
}

#[test]
// model_control.py: def reconcile(self, operation_id)
fn settled_after_drop() {
    operations(&mut Oracle::new(ORACLE), "settled", s("stale"));
}

// durable_model_journal.py: def begin(self, **kwargs)
fn pending(home: &Path) -> Options {
    let path = home.join("rust-journal");
    let journal = DurableModelJournal::new(&path).unwrap();
    journal.provision_new().unwrap();
    let id = Identity {
        operation_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        action: "unload",
        model_id: "m",
        model_key: "m",
    };
    journal.begin(id, NOW - 2.).unwrap();
    journal.finish(id, 1, NOW - 1., true, None).unwrap();
    let mut options = options(home);
    options.clock = Arc::new(|| NOW);
    options.journal_path = Some(path);
    options
}

// server.py: def shutdown(*_)
fn shutdown(live: bool) {
    let mut oracle = Oracle::new(ORACLE);
    let store = Arc::new(SnapshotStore::with_clock(|| NOW));
    let options = pending(&oracle.home);
    let mut monitor = None;
    let mut handler = None;
    if live {
        monitor = Some(MonitorServer::new(0, store.clone(), options).unwrap());
    } else {
        handler = Some(Handler::new(0, store.clone(), options));
    }
    let expected = oracle.ask(&Array(vec![
        s(if live { "live" } else { "shutdown" }),
        Null,
        inventory(false),
        s(FIELDS),
    ]));
    let (entered, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let services = services(
        &oracle.home,
        Arc::new(move |_| {
            entered.send(()).unwrap();
            gate.lock().expect("gate").recv_timeout(WAIT).unwrap();
            Ok(inventory(false))
        }),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let weak = monitor.as_ref().map(Arc::downgrade).unwrap_or_default();
    let port = monitor.as_ref().map(|server| server.port());
    let listener = monitor.as_ref().map(Running::start);
    let (done, result) = mpsc::channel();
    let snapshots = Arc::downgrade(&store);
    let worker = if let Some(handler) = &handler {
        sampling(store, detached(&services, stop.clone(), handler), done)
    } else {
        sampling(
            store,
            services.runtime(context(stop.clone(), weak.clone())),
            done,
        )
    };
    ready.recv_timeout(WAIT).unwrap();
    stop.store(true, Ordering::Release);
    drop(listener);
    let owner = monitor
        .as_deref()
        .map(|m| &**m)
        .or(handler.as_ref())
        .unwrap();
    owner.model_control.cancel(None).unwrap();
    assert!(owner.model_control.join(&Float(0.45), None).unwrap());
    drop(handler);
    drop(monitor);
    assert!(weak.upgrade().is_none());
    if let Some(port) = port {
        drop(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
    }
    release.send(()).unwrap();
    let actual = result.recv_timeout(WAIT).unwrap();
    ended(&worker);
    assert!(snapshots.upgrade().is_none());
    assert_eq!(actual, expected);
}

// server.py: def sample(store, stop, feed=None, **kwargs)
fn sampling(
    store: Arc<SnapshotStore>,
    mut runtime: impl Runtime + Send + 'static,
    done: mpsc::Sender<Value>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let before = state(runtime.model_state().unwrap());
        sample(&store, &mut runtime, None, 0.15, 1.).unwrap();
        let after = state(runtime.model_state().unwrap());
        let row = store.read().unwrap().unwrap();
        let _ = done.send(Array(vec![before, after, subset(&row, FIELDS)]));
    })
}

// server.py: def shutdown(*_)
fn ended(thread: &thread::JoinHandle<()>) {
    let end = Instant::now() + WAIT;
    while !thread.is_finished() && Instant::now() < end {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(thread.is_finished());
}

#[test]
// server.py: def shutdown(*_)
fn full_sample_after_drop() {
    shutdown(false);
}

#[test]
// server.py: def shutdown(*_)
fn live_shutdown_loopback() {
    shutdown(true);
}
