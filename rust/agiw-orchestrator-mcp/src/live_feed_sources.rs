use crate::inference_collect::{Outcome, ProbeError};
use crate::inference_stats::record;
use crate::json::Value;
use crate::live_feed::Sources;
use crate::telemetry_live::{
    system_run, CommandOutcome, CommandSpec, RouterRecordCache, TelemetryRoots,
};
use crate::telemetry_pair::{pair_snapshot, PairCache};
use crate::telemetry_records::{finite_number, TelemetryError};
use crate::telemetry_router_listed::{last_router_observation, LastRouterObservation};
use crate::telemetry_router_observation::{observe_router, ObservationContext};
use crate::telemetry_router_projection::mark_live_route;
use crate::telemetry_windows_headless::windows_headless;
use crate::telemetry_windows_jobs::{pid_alive, windows_jobs};
use crate::{activity, online_code_repair, pair_status, server};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Pipeline = Box<dyn FnMut(&Value, &Value) -> Outcome<(Value, Value)> + Send>;
pub type OnlineCodeMode = Box<dyn FnMut(&Value, &Value, &Value) -> Outcome<Value> + Send>;

/// A router overlay builds inventory from the cached observation, then samples
/// activity at the overlay time even if the wall clock has advanced.
pub trait OverlayActivity {
    // telemetry.py: def last_router_observation(max_age=5.0)
    fn last_router_observation(&self) -> Value;
    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn collect_overlay_activity(&mut self, now: &Value, evidence: &Value) -> Outcome<Value>;
}

pub struct Probes {
    pub monotonic: Box<dyn Fn() -> f64 + Send>,
    pub wall: Box<dyn Fn() -> f64 + Send>,
    pub alive: Box<dyn Fn(Option<i32>) -> bool + Send>,
    pub runner: Box<dyn FnMut(&CommandSpec) -> CommandOutcome + Send>,
    pub reader_blocked: Box<dyn FnMut(Duration) -> bool + Send>,
}

impl Probes {
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    pub(crate) fn system(roots: &TelemetryRoots) -> Self {
        let start = Instant::now();
        let home = roots.home.clone();
        let uid = roots.uid;
        Self {
            monotonic: Box::new(move || start.elapsed().as_secs_f64()),
            wall: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
            }),
            alive: Box::new(pid_alive),
            runner: Box::new(system_run),
            reader_blocked: Box::new(move |budget| {
                let count = online_code_repair::windows_worker_stuck_readers_at(&home, uid, budget);
                crate::telemetry_windows_worker_live::reader_blocked(count)
            }),
        }
    }

    // telemetry.py: def _router_openers(root)
    fn guarded_command(&mut self, request: &CommandSpec) -> CommandOutcome {
        if request
            .arguments
            .first()
            .is_some_and(|program| program.ends_with("/lsof"))
        {
            let start = Instant::now();
            if (self.reader_blocked)(request.timeout) {
                return CommandOutcome::NotStarted(TelemetryError("BLOCKINGIOERROR"));
            }
            let mut lookup = request.clone();
            lookup.timeout = request.timeout.saturating_sub(start.elapsed());
            if lookup.timeout.is_zero() {
                return CommandOutcome::TimedOut;
            }
            return (self.runner)(&lookup);
        }
        (self.runner)(request)
    }
}

pub struct LiveFeedSources {
    roots: TelemetryRoots,
    probes: Probes,
    pair: PairCache,
    records: RouterRecordCache,
    last: LastRouterObservation,
    pipeline: Pipeline,
    online_code_mode: OnlineCodeMode,
}

impl LiveFeedSources {
    // live_feed.py: def __init__(self, paths=_paths)
    pub fn new(
        roots: TelemetryRoots,
        pipeline: Pipeline,
        online_code_mode: OnlineCodeMode,
    ) -> Self {
        let probes = Probes::system(&roots);
        Self::with_probes(roots, probes, pipeline, online_code_mode)
    }

    // live_feed.py: def __init__(self, paths=_paths)
    pub fn with_probes(
        roots: TelemetryRoots,
        probes: Probes,
        pipeline: Pipeline,
        online_code_mode: OnlineCodeMode,
    ) -> Self {
        Self {
            roots,
            probes,
            pair: PairCache::new(),
            records: RouterRecordCache::default(),
            last: LastRouterObservation::new(),
            pipeline,
            online_code_mode,
        }
    }

