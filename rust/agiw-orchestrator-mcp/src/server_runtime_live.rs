#[path = "server_services_live.rs"]
mod services;
pub use services::LiveServices;

use crate::client_models::{self, ClientRows};
use crate::inference_collect::{self, Collector, Outcome, ProbeError, RateMemory, Reply, Requests};
use crate::inference_stats::{record, records, required};
use crate::json::{PyStr, Value};
use crate::live_feed::Sources;
use crate::live_feed_sources::{
    seconds, with_router, LiveFeedSources, OnlineCodeMode, Pipeline, Probes,
};
use crate::mem_guard_embed::{Guard, GuardProbes};
use crate::remote_machines::{self, wall_time, BackgroundProbes};
use crate::server::{sample::Runtime, SampleContext, SnapshotStore};
use crate::telemetry_live::TelemetryRoots;
use crate::telemetry_online_code_mode::online_code_mode;
use crate::telemetry_pipeline::pipeline;
use crate::telemetry_router_listed::LastRouterObservation;
use crate::telemetry_router_observation::router_observation;
use crate::telemetry_router_projection::ProjectionError;
use crate::{gpu_probe, pc_tunnel, server};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Snapshot = Arc<dyn Fn(&mut LiveFeedSources) -> Outcome<Value> + Send + Sync>;
type Fetch = Box<dyn Fn(&PyStr, f64) -> Outcome<Reply> + Send + Sync>;
type Wait = Box<dyn FnMut(&AtomicBool, f64) + Send>;
type Pair = Box<dyn FnMut() -> Outcome<(Value, Value)> + Send>;
type ProbeFactory = fn(&TelemetryRoots) -> Probes;
type GuardFactory = Arc<dyn Fn() -> Option<Box<dyn GuardProbes>> + Send + Sync>;

pub struct Readers {
    pub wall: fn() -> f64,
    pub monotonic: Box<dyn Fn() -> f64 + Send>,
    pub wait: Wait,
    pub gpu: Pair,
    pub config: Box<dyn FnMut() -> Outcome<Value> + Send>,
    pub tunnels: Pair,
    pub clients: Box<dyn FnMut(f64) -> Outcome<ClientRows> + Send>,
    pub fetch: Fetch,
    pub remote: Outcome<BackgroundProbes>,
    pub veritas_url: Option<String>,
}

