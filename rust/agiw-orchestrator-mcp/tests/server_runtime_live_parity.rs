pub mod suite_oracle;

use agiw_orchestrator_mcp::auto_unload::{self, AutoUnloader};
use agiw_orchestrator_mcp::client_models;
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::inference_collect::{iso, Outcome, ProbeError};
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::live_feed::{LiveFeed, Sources};
use agiw_orchestrator_mcp::live_feed_sources::{LiveFeedSources, Probes};
use agiw_orchestrator_mcp::mem_guard_common::Error;
use agiw_orchestrator_mcp::mem_guard_embed::GuardProbes;
use agiw_orchestrator_mcp::mem_guard_probes::LevelFile;
use agiw_orchestrator_mcp::model_control;
use agiw_orchestrator_mcp::online_code_repair;
use agiw_orchestrator_mcp::pc_tunnel;
use agiw_orchestrator_mcp::peer_feed::{PresencePublisher, PublisherOptions};
use agiw_orchestrator_mcp::remote_machines::BackgroundProbes;
use agiw_orchestrator_mcp::server::{
    handler::MonitorServer, sample, sample::Runtime, Presence, SampleContext, Services,
    SnapshotStore,
};
use agiw_orchestrator_mcp::server_peer_live::LivePresence;
use agiw_orchestrator_mcp::server_runtime_live::{LiveServices, Readers};
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, TelemetryRoots};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, Weak,
};
use std::time::Duration;
use suite_oracle::{corpus, Oracle};

const ORACLE: &str = include_str!("server_runtime_live.pyfragment");
const NOW: f64 = 1_700_000_000.125;

#[derive(Clone)]
struct Plan {
    stages: Arc<Vec<&'static str>>,
    step: Arc<AtomicUsize>,
    allocated: usize,
}

