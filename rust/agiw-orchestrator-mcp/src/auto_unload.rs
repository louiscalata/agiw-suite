use crate::client_models::model as model_id;
use crate::json::{self, Value};
use crate::machine_state::finite_number;
use crate::mem_guard_common;
use crate::py_int::PyInt;
use crate::python_casefold::casefold;
use crate::python_str;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod files;
mod gates;
mod observe;

pub use files::{
    config_signature, private_dir, read_config, strict_json, validate_config, Config, Signature,
};
pub use gates::*;
use observe::{Candidate, Track};

pub const ROUTE_DEFAULT_AUTHOR: &str = "google/gemma-4-26b-a4b-qat";
pub const LOCK_NAME: &str = "auto-unload.lock";
pub const FRESH_SECONDS: f64 = 3.0;
pub const FUTURE_TOLERANCE_SECONDS: f64 = 0.5;
pub const OBSERVATION_GAP_SECONDS: f64 = 10.0;
pub const TIGHT_HOLD_SECONDS: f64 = 60.0;
pub const COOLDOWN_SECONDS: f64 = 120.0;
pub const OUTCOME_TIMEOUT_SECONDS: f64 = 60.0;
pub const LOCK_RETRY_SECONDS: f64 = 5.0;
pub const HOUR_SECONDS: f64 = 3600.0;
pub const JOURNAL_CAP_BYTES: usize = 256 * 1024;
pub const JOURNAL_SEED_BYTES: usize = 64 * 1024;
pub const UNWRITTEN_MAX: usize = 16;
pub const RECENT_LIMIT: usize = 10;
pub const CONFIG_MAX_BYTES: usize = 4096;
pub const PROTECT_MAX: usize = 32;
pub const MESSAGE_MAX: isize = 300;
pub const MEMORY_LEVELS: [&str; 5] = ["ok", "watch", "tight", "critical", "unknown"];
pub const UNRESOLVED_ROUTE: &str = "an unresolved route record exists; reconcile it";
pub const ATTEMPT_RESULTS: [&str; 5] = ["requested", "refused", "error", "succeeded", "failed"];
pub const OUTCOME_RESULTS: [&str; 3] = ["succeeded", "failed", "unconfirmed"];
pub const REASONS: [&str; 2] = ["idle", "idle-tight-memory"];
pub const JOURNAL_KEYS: [&str; 10] = [
    "ts",
    "attemptTs",
    "model",
    "instanceId",
    "idleSeconds",
    "reason",
    "memoryLevel",
    "result",
    "message",
    "operationId",
];
pub const STATE_KEYS: [&str; 14] = [
    "enabled",
    "idleMinutes",
    "tightIdleMinutes",
    "maxPerHour",
    "protect",
    "thresholdSeconds",
    "memoryLevel",
    "blocked",
    "candidates",
    "recent",
    "unloadsLastHour",
    "configError",
    "journalError",
    "tickedAt",
];
pub const CANDIDATE_KEYS: [&str; 5] = ["model", "instanceId", "idleSeconds", "eta", "blocked"];

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    // auto_unload.py: def validate_config(value)
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "VALUEERROR",
            message: message.into(),
        }
    }

    // auto_unload.py: def _source_live(snapshot, source_id)
    fn attribute(value: &Value) -> Self {
        Self {
            code: "ATTRIBUTEERROR",
            message: format!("'{}' object has no attribute 'get'", type_name(value)),
        }
    }

    // auto_unload.py: def tick(self, snapshot)
    fn class(&self) -> &'static str {
        match self.code {
            "TYPEERROR" => "TypeError",
            "RUNTIMEERROR" => "RuntimeError",
            "ATTRIBUTEERROR" => "AttributeError",
            "RECURSIONERROR" => "RecursionError",
            "VALUEERROR" => "ValueError",
            "OVERFLOWERROR" => "OverflowError",
            code => files::os_class(code),
        }
    }
}