// server.py: def sample(store, stop, feed=None, ...)
fn wait(stop: &AtomicBool, seconds: f64) {
    let Ok(duration) = Duration::try_from_secs_f64(seconds) else {
        return;
    };
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let Some(left) = duration.checked_sub(start.elapsed()) else {
            break;
        };
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
fn fetch(url: &PyStr, timeout: f64) -> Outcome<Reply> {
    let url = url.as_str().ok_or_else(|| ProbeError::new("invalid_url"))?;
    let (code, body, elapsed) = inference_collect::loopback_get(url, timeout, 1024 * 1024, false)?;
    Ok((
        Value::integer(code.into()),
        Value::string(body),
        Value::Float(elapsed),
    ))
}

impl Readers {
    // server.py: def sample(store, stop, feed=None, ...)
    pub fn system() -> Self {
        let start = Instant::now();
        Self {
            wall: wall_time,
            monotonic: Box::new(move || start.elapsed().as_secs_f64()),
            wait: Box::new(wait),
            gpu: Box::new(|| {
                let (reading, source) = gpu_probe::mac_gpu();
                Ok((reading.unwrap_or(Value::Null), source))
            }),
            config: Box::new(|| Ok(remote_machines::load_config(None, None))),
            tunnels: Box::new(|| {
                Ok(pc_tunnel::targets(
                    &pc_tunnel::load_config(None, None),
                    |port| pc_tunnel::port_accepts(port, Duration::from_millis(200)),
                ))
            }),
            clients: Box::new(|now| {
                Ok(client_models::collect_clients(
                    Some(now),
                    None,
                    None,
                    None,
                    false,
                ))
            }),
            fetch: Box::new(fetch),
            remote: BackgroundProbes::new(remote_machines::PROBE_INTERVAL),
            veritas_url: None,
        }
    }
}

// telemetry.py: def _pipeline(now, router=None)
fn projection(error: ProjectionError) -> ProbeError {
    ProbeError {
        code: error.code,
        message: error.message.into(),
    }
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn projections(roots: &TelemetryRoots, probes: ProbeFactory) -> (Pipeline, OnlineCodeMode) {
    let first = roots.clone();
    let second = roots.clone();
    (
        Box::new(move |now, router| {
            with_router(
                &first,
                &mut probes(&first),
                &mut Default::default(),
                &LastRouterObservation::new(),
                |context| {
                    pipeline(context, &first.home, seconds(now)?, Some(router)).map_err(projection)
                },
            )
        }),
        Box::new(move |now, observed, router| {
            let stamp = observed.as_str().ok_or_else(|| ProbeError {
                code: "TYPEERROR",
                message: "expected ISO timestamp".into(),
            })?;
            with_router(
                &second,
                &mut probes(&second),
                &mut Default::default(),
                &LastRouterObservation::new(),
                |context| {
                    online_code_mode(context, &second.home, seconds(now)?, stamp, Some(router))
                        .map_err(projection)
                },
            )
        }),
    )
}

// server.py: def fresh_route()
fn fresh_route(roots: &TelemetryRoots, probes: ProbeFactory) -> Outcome<Value> {
    let mut live = probes(roots);
    let now = (live.wall)();
    let (mut pipeline, mut mode) = projections(roots, probes);
    server::fresh_route(
        now,
        |at| {
            with_router(
                roots,
                &mut live,
                &mut Default::default(),
                &LastRouterObservation::new(),
                |context| {
                    router_observation(context, at).map_err(|e| ProbeError {
                        code: e.0,
                        message: e.0.into(),
                    })
                },
            )
        },
        |at, router| pipeline(&Value::Float(at), router),
        |at, observed, router| mode(&Value::Float(at), observed, router),
    )
}

pub struct LiveRuntime {
    roots: TelemetryRoots,
    context: SampleContext,
    snapshot: Snapshot,
    readers: Readers,
    sources: LiveFeedSources,
    guard: Option<Arc<Guard>>,
    guard_probes: GuardFactory,
    notifier: crate::mem_guard_notify::Notifier,
    rates: RateMemory,
}

// server.py: def sample(store, stop, feed=None, ...)
fn validate_sources(rows: &[Value]) -> Outcome<()> {
    for row in rows {
        if required(row, "id")?.as_pystr().is_none() {
            return Err(ProbeError {
                code: "TYPEERROR",
                message: "invalid source id".into(),
            });
        }
    }
    Ok(())
}

impl Runtime for LiveRuntime {
    // server.py: def sample(store, stop, feed=None, ...)
    fn home(&self) -> &Path {
        &self.roots.home
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn is_set(&self) -> bool {
        self.context.stop.load(Ordering::Acquire)
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn wait(&mut self, seconds: f64) {
        (self.readers.wait)(&self.context.stop, seconds);
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn monotonic(&self) -> f64 {
        (self.readers.monotonic)()
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn time(&self) -> f64 {
        (self.readers.wall)()
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn sources(&mut self) -> &mut impl Sources {
        &mut self.sources
    }

    // telemetry.py: def collect_snapshot()
    fn collect_snapshot(&mut self) -> Outcome<Value> {
        let data = (self.snapshot)(&mut self.sources)?;
        seconds(required(&data, "sampledAt")?)?;
        if let Some(machines) = data.get("machines") {
            records(machines)?;
        }
        if let Some(rows) = data.get("models") {
            for row in records(rows)? {
                record(row)?;
            }
        }
        validate_sources(records(required(&data, "sources")?)?)?;
        Ok(data)
    }

    // gpu_probe.py: def mac_gpu()
    fn mac_gpu(&mut self) -> Outcome<(Value, Value)> {
        let (gpu, source) = (self.readers.gpu)()?;
        validate_sources(std::slice::from_ref(&source))?;
        Ok((gpu, source))
    }

    // server.py: def memory_guard(**options)
    fn ensure_guard(&mut self, watchdog: bool) {
        if self.guard.is_none() {
            self.guard = server::memory_guard(
                || {
                    services::guard(
                        &self.roots,
                        (self.guard_probes)(),
                        self.notifier.clone(),
                        None,
                        watchdog,
                    )
                },
                server::stderr_diagnostic,
            );
        }
    }

    // server.py: def memory_sample(guard, data)
    fn guard_sample(
        &mut self,
        gpu: &Value,
        models: Option<&[Value]>,
        pair: Option<&Value>,
        live: bool,
    ) -> Option<(Value, Value)> {
        Some(
            self.guard
                .as_ref()?
                .sample((gpu != &Value::Null).then_some(gpu), models, pair, live),
        )
    }

    // remote_machines.py: def load_config(path=None, environ=None)
    fn remote_config(&mut self) -> Outcome<Value> {
        (self.readers.config)()
    }

    // remote_machines.py: def replaces_legacy_pc(config)
    fn replaces_legacy_pc(&mut self, config: &Value) -> Outcome<bool> {
        remote_machines::replaces_legacy_pc(config)
    }

    // pc_tunnel.py: def targets(config, accepts)
    fn tunnel_targets(&mut self) -> Outcome<(Value, Value)> {
        (self.readers.tunnels)()
    }

    // inference_collect.py: def attach(snapshot, host, *, previous=None, **kwargs)
    fn attach(&mut self, data: &mut Value, previous: &Value, options: &Value) -> Outcome<()> {
        let collector = Collector {
            requests: Requests::Timed(&self.readers.fetch),
            rates: Some(&self.rates),
            lanes: inference_collect::PC_LANES,
            remote: Some(self.readers.remote.as_ref().map_err(Clone::clone)?),
            clock: self.readers.wall,
        };
        record(options)?;
        let mut options = options.clone();
        if let Some(url) = &self.readers.veritas_url {
            options.set("veritas_url", Value::string(url));
        }
        inference_collect::attach(data, "mac", previous, &options, &collector).map(drop)
    }

    // telemetry.py: def last_router_observation(max_age=5.0)
    fn last_router_observation(&self) -> Value {
        self.sources.last_router_observation()
    }

    // client_models.py: def collect_clients(now=None, **kwargs)
    fn collect_clients(&mut self) -> Outcome<ClientRows> {
        let now = self.time();
        let rows = (self.readers.clients)(now)?;
        validate_sources(&rows.1)?;
        Ok(rows)
    }

    // auto_unload.py: def state(self)
    fn auto_unload_state(&mut self) -> Outcome<Option<Value>> {
        Ok(self.context.auto.as_ref().map(|auto| auto.state()))
    }

    // peer_feed.py: def sources(self)
    fn presence_sources(&mut self) -> Outcome<Vec<Value>> {
        let Some(publisher) = &self.context.publisher else {
            return Ok(Vec::new());
        };
        let rows = publisher.sources()?;
        validate_sources(&rows)?;
        Ok(rows)
    }

    // model_control.py: def read(self)
    fn model_state(&mut self) -> Outcome<Value> {
        Ok(self
            .context
            .server
            .upgrade()
            .map_or(Value::Null, |server| server.model_control.read()))
    }

    // model_control.py: def reconcile(self, operation_id)
    fn reconcile(&mut self, operation: &Value) -> Outcome<()> {
        let server = self.context.server.upgrade().ok_or_else(|| ProbeError {
            code: "CONTROLERROR",
            message: "model controller unavailable".into(),
        })?;
        server
            .model_control
            .reconcile(operation)
            .map(drop)
            .map_err(|error| ProbeError {
                code: if error.class == "ControlError" {
                    "CONTROLERROR"
                } else {
                    error.class
                },
                message: error.message,
            })
    }

    // peer_feed.py: def offer(self, read_snapshot)
    fn offer(&mut self, store: &SnapshotStore) -> Outcome<()> {
        self.context
            .publisher
            .as_ref()
            .map_or(Ok(()), |publisher| publisher.offer(store))
    }

    // auto_unload.py: def tick(self, snapshot)
    fn tick(&mut self, data: &Value) -> Outcome<()> {
        if let Some(auto) = &self.context.auto {
            auto.tick(data);
        }
        Ok(())
    }
}
