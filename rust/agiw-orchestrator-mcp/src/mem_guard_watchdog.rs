use crate::json::{PyStr, Value};
use crate::mem_guard::list;
use crate::mem_guard_common::{number, py_unicode};
use crate::mem_guard_consumers::{describe_consumer, suggestions};
use crate::mem_guard_policy::{cfg, classify_with_config, setting};
use crate::mem_guard_registry::{valid_pid, Registry};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {
    Recovered,
    Limit(BTreeSet<i128>),
}

pub struct Watchdog {
    cfg: Value,
    pub level: Option<&'static str>,
    pub reasons: Vec<PyStr>,
    critical_since: Option<f64>,
    calm_since: Option<f64>,
    last_notice: HashMap<&'static str, f64>,
    critical_episode: bool,
    pub exempt: BTreeSet<(i128, PyStr)>,
    last_pause_try: Option<f64>,
    last_resume_try: Option<f64>,
}

// mem_guard.py: def _job_summary(job)
pub fn job_summary(job: &Value) -> Value {
    let mut summary = Value::object(vec![
        ("pid", job.get("pid").cloned().unwrap_or(Value::Null)),
        ("label", job.get("label").cloned().unwrap_or(Value::Null)),
        (
            "members",
            Value::integer(list(job, "members").len() as i128),
        ),
    ]);
    if let Some(failed) = job.get("failed").filter(|v| v.truthy()) {
        summary.set("notContinued", failed.clone());
    }
    summary
}

// mem_guard.py: def _body(self, level, reasons, state)
pub fn body(level: &str, reasons: &[PyStr], state: &Value) -> PyStr {
    body_with_consumers(level, reasons, state, list(state, "consumers"))
}

// mem_guard.py: def _body(self, level, reasons, state)
fn body_with_consumers(
    level: &str,
    reasons: &[PyStr],
    state: &Value,
    consumers: &[Value],
) -> PyStr {
    let mut text = PyStr::from(format!("Memory is {level}"));
    if let Some(reason) = reasons.first() {
        text.push_str(": ");
        text.append(reason);
    }
    text.push('.');
    if !consumers.is_empty() {
        text.push_str(" Top: ");
        text.append(&PyStr::join(
            &consumers
                .iter()
                .take(2)
                .map(describe_consumer)
                .collect::<Vec<_>>(),
            ", ",
        ));
        text.push('.');
    }
    let tip = match list(state, "suggestions").first() {
        Some(tip) => Some(py_unicode(Some(tip))),
        None => suggestions(
            consumers,
            Some(list(state, "models")),
            list(state, "paused").len(),
            None,
            false,
        )
        .into_iter()
        .next()
        .map(PyStr::from),
    };
    if let Some(tip) = tip {
        text.push(' ');
        text.append(&tip);
        text.push('.');
    }
    text
}

// mem_guard.py: def _notifications(self, level, previous, reasons, state, now, events)
fn notice(level: &str, body: PyStr) -> Value {
    Value::object(vec![
        ("type", Value::string("notify")),
        ("level", Value::string(level)),
        ("body", Value::string(body)),
    ])
}

// mem_guard.py: def _relief(self, level, now, events)
fn job_pid(job: &Value) -> i128 {
    valid_pid(job.get("pid").expect("job pid")).expect("validated job")
}

impl Watchdog {
    // mem_guard.py: def __init__(self, clock=None, probes=None, notifier=None, registry=None, cfg=None, *, journal=None)
    pub fn new(config: Option<&Value>) -> Self {
        Self {
            cfg: cfg(config),
            level: None,
            reasons: Vec::new(),
            critical_since: None,
            calm_since: None,
            last_notice: HashMap::new(),
            critical_episode: false,
            exempt: BTreeSet::new(),
            last_pause_try: None,
            last_resume_try: None,
        }
    }

    // mem_guard.py: def tick(self, state=None)
    pub fn tick(&mut self, now: f64, state: &Value) -> Vec<Value> {
        let mut events = Vec::new();
        if let Ok(sample) = self.transition(state, &mut events) {
            self.advance(now, state, sample, &mut events, Vec::new);
        }
        events
    }