// auto_unload.py: def _source_live(snapshot, source_id)
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Integer(_) => "int",
        Value::Float(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// auto_unload.py: def router_problem(pipeline, mode)
fn hashable(value: &Value) -> Result<(), Error> {
    if matches!(value, Value::Array(_) | Value::Object(_)) {
        return Err(Error {
            code: "TYPEERROR",
            message: format!("unhashable type: '{}'", type_name(value)),
        });
    }
    Ok(())
}

// auto_unload.py: def router_problem(pipeline, mode)
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(const { &Value::Null })
}

// auto_unload.py: def _clip(value, limit=MESSAGE_MAX)
fn string(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => s.as_str(),
        _ => None,
    }
}

// auto_unload.py: def _inventory(rows)
fn array(value: &Value) -> Option<&[Value]> {
    match value {
        Value::Array(items) => Some(items),
        _ => None,
    }
}

// auto_unload.py: def feed_problem(snapshot, wall)
fn number(value: &Value) -> Option<f64> {
    mem_guard_common::number(Some(value)).filter(|v| v.is_finite())
}

// auto_unload.py: def _inventory(rows)
fn nonnegative(value: &Value) -> bool {
    matches!(value, Value::Integer(s) if !s.starts_with('-'))
}

// auto_unload.py: def _clip(value, limit=MESSAGE_MAX)
pub fn clip(value: &Value, limit: isize) -> Option<json::PyStr> {
    let mut text = json::PyStr::new();
    let mut separated = false;
    for c in value.as_pystr()?.codepoints() {
        if char::from_u32(c).is_some_and(python_str::isspace) {
            separated = !text.is_empty();
        } else {
            if separated {
                text.push(' ');
            }
            text.push_codepoint(c);
            separated = false;
        }
    }
    let end = if limit < 0 {
        json::text::codepoints(&text)
            .count()
            .saturating_sub(limit.unsigned_abs())
    } else {
        limit as usize
    };
    (!text.is_empty()).then(|| json::text::take(&text, end))
}

// auto_unload.py: def state(self)
fn optional(text: Option<&str>) -> Value {
    text.map_or(Value::Null, Value::string)
}

// auto_unload.py: def state(self)
fn rounded(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}")
        .parse()
        .expect("rounded timestamp")
}

#[derive(Debug)]
pub enum CallbackError {
    Refused { status: PyInt, message: json::PyStr },
    Exception(String),
}

pub type Clock = Box<dyn Fn() -> Result<f64, Error> + Send + Sync>;
pub type Reply = Result<Value, CallbackError>;
pub type Probe = Box<dyn Fn() -> Reply + Send + Sync>;
pub type Unload = Box<dyn Fn(&str) -> Reply + Send + Sync>;

pub struct Options {
    pub unload_fn: Unload,
    pub clock: Clock,
    pub now: Clock,
    pub config_path: PathBuf,
    pub journal_path: PathBuf,
    pub lock_path: Option<PathBuf>,
    pub status_fn: Option<Probe>,
    pub busy_fn: Option<Probe>,
    pub route_check_fn: Option<Probe>,
    pub journal_cap: usize,
}

impl Options {
    // auto_unload.py: def __init__(self, *, unload_fn, clock=time.monotonic, now=time.time, config_path=None, journal_path=None, lock_path=None, status_fn=None, busy_fn=None, route_check_fn=None, journal_cap=JOURNAL_CAP_BYTES)
    pub fn new(home: &Path, unload_fn: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let start = Instant::now();
        Self {
            unload_fn: Box::new(unload_fn),
            clock: Box::new(move || Ok(start.elapsed().as_secs_f64())),
            now: Box::new(|| {
                Ok(SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64()))
            }),
            config_path: home.join(".config/agiw/auto-unload.json"),
            journal_path: home.join(".local/state/inference-monitor/auto-unload.jsonl"),
            lock_path: None,
            status_fn: None,
            busy_fn: None,
            route_check_fn: None,
            journal_cap: JOURNAL_CAP_BYTES,
        }
    }
}

#[derive(Default)]
struct Owner {
    file: Option<File>,
    closed: bool,
    active: Option<std::thread::ThreadId>,
    active_writers: usize,
}

impl Owner {
    fn release_if_closed(&mut self) {
        if self.closed && self.active_writers == 0 {
            self.file = None;
        }
    }
}

