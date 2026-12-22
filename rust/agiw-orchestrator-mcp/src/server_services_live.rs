use super::{fresh_route, projections, GuardFactory, LiveRuntime, ProbeFactory, Readers, Snapshot};
use crate::bundled_components::BundledComponents;
use crate::eci_job_host::{self, Host, Unavailable};
use crate::inference_collect::{Outcome, RateMemory};
use crate::json::Value;
use crate::live_feed_sources::{LiveFeedSources, Probes};
use crate::mem_guard_embed::{Guard, GuardProbes};
use crate::mem_guard_events::osascript_args;
use crate::mem_guard_notify::Notifier;
use crate::mem_guard_policy::load_config_file;
use crate::mem_guard_probes::LevelFile;
use crate::mem_guard_registry::Registry;
use crate::model_control;
use crate::online_code_repair::{self, OnlineCodeRepair};
use crate::process::{self, Output};
use crate::remote_machines::wall_time;
use crate::server::{
    self, handler, sample::Runtime, JobHost, Link, PeerFeed, Provider, Publisher, SampleContext,
    Services, SnapshotStore,
};
use crate::server_peer_live::{Addresses, LivePeerFeed};
use crate::server_repair_live::LiveRepair;
use crate::suite_monitor;
use crate::telemetry_live::TelemetryRoots;
use crate::telemetry_router_install::router_install_state;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub struct LiveServices {
    root: PathBuf,
    roots: TelemetryRoots,
    peer: LivePeerFeed,
    guard: OnceLock<Arc<Guard>>,
    snapshot: Snapshot,
    cancel: Box<dyn Fn() + Send + Sync>,
    stop: Box<dyn Fn(Duration) -> bool + Send + Sync>,
    pub probes: ProbeFactory,
    pub readers: Box<dyn Fn() -> Readers + Send + Sync>,
    pub guard_probes: GuardFactory,
    pub notifier: Notifier,
    pub repair_options: fn(&Path) -> online_code_repair::Options,
}

impl LiveServices {
    // server.py: def main()
    pub fn new(
        root: &Path,
        roots: TelemetryRoots,
        addresses: Addresses,
        snapshot: Snapshot,
        cancel: Box<dyn Fn() + Send + Sync>,
        stop: Box<dyn Fn(Duration) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            root: root.to_owned(),
            peer: LivePeerFeed::new(&roots.home, root, addresses),
            roots,
            guard: OnceLock::new(),
            snapshot,
            cancel,
            stop,
            probes: Probes::system,
            readers: Box::new(Readers::system),
            guard_probes: Arc::new(|| None),
            notifier: Arc::new(notify),
            repair_options: online_code_repair::Options::production,
        }
    }
}

// mem_guard_events.py: def __call__(self, title, body)
fn notify(title: &str, body: &str) -> Result<(), String> {
    let args = osascript_args(&Value::string(title), &Value::string(body));
    match process::run_interruptible(&args, Duration::from_secs(5), None) {
        Output::Exited { .. } => Ok(()),
        Output::NotStarted(error) => Err(error.to_string()),
        Output::TimedOut => Err("TimeoutExpired".into()),
        Output::Undecodable => Err("UnicodeDecodeError".into()),
    }
}

// server.py: def memory_guard(**options)
pub(super) fn guard(
    roots: &TelemetryRoots,
    probes: Option<Box<dyn GuardProbes>>,
    notifier: Notifier,
    level: Option<LevelFile>,
    watchdog: bool,
) -> Result<Arc<Guard>, &'static str> {
    let registry = Registry::new(
        roots.home.join(".local/state/agiw/mem-guard"),
        roots.uid,
        std::process::id().into(),
        wall_time,
    );
    let config = load_config_file(&roots.home.join(".config/agiw/mem-guard.json"), roots.uid)
        .map_err(|error| error.code())?;
    Guard::new(
        probes, registry, wall_time, config, level, notifier, watchdog,
    )
    .map(Arc::new)
    .map_err(|error| error.code())
}