    // mem_guard.py: def tick(self, state=None)
    fn transition(
        &self,
        state: &Value,
        events: &mut Vec<Value>,
    ) -> Result<(&'static str, Vec<PyStr>), crate::mem_guard_common::Error> {
        let (level, reasons) = classify_with_config(state, &self.cfg, None)?;
        let previous = self.level;
        if previous != Some(level) {
            events.push(Value::object(vec![
                ("type", Value::string("level")),
                ("from", previous.map_or(Value::Null, Value::string)),
                ("to", Value::string(level)),
                (
                    "reasons",
                    Value::Array(reasons.iter().take(4).map(Value::string).collect()),
                ),
            ]));
        }
        Ok((level, reasons))
    }

    // mem_guard.py: def tick(self, state=None)
    fn advance(
        &mut self,
        now: f64,
        state: &Value,
        (level, reasons): (&'static str, Vec<PyStr>),
        events: &mut Vec<Value>,
        fallback: impl FnOnce() -> Vec<Value>,
    ) {
        let previous = self.level.replace(level);
        self.reasons = reasons;
        if level == "critical" {
            self.critical_since.get_or_insert(now);
            self.critical_episode = true;
        } else {
            self.critical_since = None;
        }
        if matches!(level, "ok" | "watch") {
            self.calm_since.get_or_insert(now);
            if self.recovered(now) {
                self.exempt.clear();
            }
        } else {
            self.calm_since = None;
        }
        self.notifications(level, previous, state, now, events, fallback);
    }

    // mem_guard.py: def _notifications(self, level, previous, reasons, state, now, events)
    fn notifications(
        &mut self,
        level: &'static str,
        previous: Option<&str>,
        state: &Value,
        now: f64,
        events: &mut Vec<Value>,
        fallback: impl FnOnce() -> Vec<Value>,
    ) {
        let escalated = match level {
            "critical" => previous != Some("critical"),
            "tight" => !matches!(previous, Some("critical" | "tight")),
            _ => false,
        };
        if escalated
            && self
                .last_notice
                .get(level)
                .is_none_or(|&last| now - last >= setting(&self.cfg, "notify_cooldown_seconds"))
        {
            self.last_notice.insert(level, now);
            let message = if list(state, "consumers").is_empty() {
                body_with_consumers(level, &self.reasons, state, &fallback())
            } else {
                body(level, &self.reasons, state)
            };
            events.push(notice(level, message));
        }
        if level == "ok" && !matches!(previous, None | Some("ok")) && self.critical_episode {
            self.critical_episode = false;
            events.push(notice(
                level,
                "Memory recovered: back to ok after a critical episode.".into(),
            ));
        }
    }

    // mem_guard.py: def _relief(self, level, now, events)
    fn recovered(&self, now: f64) -> bool {
        self.calm_since
            .is_some_and(|since| now - since >= setting(&self.cfg, "resume_after_seconds"))
    }

    // mem_guard.py: def _relief(self, level, now, events)
    pub fn pause_due(&mut self, now: f64, has_entries: impl FnOnce() -> bool) -> bool {
        if self
            .critical_since
            .is_some_and(|since| now - since >= setting(&self.cfg, "pause_after_seconds"))
            && self.last_pause_try.is_none_or(|last| now - last >= 5.0)
            && has_entries()
        {
            self.last_pause_try = Some(now);
            true
        } else {
            false
        }
    }

    // mem_guard.py: def _relief(self, level, now, events)
    pub fn pause_event(&self, jobs: &[Value]) -> Option<Value> {
        (!jobs.is_empty()).then(|| {
            Value::object(vec![
                ("type", Value::string("pause")),
                ("level", Value::string(self.level.expect("sampled level"))),
                ("jobs", Value::Array(jobs.iter().map(job_summary).collect())),
            ])
        })
    }

    // mem_guard.py: def _relief(self, level, now, events)
    pub fn resume_due(&mut self, now: f64, paused: &[Value]) -> Option<Resume> {
        if paused.is_empty()
            || self
                .last_resume_try
                .is_some_and(|last| (0.0..5.0).contains(&(now - last)))
        {
            return None;
        }
        let cause = if self.recovered(now) {
            Resume::Recovered
        } else {
            let limit = setting(&self.cfg, "max_pause_seconds");
            let overdue: BTreeSet<_> = paused
                .iter()
                .filter(|job| now - number(job.get("pausedAt")).expect("pause time") >= limit)
                .map(job_pid)
                .collect();
            if overdue.is_empty() {
                return None;
            }
            Resume::Limit(overdue)
        };
        self.last_resume_try = Some(now);
        Some(cause)
    }

    // mem_guard.py: def _resume(self, why, pids=None, timeout=2.0)
    pub fn resume_events(
        &mut self,
        cause: &Resume,
        paused: &[Value],
        resumed: &[Value],
    ) -> Vec<Value> {
        if resumed.is_empty() {
            return Vec::new();
        }
        let why = match cause {
            Resume::Recovered => "recovered",
            Resume::Limit(_) => "limit",
        };
        let mut events = vec![Value::object(vec![
            ("type", Value::string("resume")),
            ("why", Value::string(why)),
            (
                "jobs",
                Value::Array(resumed.iter().map(job_summary).collect()),
            ),
        ])];
        if let Resume::Limit(overdue) = cause {
            self.exempt.extend(
                paused
                    .iter()
                    .filter(|job| overdue.contains(&job_pid(job)))
                    .map(|job| (job_pid(job), py_unicode(job.get("startTime")))),
            );
            let count = resumed.len();
            let plural = if count == 1 { "" } else { "s" };
            let minutes = setting(&self.cfg, "max_pause_seconds") / 60.0;
            let level = self.level.expect("sampled level");
            events.push(notice(level,format!("{count} paused job{plural} resumed after the {minutes:.0}-minute limit; memory is still {level}.").into()));
        }
        events
    }
}

type Notify = Box<dyn Fn(&str, &str) + Send + Sync>;

pub struct LiveWatchdog {
    pub core: Watchdog,
    pub registry: Arc<Registry>,
    clock: fn() -> f64,
    notifier: Option<Notify>,
    notifications: bool,
    max_pause_seconds: f64,
    pub startup_events: Vec<Value>,
}

impl LiveWatchdog {
    // mem_guard.py: def __init__(self, clock=None, probes=None, notifier=None, registry=None, cfg=None, *, journal=None)
    pub fn new(
        registry: Registry,
        config: Option<&Value>,
        clock: fn() -> f64,
        notifier: Option<fn(&str, &str)>,
    ) -> Result<Self, crate::mem_guard_common::Error> {
        Self::with_notifier(
            Arc::new(registry),
            config,
            clock,
            notifier.map(|f| Box::new(f) as Notify),
        )
    }