pub struct AutoUnloader {
    engine: Mutex<Engine>,
    owner: Mutex<Owner>,
    available: Condvar,
    options: Arc<Options>,
}

struct Session<'a> {
    unloader: &'a AutoUnloader,
    outermost: bool,
    writes: bool,
}

impl Drop for Session<'_> {
    // auto_unload.py: def tick(self, snapshot)
    fn drop(&mut self) {
        let mut owner = self.unloader.owner.lock().expect("owner");
        if self.writes {
            owner.active_writers -= 1;
            owner.release_if_closed();
        }
        if self.outermost {
            owner.active = None;
            self.unloader.available.notify_all();
        }
    }
}

struct Pending {
    row: Value,
    since: f64,
}

struct Engine {
    options: Arc<Options>,
    lock_tried: Option<f64>,
    owner_problem: Option<String>,
    tracks: HashMap<String, Track>,
    attempts: VecDeque<f64>,
    cooldown: HashMap<String, f64>,
    pending: Option<Pending>,
    unwritten: VecDeque<Value>,
    recent: VecDeque<Value>,
    config: Config,
    route_pair: Option<(String, String)>,
    config_error: Option<String>,
    config_sig: Option<Signature>,
    journal_error: Option<String>,
    candidates: Vec<Candidate>,
    tight: Option<(f64, f64)>,
    blocked: Option<json::PyStr>,
    threshold: Option<i128>,
    memory: Option<&'static str>,
    ticked_at: Option<f64>,
}

impl AutoUnloader {
    // auto_unload.py: def __init__(self, *, unload_fn, clock=time.monotonic, now=time.time, config_path=None, journal_path=None, lock_path=None, status_fn=None, busy_fn=None, route_check_fn=None, journal_cap=JOURNAL_CAP_BYTES)
    pub fn new(mut options: Options) -> Self {
        options.journal_cap = options.journal_cap.max(1024);
        let options = Arc::new(options);
        let mut engine = Engine {
            options: options.clone(),
            lock_tried: None,
            owner_problem: Some("auto-unload lock not taken yet".into()),
            tracks: HashMap::new(),
            attempts: VecDeque::new(),
            cooldown: HashMap::new(),
            pending: None,
            unwritten: VecDeque::new(),
            recent: VecDeque::new(),
            config: Config::default(),
            route_pair: None,
            config_error: None,
            config_sig: None,
            journal_error: None,
            candidates: Vec::new(),
            tight: None,
            blocked: Some("waiting for the first sample".into()),
            threshold: None,
            memory: None,
            ticked_at: None,
        };
        let config = engine.reload_config();
        let unloader = Self {
            engine: Mutex::new(engine),
            owner: Mutex::new(Owner::default()),
            available: Condvar::new(),
            options,
        };
        if let Err(error) = config
            .and_then(|()| unloader.ensure_owner(false))
            .and_then(|_| unloader.seed_from_journal())
        {
            unloader.engine.lock().expect("unloader").journal_error =
                Some(format!("journal seed failed ({})", error.class()));
        }
        unloader
    }

