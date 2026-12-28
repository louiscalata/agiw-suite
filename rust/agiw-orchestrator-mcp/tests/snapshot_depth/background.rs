#[path = "sampler.rs"]
mod sampler;
#[path = "../live_feed/sources.rs"]
mod sources;

use super::web;
use super::Float;
use super::{
    array, corpus, nesting, num, s, text, Array, Bool, Null, Oracle, SnapshotStore, Value,
};
use agiw_orchestrator_mcp::auto_unload::{self, AutoUnloader, CallbackError};
use agiw_orchestrator_mcp::eci_fast_check::values::get;
use agiw_orchestrator_mcp::json;
use agiw_orchestrator_mcp::model_control::{
    journal::{DurableModelJournal, Identity},
    ModelControl, Options, Runner,
};
use agiw_orchestrator_mcp::online_code_repair::{self, OnlineCodeRepair};
use agiw_orchestrator_mcp::server::handler::{monitor_busy, Handler, Repair};
use agiw_orchestrator_mcp::server_repair_live::LiveRepair;
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

// server.py: def sample(store, stop, feed=None, ...)
fn inventory() -> Value {
    // Retained snapshots bypass publish. The read needs machines to rebuild liveness.
    let mut sample = json::loads_with_message(r#"{
        "sampledAt":2.0,"sources":[{"id":"lms-ps","state":"live"},{"id":"lmstudio-api","state":"live"}],
        "pipeline":{"status":"idle","pendingMarkerObserved":false,"pendingMarkerUnreadable":false,"recoveryRequired":false,"pipelines":[]},
        "onlineCodeMode":{"active":false,"runCounts":{"running":0,"queued":0,"unresolved":0}},
        "activity":{"runs":[]},"components":[],"machines":[]
    }"#).unwrap();
    let rows = ["a", "b", "target"].map(|id| {
        Value::object(vec![
            ("host", s("mac")),
            ("id", s(id)),
            ("name", s(id)),
            ("modelKey", s(id)),
            ("instanceId", s(id)),
            ("source", s("lms-ps")),
            ("loaded", Bool(true)),
            ("ageSeconds", num(0)),
            ("state", s("idle")),
            ("queued", num(0)),
            ("loadedInstanceIds", Array(vec![s(id)])),
            ("metadata", Value::object(vec![("type", s("llm"))])),
        ])
    });
    sample.set("models", Array(rows.into()));
    sample
}

// model_control.py: def _observed(snapshot, action, model_id, model_key, after)
fn observed() -> Value {
    let mut sample = inventory();
    let mut row = array(get(&sample, "models"))[2].clone();
    row.set("id", s("inventory"));
    row.set("source", s("lmstudio-api"));
    row.set("loaded", Bool(false));
    row.set("state", s("unloaded"));
    row.set("loadedInstanceIds", Array(vec![]));
    sample.set("sampledAt", Float(2.25));
    sample.set("models", Array(vec![row]));
    sample
}

// server.py: def __init__(self, address, store, **options)
fn repair(home: &Path, store: Arc<SnapshotStore>) -> LiveRepair {
    let mut options =
        online_code_repair::Options::scripted(home, Arc::new(|_, _, _| unreachable!()));
    options.clock = Arc::new(|| 2.);
    LiveRepair::with_store(OnlineCodeRepair::new(options), store)
}

// model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
fn recovered(home: &Path, store: Arc<SnapshotStore>) -> Handler {
    let mut options = web::options(home);
    let path = home.join("journal");
    let journal = DurableModelJournal::new(&path).unwrap();
    journal.provision_new().unwrap();
    let id = Identity {
        operation_id: &"a".repeat(32),
        action: "unload",
        model_id: "target",
        model_key: "target",
    };
    journal.begin(id, 1.).unwrap();
    journal.finish(id, 1, 1.5, true, None).unwrap();
    options.journal_path = Some(path);
    Handler::new(0, store, options)
}

type Commands = Arc<Mutex<Vec<Value>>>;

// model_control.py: def _work(self, action, model_id, model_key, started, ...)
fn controller(
    store: Arc<SnapshotStore>,
    path: &str,
    nested: &Value,
    commands: Commands,
) -> ModelControl {
    let mut after = observed();
    if path == "verify" {
        after.set("x", nested.clone());
    }
    let verification = SnapshotStore::with_clock(|| 2.).with_retained_snapshot(after);
    let mut before = inventory();
    before.set("x", nested.clone());
    let check = SnapshotStore::with_clock(|| 2.).with_retained_snapshot(before);
    let worker = path == "worker";
    let reads = AtomicUsize::new(0);
    let called = commands.clone();
    let mut options = Options::new(
        move || {
            if !called.lock().unwrap().is_empty() {
                verification.read_model()
            } else if worker && reads.fetch_add(1, Ordering::SeqCst) == 1 {
                check.read_model()
            } else {
                store.read_model()
            }
        },
        Runner::Injected(Box::new(move |_, model| {
            commands.lock().unwrap().push(s(model));
            Ok(())
        })),
    );
    options.now = Box::new(|| 2.);
    options.verify_timeout = std::time::Duration::from_secs(2);
    ModelControl::new(options).unwrap()
}