    // mem_guard.py: def __init__(self, clock=None, probes=None, notifier=None, registry=None, cfg=None, *, journal=None)
    pub(crate) fn with_notifier(
        registry: Arc<Registry>,
        config: Option<&Value>,
        clock: fn() -> f64,
        notifier: Option<Notify>,
    ) -> Result<Self, crate::mem_guard_common::Error> {
        let merged = cfg(config);
        let mut live = Self {
            core: Watchdog::new(config),
            registry,
            clock,
            notifier,
            notifications: merged.get("notifications").is_none_or(Value::truthy),
            max_pause_seconds: setting(&merged, "max_pause_seconds"),
            startup_events: Vec::new(),
        };
        live.startup_events = Self::resume(&live.registry, clock, "startup", 2.0)?;
        Ok(live)
    }

    // mem_guard.py: def _log(self, event)
    fn log(
        registry: &Registry,
        clock: fn() -> f64,
        event: &Value,
    ) -> Result<(), crate::mem_guard_common::Error> {
        crate::mem_guard_events::journal_at(
            &registry.root.join("events.jsonl"),
            event,
            clock,
            crate::mem_guard_events::JOURNAL_MAX,
        )
        .map(drop)
    }

    // mem_guard.py: def _notify(self, body)
    fn notify(&self, event: &Value) {
        if let (Some(notifier), true, Some(Value::String(body))) =
            (&self.notifier, self.notifications, event.get("body"))
        {
            notifier("AGIW memory", &crate::python_str::fs_text(body, Some(' ')));
        }
    }

    // mem_guard.py: def _resume(self, why, pids=None, timeout=2.0)
    fn resumed(registry: &Registry, pids: Option<&BTreeSet<i128>>, timeout: f64) -> Vec<Value> {
        if registry.paused_jobs().unwrap_or_default().is_empty() {
            return Vec::new();
        }
        registry.resume(pids, timeout).unwrap_or_default()
    }

    // mem_guard.py: def _resume(self, why, pids=None, timeout=2.0)
    fn resume(
        registry: &Registry,
        clock: fn() -> f64,
        why: &str,
        timeout: f64,
    ) -> Result<Vec<Value>, crate::mem_guard_common::Error> {
        let resumed = Self::resumed(registry, None, timeout);
        if resumed.is_empty() {
            return Ok(Vec::new());
        }
        let event = Value::object(vec![
            ("type", Value::string("resume")),
            ("why", Value::string(why)),
            (
                "jobs",
                Value::Array(resumed.iter().map(job_summary).collect()),
            ),
        ]);
        Self::log(registry, clock, &event)?;
        Ok(vec![event])
    }