    // auto_unload.py: def tick(self, snapshot)
    fn enter(&self, writes: bool) -> Session<'_> {
        let thread = std::thread::current().id();
        let mut owner = self.owner.lock().expect("owner");
        let outermost = owner.active != Some(thread);
        if outermost {
            owner = self
                .available
                .wait_while(owner, |owner| owner.active.is_some())
                .expect("owner");
            owner.active = Some(thread);
        }
        if writes {
            owner.active_writers += 1;
        }
        Session {
            unloader: self,
            outermost,
            writes,
        }
    }

    // auto_unload.py: def tick(self, snapshot)
    pub fn tick(&self, snapshot: &Value) -> Value {
        let session = self.enter(true);
        if let Err(error) = self.decide(snapshot) {
            self.engine.lock().expect("unloader").blocked =
                Some(format!("internal error ({}); nothing was unloaded", error.class()).into());
        }
        drop(session);
        self.state()
    }

    // auto_unload.py: def state(self)
    pub fn state(&self) -> Value {
        let _session = self.enter(false);
        let wall = (self.options.now)();
        self.engine.lock().expect("unloader").state(wall)
    }

    // auto_unload.py: def set_enabled(self, enabled)
    pub fn set_enabled(&self, enabled: &Value) -> Result<Value, Error> {
        let Value::Bool(enabled) = enabled else {
            return Err(Error::invalid("enabled must be true or false"));
        };
        let session = self.enter(true);
        let mut engine = self.engine.lock().expect("unloader");
        engine.config_sig = None;
        engine.reload_config()?;
        if let Some(error) = &engine.config_error {
            return Err(Error::invalid(format!(
                "auto-unload config is invalid ({error}); fix or remove it first"
            )));
        }
        let mut config = engine.config.value();
        config.set("enabled", Value::Bool(*enabled));
        files::write_config(&engine.options.config_path, &config)?;
        engine.config_sig = None;
        engine.reload_config()?;
        drop(engine);
        drop(session);
        Ok(self.state())
    }

    // auto_unload.py: def close(self)
    pub fn close(&self) {
        let thread = std::thread::current().id();
        let mut owner = self.owner.lock().expect("owner");
        owner.closed = true;
        owner.release_if_closed();
        let _wait = self
            .available
            .wait_timeout_while(owner, Duration::from_secs(1), |owner| {
                owner.active.is_some_and(|id| id != thread)
            })
            .expect("owner");
    }
}

impl AutoUnloader {
    // auto_unload.py: def _ensure_owner(self, reseed=True)
    fn ensure_owner(&self, reseed: bool) -> Result<bool, Error> {
        {
            let lock = self.owner.lock().expect("owner");
            if lock.closed {
                drop(lock);
                self.engine.lock().expect("unloader").owner_problem =
                    Some("auto-unload is closed".into());
                return Ok(false);
            }
            if lock.file.is_some() {
                return Ok(true);
            }
        }
        let mono = (self.options.clock)()?;
        let mut engine = self.engine.lock().expect("unloader");
        if engine
            .lock_tried
            .is_some_and(|last| (0.0..LOCK_RETRY_SECONDS).contains(&(mono - last)))
        {
            return Ok(false);
        }
        engine.lock_tried = Some(mono);
        let path = self
            .options
            .lock_path
            .clone()
            .unwrap_or_else(|| self.options.journal_path.with_file_name(LOCK_NAME));
        let file = match files::take_lock(&path) {
            Ok(file) => file,
            Err(files::OpenError::Path(error)) => return Err(error),
            Err(files::OpenError::Problem(problem)) => {
                engine.owner_problem = Some(problem);
                return Ok(false);
            }
        };
        {
            let mut lock = self.owner.lock().expect("owner");
            if lock.closed {
                engine.owner_problem = Some("auto-unload is closed".into());
                return Ok(false);
            }
            lock.file = Some(file);
        }
        engine.owner_problem = None;
        if reseed {
            engine.attempts.clear();
            engine.cooldown.clear();
            engine.recent.clear();
            drop(engine);
            self.seed_from_journal()?;
        }
        Ok(true)
    }
}

impl Engine {
    // auto_unload.py: def _protect_list(self)
    fn protect_list(&self) -> Vec<String> {
        let mut items = Vec::new();
        if let Some((author, reviewer)) = &self.route_pair {
            items.extend([author.clone(), reviewer.clone()]);
        }
        for model in &self.config.protect {
            if !items.contains(model) {
                items.push(model.clone());
            }
        }
        items
    }