// model_control.py: def read(self)
fn status(control: &ModelControl, commands: &Commands) -> Value {
    assert!(control.join(&num(4), None).unwrap());
    let state = control.read();
    let mut fields = ["status", "settlement", "workerActive", "message"]
        .map(|k| get(&state, k).clone())
        .to_vec();
    fields.push(Array(commands.lock().unwrap().clone()));
    Array(fields)
}

// server.py: def main()
fn unloader(home: &Path, handler: Arc<Handler>, busy: bool) -> AutoUnloader {
    let clock = Arc::new(AtomicUsize::new(0));
    let tick = clock.clone();
    let model = handler.clone();
    let mut options = auto_unload::Options::new(home, move |id| {
        model.request_auto_unload(id, Box::new(|| Ok(Box::new(|| Ok(())))))
    });
    options.clock = Box::new(move || Ok(tick.load(Ordering::SeqCst) as f64));
    options.now = Box::new(|| Ok(2.));
    options.busy_fn = Some(Box::new(move || {
        monitor_busy(&handler)
            .map(|busy| busy.map_or(Null, s))
            .map_err(|e| CallbackError::Exception(e.class.into()))
    }));
    options.route_check_fn = Some(Box::new(|| Ok(inventory())));
    let auto = AutoUnloader::new(options);
    auto.set_enabled(&Bool(true)).unwrap();
    if !busy {
        let data = inventory();
        for time in (0..1200).step_by(10) {
            clock.store(time, Ordering::SeqCst);
            auto.tick(&data);
        }
        clock.store(1200, Ordering::SeqCst);
    }
    auto
}