impl Plan {
    // server.py: def sample(store, stop, feed=None, ...)
    fn new(stages: Vec<&'static str>, allocated: usize) -> Self {
        Self {
            stages: Arc::new(stages),
            step: Arc::default(),
            allocated,
        }
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn index(&self) -> usize {
        self.step.load(Ordering::SeqCst)
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn check(&self, stage: &str) -> Outcome<()> {
        if self.stages.get(self.index()) == Some(&stage) {
            return Err(ProbeError {
                code: "VALUEERROR",
                message: "fixture".into(),
            });
        }
        Ok(())
    }

    // telemetry.py: def collect_snapshot()
    fn snapshot(&self, sources: &mut LiveFeedSources) -> Outcome<Value> {
        self.check("snapshot")?;
        if self.stages.get(self.index()) == Some(&"malformed") {
            return Ok(Null);
        }
        let now = Float(NOW);
        let sampled = Float(NOW - (self.stages.len() - self.index()) as f64 * 0.125);
        let observed = iso(&sampled)?;
        let router = sources.observe_router(&now)?;
        let (mut pipeline, mut source) = sources.pipeline(&now, &router)?;
        let mut mode = sources.online_code_mode(&sampled, &observed, &router)?;
        sources.mark_live_route(&mut pipeline, &mut source, &mut mode)?;
        if self.stages.get(self.index()) == Some(&"pipeline_row") {
            pipeline.set("pipelines", Array(vec![Null]));
        }
        let mut data = Value::object(vec![
            ("sampledAt", sampled),
            ("observedAt", observed),
            ("models", Array(vec![])),
            ("sources", Array(vec![source])),
            ("pipeline", pipeline),
            ("onlineCodeMode", mode),
        ]);
        if self.stages.get(self.index()) == Some(&"machine_row") {
            data.set("machines", Array(vec![Null]));
        }
        Ok(data)
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn readers(
        &self,
        home: &Path,
        store: Arc<SnapshotStore>,
        seen: Arc<Mutex<Vec<Value>>>,
    ) -> Readers {
        let (clock, waiting, gpu, remote, clients) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        let paths = ["claude", "codex", "opencode", "cursor"]
            .into_iter()
            .map(|name| (name.into(), home.join(name)))
            .collect();
        Readers {
            wall: || NOW,
            monotonic: Box::new(move || clock.index() as f64),
            wait: Box::new(move |stop, delay| {
                seen.lock().unwrap().push(Array(vec![
                    Float(delay),
                    store.latest().expect("latest").unwrap_or(Null),
                    store.diagnostics(),
                    store.read().expect("read").unwrap_or(Null),
                ]));
                if waiting.step.fetch_add(1, Ordering::SeqCst) + 1 >= waiting.stages.len() {
                    stop.store(true, Ordering::Release);
                }
            }),
            gpu: Box::new(move || {
                gpu.check("gpu")?;
                Ok((
                    Value::object(vec![
                        ("allocatedBytes", num(gpu.allocated)),
                        ("unifiedMemoryCeilingBytes", num(1 << 33)),
                    ]),
                    Value::object(vec![
                        ("id", s("mac-gpu")),
                        ("state", s("live")),
                        ("ageSeconds", Float(0.)),
                    ]),
                ))
            }),
            config: Box::new(move || {
                remote.check("remote")?;
                Ok(Null)
            }),
            tunnels: Box::new(|| Ok(pc_tunnel::targets(&pc_tunnel::blank(), |_| false))),
            clients: Box::new(move |now| {
                clients.check("clients")?;
                Ok(client_models::collect_clients(
                    Some(now),
                    Some(&paths),
                    None,
                    None,
                    false,
                ))
            }),
            fetch: Box::new(|_, _| Err(ProbeError::new("unavailable"))),
            remote: BackgroundProbes::with_fetch(
                3.,
                |_, _| Err(ProbeError::new("unavailable")),
                || NOW,
            ),
            veritas_url: Some(String::new()),
        }
    }
}

struct Publisher {
    plan: Plan,
    inner: LivePresence,
    offered: Arc<Mutex<Vec<Value>>>,
}

impl Presence for Publisher {
    // peer_feed.py: def sources(self)
    fn sources(&self) -> Outcome<Vec<Value>> {
        self.plan.check("presence")?;
        self.inner.sources()
    }

    // peer_feed.py: def offer(self, read_snapshot)
    fn offer(&self, store: &SnapshotStore) -> Outcome<()> {
        let sequence = store.read()?.and_then(|row| row.get("sequence").cloned());
        self.offered.lock().unwrap().push(sequence.unwrap_or(Null));
        self.plan.check("offer")?;
        self.inner.offer(store)
    }

    // peer_feed.py: def link_failed(self, exc)
    fn link_failed(&self, error: &model_control::ControlError) -> model_control::Outcome<()> {
        self.inner.link_failed(error)
    }

    // peer_feed.py: def close(self)
    fn close(&self) {
        self.inner.close();
    }
}

struct Memory(Arc<Mutex<Vec<Value>>>);

impl GuardProbes for Memory {
    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu: Option<&Value>) -> Result<Value, Error> {
        self.0.lock().unwrap().push(gpu.cloned().unwrap_or(Null));
        Ok(Value::object(vec![
            ("pressure", num(1)),
            ("gpuAllocBytes", gpu.cloned().unwrap_or(Null)),
            ("sampledAt", Float(NOW)),
            ("levelSource", s("sysctl")),
        ]))
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, _: Option<&[Value]>, _: Option<&Value>) -> Result<Vec<Value>, Error> {
        Ok(Vec::new())
    }
}

// server.py: def main()
fn services(home: &Path, plan: Plan, shutdown: Arc<AtomicUsize>) -> LiveServices {
    let roots = TelemetryRoots {
        home: home.into(),
        current_dir: home.into(),
        default_search_path: home.into(),
        router_root: home.join(".local/state/codemode-router"),
        router_script: home.join(".codex/skills/local-llm-orchestrator/scripts/pipeline_router.py"),
        system_applications: home.join("Applications"),
        uid: home.metadata().unwrap().uid(),
    };
    let signal = shutdown.clone();
    let mut services = LiveServices::new(
        home,
        roots,
        Box::new(|| Ok(Vec::new())),
        Arc::new(move |sources| plan.snapshot(sources)),
        Box::new(move || signal.store(1, Ordering::SeqCst)),
        Box::new(move |timeout| {
            assert_eq!(timeout, Duration::from_millis(450));
            assert_eq!(shutdown.swap(2, Ordering::SeqCst), 1);
            true
        }),
    );
    services.probes = |_| Probes {
        wall: Box::new(|| NOW),
        monotonic: Box::new(|| 0.),
        alive: Box::new(|_| false),
        runner: Box::new(|_| CommandOutcome::TimedOut),
        reader_blocked: Box::new(|| true),
    };
    services.notifier = Arc::new(|_, _| Err("disabled".into()));
    services.repair_options = |root| {
        online_code_repair::Options::scripted(
            root,
            Arc::new(|_, _, _| Err(online_code_repair::Error::new("OSERROR", "fixture"))),
        )
    };
    services
}

// server.py: def sample(store, stop, feed=None, ...)
fn run(home: &Path, plan: Plan, watchdog: bool) -> Value {
    let store = Arc::new(SnapshotStore::with_clock(|| NOW));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut services = services(home, plan.clone(), Arc::default());
    let readings = Arc::new(Mutex::new(Vec::new()));
    let log = readings.clone();
    services.guard_probes = Arc::new(move || Some(Box::new(Memory(log.clone()))));
    let (clock, samples, trace, root) =
        (plan.clone(), store.clone(), seen.clone(), home.to_owned());
    services.readers = Box::new(move || clock.readers(&root, samples.clone(), trace.clone()));
    if watchdog {
        let level = LevelFile::new(
            home.join(".local/state/agiw/mem-guard/level.json"),
            5.,
            || NOW,
            home.metadata().unwrap().uid(),
        );
        services.guard(level).unwrap();
    }
    let mut options = PublisherOptions::new("");
    options.enabled = false;
    options.share_root = home.to_owned();
    options.config_source = Some(Value::object(vec![("id", s("fixture"))]));
    let presence = PresencePublisher::with_callbacks(options, || NOW, |_, _| Ok(()));
    let offered = Arc::new(Mutex::new(Vec::new()));
    let publisher = Arc::new(Publisher {
        inner: LivePresence::new(presence),
        plan: plan.clone(),
        offered: offered.clone(),
    });
    let clock = plan.clone();
    let mut settings = auto_unload::Options::new(home, |_| {
        Err(auto_unload::CallbackError::Exception("fixture".into()))
    });
    settings.clock = Box::new(move || Ok(clock.index() as f64));
    settings.now = Box::new(|| Ok(NOW));
    let auto = Arc::new(AutoUnloader::new(settings));
    let mut runtime = services.runtime(SampleContext {
        stop: Arc::default(),
        server: Weak::new(),
        auto: Some(auto.clone()),
        publisher: Some(publisher.clone()),
    });
    let mut feed = LiveFeed::new(|| {
        plan.check("feed")?;
        Ok(vec![(
            "router".into(),
            vec![home.join("absent"); plan.index() + 1],
        )])
    });
    sample(&store, &mut runtime, Some(&mut feed), 0.15, 2.).expect("sample");
    let state = auto.state();
    auto.close();
    publisher.close();
    services.close_guard();
    services.close_guard();
    let rows = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(rows.len(), plan.stages.len());
    let memory = std::mem::take(&mut *readings.lock().unwrap());
    let offers = std::mem::take(&mut *offered.lock().unwrap());
    Array(vec![Array(rows), state, Array(memory), Array(offers)])
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn malformed_rows_recover() {
    let mut oracle = Oracle::new(ORACLE);
    let stages = vec!["", "", "machine_row", "", "pipeline_row", "", ""];
    let case = Array(vec![
        Array(stages.iter().copied().map(s).collect()),
        num(0),
        Bool(false),
    ]);
    let expected = oracle.ask(&case);
    let actual = run(&oracle.home, Plan::new(stages, 0), false);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected, json::DUMPS_COMPACT_SORTED)
    );
}

#[test]
// server.py: def sample(store, stop, feed=None, ...)
fn full_samples_overlays_and_recovery() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, n) = corpus(12);
    let failures = [
        "snapshot",
        "gpu",
        "remote",
        "clients",
        "presence",
        "offer",
        "feed",
        "malformed",
        "",
    ];
    for index in 0..failures.len() + n {
        let failure = failures
            .get(index)
            .copied()
            .unwrap_or_else(|| *rng.choice(&failures));
        let first = if index >= failures.len() {
            *rng.choice(&failures)
        } else {
            ""
        };
        let stages = vec![first, "", failure, "feed", "clients", "", "", ""];
        let allocated = rng.below(1 << 33);
        let watchdog = index % 2 == 0;
        let case = Array(vec![
            Array(stages.iter().copied().map(s).collect()),
            num(allocated),
            Bool(watchdog),
        ]);
        let expected = oracle.ask(&case);
        assert_eq!(
            json::dumps(
                &run(&oracle.home, Plan::new(stages, allocated), watchdog),
                json::DUMPS_COMPACT_SORTED
            ),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
            "case {case:?}"
        );
    }
}