    // auto_unload.py: def state(self)
    fn state(&self, wall: Result<f64, Error>) -> Value {
        let wall = match wall {
            Ok(wall) => wall,
            Err(error) => {
                let config = Config::default();
                return Value::object(vec![
                    ("enabled", Value::Bool(false)),
                    ("idleMinutes", Value::integer(config.idle_minutes)),
                    (
                        "tightIdleMinutes",
                        Value::integer(config.tight_idle_minutes),
                    ),
                    ("maxPerHour", Value::integer(config.max_per_hour)),
                    (
                        "protect",
                        Value::Array(self.protect_list().into_iter().map(Value::string).collect()),
                    ),
                    ("thresholdSeconds", Value::Null),
                    ("memoryLevel", Value::Null),
                    (
                        "blocked",
                        Value::string(format!("state unavailable ({})", error.class())),
                    ),
                    ("candidates", Value::Array(vec![])),
                    ("recent", Value::Array(vec![])),
                    ("unloadsLastHour", Value::integer(0)),
                    ("configError", Value::Null),
                    ("journalError", Value::Null),
                    ("tickedAt", Value::Null),
                ]);
            }
        };
        let recent = self
            .recent
            .iter()
            .rev()
            .map(|row| {
                let mut item = row.clone();
                let age = if wall.is_finite() {
                    let ts = mem_guard_common::number(row.get("ts")).expect("journal timestamp");
                    Value::Float(rounded((wall - ts).max(0.0), 1))
                } else {
                    Value::Null
                };
                item.set("ageSeconds", age);
                item
            })
            .collect();
        Value::object(vec![
            (
                "enabled",
                Value::Bool(self.config.enabled && self.config_error.is_none()),
            ),
            ("idleMinutes", Value::integer(self.config.idle_minutes)),
            (
                "tightIdleMinutes",
                Value::integer(self.config.tight_idle_minutes),
            ),
            ("maxPerHour", Value::integer(self.config.max_per_hour)),
            (
                "protect",
                Value::Array(self.protect_list().into_iter().map(Value::string).collect()),
            ),
            (
                "thresholdSeconds",
                self.threshold.map_or(Value::Null, Value::integer),
            ),
            ("memoryLevel", optional(self.memory)),
            (
                "blocked",
                self.blocked.clone().map_or(Value::Null, Value::String),
            ),
            (
                "candidates",
                Value::Array(self.candidates.iter().map(Candidate::value).collect()),
            ),
            ("recent", Value::Array(recent)),
            (
                "unloadsLastHour",
                Value::integer(self.attempts.len() as i128),
            ),
            ("configError", optional(self.config_error.as_deref())),
            ("journalError", optional(self.journal_error.as_deref())),
            ("tickedAt", self.ticked_at.map_or(Value::Null, Value::Float)),
        ])
    }

    // auto_unload.py: def _tick(self, snapshot)
    fn assess(
        &mut self,
        snapshot: &Value,
        owner: bool,
        mono: f64,
        wall: f64,
    ) -> Result<Option<json::PyStr>, Error> {
        while self
            .attempts
            .front()
            .is_some_and(|at| *at <= mono - HOUR_SECONDS)
        {
            self.attempts.pop_front();
        }
        let memory = memory_level(snapshot, wall)?;
        self.memory = Some(memory);
        let normal = self.config.idle_minutes * 60;
        let threshold = if self.tight_held(memory, mono) {
            normal.min(self.config.tight_idle_minutes * 60)
        } else {
            normal
        };
        self.threshold = Some(threshold);
        let problem = feed_problem(snapshot, wall);
        self.route_pair = if problem.is_none() {
            resident_route_pair(field(snapshot, "models"))
        } else {
            None
        };
        self.candidates = if self.route_pair.is_some() {
            self.observe(snapshot, mono, threshold, normal)?
        } else {
            self.interrupt_idle(snapshot, mono);
            Vec::new()
        };
        Ok(if let Some(error) = &self.config_error {
            Some(format!("config invalid: {error}").into())
        } else if !self.config.enabled {
            Some("auto-unload is off".into())
        } else if !owner {
            self.owner_problem.as_ref().map(json::PyStr::from)
        } else if let Some(problem) = problem {
            Some(problem.into())
        } else if self.route_pair.is_none() {
            Some("Nisi resident model pair is uncertain".into())
        } else if let Some(problem) = route_problem(snapshot)? {
            Some(problem)
        } else if self.pending.is_some() {
            Some("waiting for the previous auto-unload to confirm".into())
        } else if !self.unwritten.is_empty() {
            Some("journal write failed; retrying it before any further unload".into())
        } else {
            None
        })
    }