// server.py: def sample(store, stop, feed=None, ...)
fn run(home: &Path, path: &str, depth: usize, shape: &str, nested: Value) -> Value {
    let mut store = SnapshotStore::with_clock(|| 2.);
    if matches!(path, "inference" | "overlay" | "direct") {
        let mut prior = inventory();
        prior.set("x", nested.clone());
        store = store.with_retained_snapshot(prior);
    }
    let store = Arc::new(store);
    if path == "direct" {
        return repair(home, store)
            .request_fix("local")
            .map_or_else(|e| s(e.class), |v| get(&v, "reasonCode").clone());
    }
    let commands = Commands::default();
    let mut handler = if path == "reconcile" {
        recovered(home, store.clone())
    } else {
        let mut handler = Handler::new(0, store.clone(), web::options(home));
        if matches!(path, "worker" | "verify" | "auto") {
            handler.model_control = controller(store.clone(), path, &nested, commands.clone());
        }
        handler
    };
    if matches!(path, "worker" | "verify") {
        store.publish(&inventory(), false).unwrap();
        handler
            .model_control
            .request(&s("unload"), &s("target"), None, None)
            .unwrap();
        return status(&handler.model_control, &commands);
    }
    if path == "busy" {
        let repair = repair(home, store.clone());
        repair.request_fix("local").unwrap();
        handler.repair = Some(Arc::new(repair));
    }
    let handler = Arc::new(handler);
    let auto =
        matches!(path, "auto" | "busy").then(|| unloader(home, handler.clone(), path == "busy"));
    let mut data = if path == "reconcile" {
        observed()
    } else {
        inventory()
    };
    let mut history = None;
    if matches!(path, "auto" | "busy" | "offer" | "reconcile") {
        if depth <= 495 {
            data.set("x", nested);
        } else {
            history = Some(nesting(shape, depth - 2));
        }
    }
    let mut result = sampler::run(home, &store, &handler, data, history, auto.as_ref(), path);
    if let Some(auto) = auto {
        let state = auto.state();
        auto.close();
        result.extend(["blocked", "unloadsLastHour"].map(|k| get(&state, k).clone()));
        result.push(Array(
            array(get(&state, "recent"))
                .iter()
                .map(|r| Array(vec![get(r, "result").clone(), get(r, "message").clone()]))
                .collect(),
        ));
    }
    if path != "offer" {
        result.push(status(&handler.model_control, &commands));
    }
    Array(result)
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn background_depth() {
    let mut oracle = Oracle::new(concat!(
        include_str!("../snapshot_requests.pyfragment"),
        include_str!("../snapshot_background.pyfragment")
    ));
    let (mut rng, cases) = corpus(12);
    let paths = [
        ("worker", 496),
        ("verify", 496),
        ("direct", 496),
        ("inference", 496),
        ("overlay", 496),
        ("offer", 495),
        ("reconcile", 495),
        ("auto", 493),
        ("busy", 493),
    ];
    let mut checks = Vec::new();
    for (path, first) in paths {
        for depth in [4, first - 1, first, first + 1] {
            checks.push((path, depth, "mixed"));
        }
    }
    for _ in 0..cases {
        let (path, first) = paths[rng.below(paths.len())];
        checks.push((
            path,
            first - 3 + rng.below(5),
            rng.choice(&["list", "dict", "mixed"]),
        ));
    }
    for (index, (path, depth, shape)) in checks.into_iter().enumerate() {
        let nested = nesting(shape, depth);
        let trace = oracle.ask(&Array(vec![
            s(path),
            num(depth),
            inventory(),
            nested.clone(),
        ]));
        let [frames, outcome] = array(&trace) else {
            panic!("missing trace")
        };
        if depth == 4 {
            let prefix = "_bootstrap/_bootstrap_inner/run/";
            let sample = format!("{prefix}sample/");
            let caller = match path {
                "direct" => "<module>/request_fix/_request/".to_owned(),
                "worker" | "verify" => format!("{prefix}_work/"),
                "offer" => format!("{sample}offer/"),
                "reconcile" => format!("{sample}reconcile/"),
                "auto" => format!("{sample}tick/_tick/_attempt/<lambda>/request/"),
                "busy" => format!("{sample}tick/_tick/_busy/<lambda>/monitor_busy/read/"),
                _ => sample,
            };
            let expected = format!("{caller}read/_read_locked");
            let calls = array(frames).iter().filter(|f| text(f) == expected).count();
            assert_eq!(
                calls,
                if matches!(path, "worker" | "verify") {
                    2
                } else {
                    1
                },
                "{path} {frames:?}"
            );
        }
        let home = oracle.home.join(index.to_string());
        std::fs::create_dir(&home).unwrap();
        let actual = run(&home, path, depth, shape, nested);
        assert_eq!(&actual, outcome, "{path} {shape} {depth} {frames:?}");
    }
}

#[test]
// online_code_repair.py: def _work(self, operation_id, action)
fn startup_and_repair_worker_do_not_read() {
    let mut oracle = Oracle::new(concat!(
        include_str!("../snapshot_requests.pyfragment"),
        include_str!("../snapshot_background.pyfragment")
    ));
    let nested = nesting("mixed", 497);
    let trace = oracle.ask(&Array(vec![
        s("startup"),
        num(497),
        inventory(),
        nested.clone(),
    ]));
    let mut prior = inventory();
    prior.set("x", nested);
    let store = Arc::new(SnapshotStore::with_clock(|| 2.).with_retained_snapshot(prior));
    let mut options =
        online_code_repair::Options::scripted(&oracle.home, Arc::new(|_, _, _| unreachable!()));
    options.l2_open = true;
    let inner = OnlineCodeRepair::new(options);
    let owner = LiveRepair::with_store(inner.clone(), store);
    let initial = owner.read().unwrap();
    let accepted = owner.request_headless("off").unwrap();
    assert!(inner.join(4.));
    let result = Array(vec![initial, accepted, owner.read().unwrap()]);
    assert_eq!(trace, Array(vec![Array(vec![]), result]));
}

#[test]
// server.py: def do_GET(self)
fn repair_depth() {
    let mut oracle = Oracle::new(concat!(
        include_str!("../snapshot_requests.pyfragment"),
        include_str!("../snapshot_repair.pyfragment"),
        include_str!("../snapshot_probe.pyfragment")
    ));
    for depth in 490..=493 {
        let candidate = Value::object(vec![("sampledAt", num(2)), ("x", nesting("mixed", depth))]);
        let reply = oracle.ask(&Array(vec![candidate.clone()]));
        let store = Arc::new(SnapshotStore::with_clock(|| 2.));
        let mut options = web::options(&oracle.home);
        let repair = repair(&oracle.home, store.clone());
        store
            .publish(&Value::object(vec![("sampledAt", Float(2.))]), false)
            .unwrap();
        repair.request_fix("local").unwrap();
        options.repair = Some(Arc::new(repair));
        let handler = Handler::new(0, store.clone(), options);
        store.publish(&candidate, false).unwrap();
        let model = Value::object(vec![("action", s("observe")), ("modelId", s("m"))]);
        let requests = [
            ("/api/online-code-mode/repair", Null),
            ("/api/models/control", model),
        ];
        assert_eq!(array(&reply).len(), requests.len());
        for ((path, body), step) in requests.iter().zip(array(&reply)) {
            assert_eq!(
                web::dispatch(&handler, path, body),
                array(step)[0],
                "{depth} {step:?}"
            );
        }
    }
}