    // telemetry.py: def last_router_observation(max_age=5.0)
    pub fn last_router_observation(&self) -> Value {
        last_router_observation(&self.last, (self.probes.wall)(), 5.0).unwrap_or(Value::Null)
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn activity_at(&self, sampled: f64, evidence: &Value) -> Value {
        activity::collect_activity_with_observation(&self.roots.home, sampled, evidence, || {
            self.last_router_observation()
        })
    }
}

impl OverlayActivity for LiveFeedSources {
    // telemetry.py: def last_router_observation(max_age=5.0)
    fn last_router_observation(&self) -> Value {
        LiveFeedSources::last_router_observation(self)
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn collect_overlay_activity(&mut self, now: &Value, evidence: &Value) -> Outcome<Value> {
        Ok(self.activity_at(seconds(now)?, evidence))
    }
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
pub(crate) fn seconds(now: &Value) -> Outcome<f64> {
    finite_number(now, f64::MIN, f64::MAX).ok_or_else(|| ProbeError {
        code: "VALUEERROR",
        message: "expected a finite sample timestamp".into(),
    })
}

type Runner<'a> = &'a mut dyn FnMut(&CommandSpec) -> CommandOutcome;

// telemetry.py: def _router_observation(now)
pub(crate) fn with_router<T>(
    roots: &TelemetryRoots,
    probes: &mut Probes,
    cache: &mut RouterRecordCache,
    last: &LastRouterObservation,
    run: impl FnOnce(&mut ObservationContext<'_, Runner<'_>, std::path::Path>) -> Outcome<T>,
) -> Outcome<T> {
    let root = &roots.router_root;
    let mut runner: Runner<'_> = &mut |request| probes.guarded_command(request);
    run(&mut ObservationContext {
        runner: &mut runner,
        root,
        router_script: &roots.router_script,
        uid: roots.uid,
        active_path: &root.join("active.json"),
        reader_blocked: false,
        monitor_holds: server::monitor_holds_router_owner()
            || online_code_repair::monitor_holds_router_owner(),
        cache,
        sleeper: &mut |delay| {
            if let Ok(duration) = Duration::try_from_secs_f64(delay) {
                std::thread::sleep(duration);
            }
        },
        last,
    })
}

impl Sources for LiveFeedSources {
    // telemetry.py: def _pair_snapshot(now=None, *, refresh=True)
    fn pair_snapshot(&mut self, now: &Value, refresh: bool) -> Outcome<Option<Value>> {
        let root = self
            .roots
            .home
            .join("Library/Application Support/Nvidia Corporation/Personal AI Router");
        Ok(pair_snapshot(
            &self.pair,
            (self.probes.monotonic)(),
            Some(seconds(now)?),
            refresh,
            &move || pair_status::read_pair_files(Some(&root)),
            &|now, readings| pair_status::read_pair_status(None, now, Some(readings)),
        ))
    }

    // pair_status.py: def source_row(status)
    fn pair_source(&mut self, pair: &Value) -> Outcome<Option<Value>> {
        pair_status::source_row(pair)
            .map(Some)
            .map_err(|e| ProbeError {
                code: e.code,
                message: e.message.into(),
            })
    }

    // telemetry.py: def _windows_jobs(now)
    fn windows_jobs(&mut self, now: &Value) -> Outcome<(Value, Value)> {
        Ok(windows_jobs(
            &self
                .roots
                .home
                .join(".local/state/chami-dispatch/jobs.jsonl"),
            self.roots.uid,
            seconds(now)?,
            &self.probes.alive,
        )?)
    }

    // telemetry.py: def _windows_headless(now)
    fn windows_headless(&mut self, now: &Value) -> Outcome<Value> {
        Ok(windows_headless(
            &self
                .roots
                .home
                .join(".local/state/codemode-online/mode.json"),
            self.roots.uid,
            seconds(now)?,
        ))
    }

    // telemetry.py: def observe_router(now)
    fn observe_router(&mut self, now: &Value) -> Outcome<Value> {
        let now = seconds(now)?;
        with_router(
            &self.roots,
            &mut self.probes,
            &mut self.records,
            &self.last,
            |context| Ok(observe_router(context, now)),
        )
    }

    // telemetry.py: def _pipeline(now, router=None)
    fn pipeline(&mut self, now: &Value, router: &Value) -> Outcome<(Value, Value)> {
        (self.pipeline)(now, router)
    }

    // telemetry.py: def _online_code_mode(now, observed_at, router=None)
    fn online_code_mode(
        &mut self,
        now: &Value,
        observed: &Value,
        router: &Value,
    ) -> Outcome<Value> {
        (self.online_code_mode)(now, observed, router)
    }

    // telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
    fn mark_live_route(
        &mut self,
        pipeline: &mut Value,
        source: &mut Value,
        mode: &mut Value,
    ) -> Outcome<()> {
        record(mode)?;
        record(pipeline)?;
        record(source)?;
        mark_live_route(pipeline, source, mode).map_err(|e| ProbeError {
            code: e.code,
            message: e.message.into(),
        })
    }

    // activity.py: def collect_activity(now=None, *, current_evidence=None)
    fn collect_activity(&mut self, evidence: Option<&Value>) -> Outcome<Value> {
        Ok(self.activity_at((self.probes.wall)(), evidence.unwrap_or(&Value::Null)))
    }
}