    // auto_unload.py: def _tight_held(self, memory, mono)
    fn tight_held(&mut self, memory: &str, mono: f64) -> bool {
        if !matches!(memory, "tight" | "critical") {
            self.tight = None;
            return false;
        }
        let since = match self.tight {
            None => mono,
            Some((_, seen)) if mono - seen > OBSERVATION_GAP_SECONDS => mono,
            Some((since, _)) => since,
        };
        self.tight = Some((since, mono));
        mono - since >= TIGHT_HOLD_SECONDS
    }
}

impl AutoUnloader {
    // auto_unload.py: def _tick(self, snapshot)
    fn decide(&self, snapshot: &Value) -> Result<(), Error> {
        let mono = (self.options.clock)()?;
        let wall = (self.options.now)()?;
        let mut engine = self.engine.lock().expect("unloader");
        engine.ticked_at = wall.is_finite().then(|| rounded(wall, 3));
        engine.reload_config()?;
        drop(engine);
        let owner = self.ensure_owner(true)?;
        let mut engine = self.engine.lock().expect("unloader");
        if owner {
            if engine.pending.is_some() {
                drop(engine);
                let status = self
                    .options
                    .status_fn
                    .as_ref()
                    .and_then(|status| status().ok())
                    .unwrap_or(Value::Null);
                engine = self.engine.lock().expect("unloader");
                engine.follow_pending(mono, wall, &status)?;
            }
            engine.flush_unwritten()?;
        }
        let problem = engine.assess(snapshot, owner, mono, wall)?;
        let memory = engine.memory.expect("assessed memory");
        let limit = engine.config.max_per_hour;
        drop(engine);
        let blocked = problem.or_else(|| self.busy());
        let mut engine = self.engine.lock().expect("unloader");
        let count = engine.attempts.len();
        engine.blocked = blocked.or_else(|| {
            (count as i128 >= limit)
                .then(|| format!("hourly limit reached ({count}/{limit})").into())
        });
        if engine.blocked.is_none() {
            let target = engine
                .candidates
                .iter()
                .filter(|row| row.blocked.is_none() && row.eta == 0)
                .max_by(|a, b| {
                    a.idle
                        .total_cmp(&b.idle)
                        .then_with(|| a.instance.cmp(&b.instance))
                })
                .cloned();
            if let Some(target) = target {
                drop(engine);
                self.attempt(&target, mono, wall, memory)?;
            }
        }
        Ok(())
    }

    // auto_unload.py: def _busy(self)
    fn busy(&self) -> Option<json::PyStr> {
        match self.options.busy_fn.as_ref()?() {
            Err(_) => Some("the monitor's busy check failed".into()),
            Ok(value) if !value.truthy() => None,
            Ok(value @ Value::String(_)) => clip(&value, 120),
            Ok(_) => Some("another monitor operation is running".into()),
        }
    }

    // auto_unload.py: def _fresh_route_problem(self)
    fn fresh_route_problem(&self) -> Option<json::PyStr> {
        let failed = || Some("the fresh router check failed".into());
        match self.options.route_check_fn.as_ref()?() {
            Err(_) => failed(),
            Ok(fresh @ Value::Object(_)) => {
                router_problem(field(&fresh, "pipeline"), field(&fresh, "onlineCodeMode"))
                    .unwrap_or_else(|_| failed())
            }
            Ok(_) => Some("the fresh router check returned nothing usable".into()),
        }
    }