    // mem_guard.py: def close(self, timeout=2.0)
    pub fn close(&self, timeout: f64) -> Vec<Value> {
        Self::close_registry(&self.registry, self.clock, timeout)
    }

    // mem_guard.py: def close(self, timeout=2.0)
    pub(crate) fn close_registry(
        registry: &Registry,
        clock: fn() -> f64,
        timeout: f64,
    ) -> Vec<Value> {
        Self::resume(registry, clock, "shutdown", timeout).unwrap_or_default()
    }

    // mem_guard.py: def _probe_failed(self, now=None)
    pub(crate) fn probe_failed(&mut self) {
        self.core.calm_since = None;
        let previous = self.core.level.replace("unknown");
        let _ = self.relief((self.clock)(), &mut Vec::new());
        self.core.level = previous;
    }

    // mem_guard.py: def tick(self, state=None)
    pub fn tick(&mut self, state: &Value) -> Vec<Value> {
        self.tick_with_consumers(state, Vec::new, || false)
    }

    // mem_guard.py: def tick(self, state=None)
    pub(crate) fn tick_with_consumers(
        &mut self,
        state: &Value,
        fallback: impl FnOnce() -> Vec<Value>,
        interrupted: impl Fn() -> bool,
    ) -> Vec<Value> {
        let mut events = Vec::new();
        let _ = self.tick_into(state, &mut events, fallback, interrupted);
        events
    }

    // mem_guard.py: def tick(self, state=None)
    fn tick_into(
        &mut self,
        state: &Value,
        events: &mut Vec<Value>,
        fallback: impl FnOnce() -> Vec<Value>,
        interrupted: impl Fn() -> bool,
    ) -> Result<(), crate::mem_guard_common::Error> {
        let now = (self.clock)();
        let sample = self.core.transition(state, events)?;
        if let Some(event) = events.first() {
            Self::log(&self.registry, self.clock, event)?;
        }
        let notices = events.len();
        self.core.advance(now, state, sample, events, fallback);
        for event in &events[notices..] {
            if interrupted() {
                return Ok(());
            }
            self.notify(event);
        }
        if interrupted() {
            return Ok(());
        }
        self.relief(now, events)
    }

    // mem_guard.py: def _relief(self, level, now, events)
    fn relief(
        &mut self,
        now: f64,
        events: &mut Vec<Value>,
    ) -> Result<(), crate::mem_guard_common::Error> {
        if self.core.level == Some("critical")
            && self.core.pause_due(now, || self.registry.has_entries())
        {
            let exempt: Vec<(Value, Value)> = self
                .core
                .exempt
                .iter()
                .map(|(pid, start)| (Value::integer(*pid), Value::string(start.clone())))
                .collect();
            let jobs = self
                .registry
                .pause_all(&exempt, Some(self.max_pause_seconds))
                .unwrap_or_default();
            if let Some(event) = self.core.pause_event(&jobs) {
                events.push(event.clone());
                Self::log(&self.registry, self.clock, &event)?;
            }
        }
        let paused = self.registry.paused_jobs().unwrap_or_default();
        let Some(cause) = self.core.resume_due(now, &paused) else {
            return Ok(());
        };
        let pids = match &cause {
            Resume::Recovered => None,
            Resume::Limit(overdue) => Some(overdue),
        };
        let resumed = Self::resumed(&self.registry, pids, 2.0);
        let fresh = self.core.resume_events(&cause, &paused, &resumed);
        let Some(first) = fresh.first() else {
            return Ok(());
        };
        Self::log(&self.registry, self.clock, first)?;
        if let Resume::Limit(overdue) = &cause {
            let held: Vec<(Value, Value)> = paused
                .iter()
                .filter(|job| overdue.contains(&job_pid(job)))
                .map(|job| {
                    (
                        job.get("pid").expect("validated job").clone(),
                        job.get("startTime").expect("validated job").clone(),
                    )
                })
                .collect();
            let _ = self.registry.hold(&held, self.max_pause_seconds);
        }
        for event in &fresh {
            if event.get("type") == Some(&Value::string("notify")) {
                self.notify(event);
            }
            events.push(event.clone());
        }
        Ok(())
    }
}