impl PeerFeed for LiveServices {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(
        &self,
        publish: bool,
        lan: bool,
        config: Option<&Path>,
    ) -> model_control::Outcome<Value> {
        self.peer.link_options(publish, lan, config)
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, options: &Value, port: Option<u16>) -> model_control::Outcome<Publisher> {
        self.peer.publisher(options, port)
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> model_control::Outcome<String> {
        self.peer.hostname()
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        self.peer.default_state_dir()
    }

    // server.py: def provide()
    fn mac_presence(&self, snapshot: Option<Value>, name: &str) -> model_control::Outcome<Value> {
        self.peer.mac_presence(snapshot, name)
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, platform: &str, name: &str, provide: Provider) -> model_control::Outcome<Link> {
        self.peer.start(platform, name, provide)
    }
}

impl Services for LiveServices {
    // server.py: def main()
    fn options(&self, store: &Arc<SnapshotStore>, l2_open: bool) -> handler::Options {
        const HANDLER_FRAMES: usize = 11;
        let mut options = handler::Options::with_tuning_frames(&self.root, HANDLER_FRAMES);
        options.home = Some(self.roots.home.clone());
        options.l2_open = l2_open;
        if server::mac_online_code_controls_enabled() {
            let mut repair = (self.repair_options)(&self.root);
            repair.clock = Arc::new(wall_time);
            repair.l2_open = l2_open;
            options.repair = Some(Arc::new(LiveRepair::with_store(
                OnlineCodeRepair::new(repair),
                store.clone(),
            )));
        }
        let components = BundledComponents::with_defaults(&self.root);
        options.components = Some(Arc::new(move |check| {
            if check {
                components.request_check()
            } else {
                components.status()
            }
        }));
        let root = self.root.clone();
        options.suite =
            Arc::new(move |router| suite_monitor::cached_suite_in(&root, router).map(Some));
        options
    }

    // server.py: def open_check_jobs(path)
    fn open_host(&self, path: &Path) -> JobHost {
        const HANDLER_COPY_DEPTH: usize = 496;
        Self::open_host_at(path, HANDLER_COPY_DEPTH)
    }

    // server.py: def open_check_jobs(path)
    fn open_monitor_host(&self, path: &Path) -> JobHost {
        const THREAD_COPY_DEPTH: usize = 492;
        Self::open_host_at(path, THREAD_COPY_DEPTH)
    }

    // server.py: def memory_guard(**options)
    fn guard(&self, level: LevelFile) -> Result<(), &'static str> {
        let live = guard(
            &self.roots,
            (self.guard_probes)(),
            self.notifier.clone(),
            Some(level),
            true,
        )?;
        self.guard.set(live).map_err(|_| "RUNTIMEERROR")
    }

    // server.py: def shutdown(*_)
    fn close_guard(&self) {
        if let Some(guard) = self.guard.get() {
            guard.close(1.0);
        }
    }

    // server.py: def main()
    fn sampler(
        &self,
        context: SampleContext,
    ) -> impl FnOnce(&SnapshotStore) -> Outcome<()> + Send + 'static {
        let mut runtime = self.runtime(context);
        move |store| {
            server::sample(
                store,
                &mut runtime,
                None,
                server::sample::TICK,
                server::sample::FULL_INTERVAL,
            )
        }
    }

    // server.py: def fresh_route()
    fn route_read(&self) -> Outcome<Value> {
        fresh_route(&self.roots, self.probes)
    }

    // server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
    fn install_read(&self, root: &Path) -> Value {
        router_install_state(root, &self.roots.router_script, self.roots.uid)
    }

    // server.py: def shutdown(*_)
    fn cancel_probe(&self) {
        (self.cancel)();
    }

    // server.py: def main()
    fn stop_probe(&self, timeout: Duration) {
        (self.stop)(timeout);
    }
}

impl LiveServices {
    // server.py: def open_check_jobs(path)
    fn open_host_at(path: &Path, copy_depth: usize) -> JobHost {
        let mut host = eci_job_host::open_host(path, None)
            .unwrap_or_else(|_| Host::Unavailable(Unavailable::new(eci_job_host::ENGINE_FAILED)));
        if let Host::Available(routes) = &mut host {
            routes.copy_depth = copy_depth;
        }
        let host = Arc::new(host);
        let routes = host.clone();
        JobHost {
            available: host.engine().is_some(),
            routes: Arc::new(move |path, query| {
                routes
                    .routes(&Value::string(path), &Value::string(query))
                    .ok()
            }),
            close: Box::new(move || host.close()),
        }
    }

    // server.py: def main()
    pub fn runtime(&self, context: SampleContext) -> impl Runtime + Send + 'static {
        let server = context.server.upgrade();
        self.runtime_for(context, server.as_deref().map(|server| &**server))
    }

    // server.py: def sample(store, stop, feed=None, **kwargs)
    pub fn runtime_for(
        &self,
        context: SampleContext,
        handler: Option<&handler::Handler>,
    ) -> impl Runtime + Send + 'static {
        let (pipeline, mode) = projections(&self.roots, self.probes);
        LiveRuntime {
            roots: self.roots.clone(),
            context,
            controller: handler.map(handler::SampleController::from),
            snapshot: self.snapshot.clone(),
            readers: (self.readers)(),
            sources: LiveFeedSources::with_probes(
                self.roots.clone(),
                (self.probes)(&self.roots),
                pipeline,
                mode,
            ),
            guard: self.guard.get().cloned(),
            guard_probes: self.guard_probes.clone(),
            notifier: self.notifier.clone(),
            rates: RateMemory::new(),
        }
    }
}