    // auto_unload.py: def _attempt(self, target, mono, wall, memory)
    fn attempt(&self, target: &Candidate, mono: f64, wall: f64, memory: &str) -> Result<(), Error> {
        let mut engine = self.engine.lock().expect("unloader");
        let Some(file) = engine.open_journal()? else {
            engine.blocked =
                Some("journal unavailable; nothing is unloaded without a journal row".into());
            return Ok(());
        };
        drop(engine);
        if let Some(problem) = self.fresh_route_problem() {
            self.engine.lock().expect("unloader").blocked =
                Some(json::PyStr::from("fresh router check: ") + &problem);
            return Ok(());
        }
        let stamp = Value::Float(rounded(wall, 3));
        let mut row = Value::object(vec![
            ("ts", stamp.clone()),
            ("attemptTs", stamp),
            ("model", Value::string(&target.model)),
            ("instanceId", Value::string(&target.instance)),
            (
                "idleSeconds",
                Value::Integer(PyInt::from_f64(target.idle).lexeme()),
            ),
            (
                "reason",
                Value::string(if target.tight {
                    "idle-tight-memory"
                } else {
                    "idle"
                }),
            ),
            ("memoryLevel", Value::string(memory)),
            ("result", Value::string("error")),
            ("message", Value::Null),
            ("operationId", Value::Null),
        ]);
        {
            let mut engine = self.engine.lock().expect("unloader");
            // Reserve the dispatch before the call, even if the unload later fails.
            let owner = self.owner.lock().expect("owner");
            if owner.closed {
                engine.blocked = Some("auto-unload is closed".into());
                return Ok(());
            }
            engine.attempts.push_back(mono);
            engine.cooldown.insert(target.instance.clone(), mono);
            engine
                .cooldown
                .insert(format!("key:{}", target.model), mono);
        }
        match (self.options.unload_fn)(&target.instance) {
            Err(CallbackError::Refused { status, message }) => {
                let status = status.lexeme();
                row.set("result", Value::string("refused"));
                row.set(
                    "message",
                    clip(
                        &Value::string(json::PyStr::from(format!("{status}: ")) + &message),
                        MESSAGE_MAX,
                    )
                    .map_or(Value::Null, Value::string),
                );
            }
            Err(CallbackError::Exception(class)) => {
                row.set(
                    "message",
                    Value::string(format!("unload call failed ({class})")),
                );
            }
            Ok(outcome) => {
                let accepted = accepted(&outcome);
                for key in ["result", "message", "operationId"] {
                    row.set(key, field(&accepted, key).clone());
                }
            }
        }
        let mut engine = self.engine.lock().expect("unloader");
        engine.record(row.clone(), Some(file))?;
        if string(field(&row, "result")) == Some("requested")
            && field(&row, "operationId").truthy()
            && self.options.status_fn.is_some()
        {
            engine.pending = Some(Pending { row, since: mono });
        }
        Ok(())
    }
}

impl Engine {
    // auto_unload.py: def _follow_pending(self, mono, wall)
    fn follow_pending(&mut self, mono: f64, wall: f64, status: &Value) -> Result<(), Error> {
        let Some(pending) = &self.pending else {
            return Ok(());
        };
        let current = field(status, "operationId");
        let op = field(&pending.row, "operationId");
        let terminal = matches!(
            string(field(status, "status")),
            Some("succeeded" | "failed")
        );
        let (result, message) = if current == op && terminal {
            (
                field(status, "status").clone(),
                clip(field(status, "message"), MESSAGE_MAX).map_or(Value::Null, Value::string),
            )
        } else if matches!(current, Value::String(_)) && current != op {
            (
                Value::string("unconfirmed"),
                Value::string("another model operation replaced it before its result was read"),
            )
        } else if mono - pending.since > OUTCOME_TIMEOUT_SECONDS {
            (
                Value::string("unconfirmed"),
                Value::string("no confirmed result within 60 s"),
            )
        } else {
            return Ok(());
        };
        let mut row = self.pending.take().expect("pending operation").row;
        let attempt = mem_guard_common::number(row.get("attemptTs")).expect("attempt timestamp");
        let stamp = rounded(wall, 3);
        row.set(
            "ts",
            Value::Float(if attempt > stamp { attempt } else { stamp }),
        );
        row.set("result", result);
        row.set("message", message);
        self.record(row, None)
    }
}

// auto_unload.py: def _accepted(outcome)
pub fn accepted(outcome: &Value) -> Value {
    let op = field(outcome, "operationId")
        .as_pystr()
        .filter(|id| (1..=64).contains(&id.len()));
    let result = string(field(outcome, "status"))
        .filter(|s| matches!(*s, "succeeded" | "failed"))
        .unwrap_or("requested");
    Value::object(vec![
        ("result", Value::string(result)),
        (
            "message",
            clip(field(outcome, "message"), MESSAGE_MAX).map_or(Value::Null, Value::string),
        ),
        ("operationId", op.map_or(Value::Null, Value::string)),
    ])
}