// server.py: def open_check_jobs(path)
fn host(services: &LiveServices, path: &Path) -> Value {
    let host = services.open_host(path);
    let route = |path, query| {
        let (code, body) = (host.routes)(path, query).unwrap();
        Array(vec![num(code.into()), body])
    };
    let result = Array(vec![
        Bool(host.available),
        route("/api/eci-jobs", ""),
        route("/api/eci-jobs/preview", "bad"),
    ]);
    (host.close)();
    result
}

#[test]
// server.py: def main()
fn offline_services() {
    let mut oracle = Oracle::new(ORACLE);
    let home = &oracle.home;
    let path = |name| s(home.join(name).to_str().unwrap());
    let config = Value::object(vec![
        ("state_dir", path("state")),
        ("dataset_dir", path("dataset")),
        (
            "sample_sets",
            Value::object(vec![("one", Array(vec![path("fixture")]))]),
        ),
        ("allowed_targets", Array(vec![])),
        ("max_wall_budget_s", s("10")),
        ("default_wall_budget_s", s("1")),
    ]);
    fs::write(home.join("jobs"), json::dumps(&config, json::DUMPS_COMPACT)).unwrap();
    fs::write(home.join("broken"), "[]").unwrap();
    let expected = oracle.ask(&s("services"));
    let home = &oracle.home;
    let shutdown = Arc::new(AtomicUsize::new(0));
    let mut services = services(home, Plan::new(vec![""], 0), shutdown.clone());
    services.readers = Box::new(|| Readers {
        wall: || -0.125,
        ..Readers::system()
    });
    let store = Arc::new(SnapshotStore::with_clock(|| NOW));
    let mut options = services.options(&store, true);
    let flags = Array(vec![
        Bool(options.l2_open),
        Bool(options.repair.is_some()),
        Bool(options.components.is_some()),
    ]);
    options.jev = Some(Arc::new(|_| Null));
    let monitor = MonitorServer::new(0, store, options).unwrap();
    let mut runtime = services.runtime(SampleContext {
        stop: Arc::new(AtomicBool::new(true)),
        server: Arc::downgrade(&monitor),
        auto: None,
        publisher: None,
    });
    assert_eq!(runtime.time(), -0.125);
    assert!(runtime.is_set());
    runtime.wait(0.02);
    let state = runtime.model_state().unwrap();
    let refusal = runtime.reconcile(&s("")).unwrap_err();
    let hosts = ["missing", "broken", "jobs"].map(|name| host(&services, &home.join(name)));
    let route = services.route_read().unwrap();
    let install = services.install_read(&home.join(".local/state/codemode-router"));
    services.cancel_probe();
    let cancelled = shutdown.load(Ordering::SeqCst) == 1;
    services.stop_probe(Duration::from_millis(450));
    assert_eq!(
        Array(vec![
            flags,
            state,
            s(refusal.code),
            Array(hosts.into()),
            route,
            install,
            Bool(cancelled),
            Bool(shutdown.load(Ordering::SeqCst) == 2)
        ]),
        expected
    );
}
