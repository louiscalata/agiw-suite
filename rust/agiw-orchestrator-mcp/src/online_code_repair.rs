mod local;
mod nisi;
mod owner;
mod route;
#[cfg(test)]
mod tests;

pub use local::*;
pub use nisi::*;
pub use owner::*;
pub use route::*;

use crate::eci_fast_check::values::get as field;
use crate::fleet_state::text;
use crate::json::{self, Value};
use crate::telemetry_live::{CommandOutcome, CommandSpec};
use crate::{mem_guard_common, python_str, telemetry_records};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_OUTPUT: usize = 262144;
pub const FULL_SAMPLE_MAX_AGE: f64 = 3.0;
pub const FIX_SCOPES: &[&str] = &["local", "route", "both", "nisi", "all"];
pub const REVIEWED_FIX_SCOPES: &[&str] = &["local", "route", "nisi"];
pub const ENTRY_READINESS: &[&str] = &["readiness"];
pub const ROUTE_STATUS: &[&str] = &["--route", "status"];
pub const ROUTE_PREFLIGHT: &[&str] = &["--route", "reconcile-preflight"];
pub const WINDOWS_STATUS: &[&str] = &["--windows", "status"];
pub const WINDOWS_RECONCILE: &[&str] = &["--windows", "reconcile"];
pub const NISI_STATUS: &[&str] = &["--nisi", "status"];
pub const NISI_RECOVER: &[&str] = &["--nisi", "recover", "--confirm-server-idle"];
pub const JEV_STATUS: &[&str] = &["--jev", "status"];
pub const READINESS: &[&str] = &[];
const FIX_NISI_CANCELLED: &str =
    "Monitor stopped before Fix Nisi Inference completed. If its recover step \
                    had started, check Nisi status before retrying. No model inference was \
                    run.";
const FIX_ROUTE_CANCELLED: &str =
    "Monitor stopped before the route check completed. Inspect the recorded \
                    steps and Windows owner state before retrying; an inference probe may have \
                    started.";
const FIX_ALL_CANCELLED: &str =
    "Monitor stopped before Fix inference completed. Inspect the recorded \
                    steps, Nisi status and Windows owner state before retrying; a probe or \
                    recovery may have started.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub status: Option<&'static str>,
}
pub type Result<T> = std::result::Result<T, Error>;
type Outcome = Result<(&'static str, String)>;

impl Error {
    // online_code_repair.py: def _strict_json(raw)
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: None,
        }
    }

    // online_code_repair.py: def __init__(self, status, message)
    fn stop(status: &'static str, message: impl Into<String>) -> Self {
        Self {
            code: "_STOP",
            message: message.into(),
            status: Some(status),
        }
    }

    // online_code_repair.py: def _fix_nisi_route_idle(self)
    fn is_status_failure(&self) -> bool {
        matches!(
            self.code,
            "OSERROR"
                | "BLOCKINGIOERROR"
                | "CHILDPROCESSERROR"
                | "CONNECTIONERROR"
                | "BROKENPIPEERROR"
                | "CONNECTIONABORTEDERROR"
                | "CONNECTIONREFUSEDERROR"
                | "CONNECTIONRESETERROR"
                | "FILEEXISTSERROR"
                | "FILENOTFOUNDERROR"
                | "INTERRUPTEDERROR"
                | "ISADIRECTORYERROR"
                | "NOTADIRECTORYERROR"
                | "PERMISSIONERROR"
                | "PROCESSLOOKUPERROR"
                | "TIMEOUTERROR"
                | "VALUEERROR"
                | "JSONDECODEERROR"
                | "UNICODEERROR"
                | "UNICODEDECODEERROR"
                | "UNICODEENCODEERROR"
                | "UNICODETRANSLATEERROR"
                | "SUBPROCESSERROR"
                | "CALLEDPROCESSERROR"
                | "TIMEOUTEXPIRED"
        )
    }
}

impl From<io::Error> for Error {
    // online_code_repair.py: def _work(self, operation_id, action)
    fn from(error: io::Error) -> Self {
        if error.raw_os_error().is_some() {
            let refusal = mem_guard_common::os_error(&error, None, None);
            Self::new(refusal.code(), refusal.text())
        } else {
            Self::new("OSERROR", error.to_string())
        }
    }
}

// online_code_repair.py: def __init__(self, runner, **options)
fn home() -> PathBuf {
    std::env::home_dir().expect("Path.home()")
}

// online_code_repair.py: def _work(self, operation_id, action)
fn wall_time() -> f64 {
    wall_seconds(SystemTime::now())
}

// online_code_repair.py: def _work(self, operation_id, action)
fn wall_seconds(now: SystemTime) -> f64 {
    now.duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
}

// online_code_repair.py: def _preflight_identity(active)
fn valid_run_id(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

// online_code_repair.py: def read_only_diagnosis(action, snapshot=None, *, now=None)
fn number(value: &Value) -> Option<f64> {
    mem_guard_common::number(Some(value))
}

// online_code_repair.py: def _strict_json(raw)
pub fn strict_json(raw: &[u8]) -> Result<Value> {
    if raw.len() > MAX_OUTPUT {
        return Err(Error::new("VALUEERROR", "invalid command output size"));
    }
    let source = python_str::utf8_decode(raw)
        .map_err(|message| Error::new("UNICODEDECODEERROR", message))?;
    json::decode_journal(&source).map_err(|code| match code {
        "OBJECT_PAIRS_HOOK" => Error::new("VALUEERROR", "duplicate JSON key"),
        "PARSE_CONSTANT" => Error::new("VALUEERROR", "nonfinite JSON"),
        _ => Error::new(
            code,
            json::loads_with_message(&source).expect_err("invalid input"),
        ),
    })
}

// online_code_repair.py: def _decode(raw)
pub fn decode(raw: &[u8]) -> Result<Value> {
    match strict_json(raw)? {
        value @ Value::Object(_) => Ok(value),
        _ => Err(Error::new("VALUEERROR", "command output is not an object")),
    }
}

// online_code_repair.py: def read_only_diagnosis(action, snapshot=None, *, now=None)
pub fn read_only_diagnosis(action: Option<&str>, snapshot: &Value, now: f64) -> Value {
    let sampled = snapshot
        .get("fullSampledAt")
        .or_else(|| snapshot.get("sampledAt"))
        .filter(|value| telemetry_records::finite(value));
    let age = sampled
        .and_then(number)
        .filter(|_| now.is_finite())
        .map(|time| now - time);
    let reason = match age {
        None => Some("not_observed"),
        Some(t) if t < 0.0 => Some("clock_skew"),
        Some(t) if t > FULL_SAMPLE_MAX_AGE => Some("stale"),
        _ => None,
    };
    let mut machines = Vec::new();
    let mut observations = Vec::new();
    if let Some(Value::Array(rows)) = snapshot.get("machines") {
        for row in rows.iter().filter(|row| matches!(row, Value::Object(_))) {
            let mut machine = Value::object(
                [
                    "id",
                    "host",
                    "platform",
                    "state",
                    "reasonCode",
                    "lastState",
                    "lastReasonCode",
                ]
                .into_iter()
                .filter_map(|key| row.get(key).map(|value| (key, value.clone())))
                .collect(),
            );
            if let Some(reason) = reason {
                if reason != "not_observed" {
                    for (key, last) in [("state", "lastState"), ("reasonCode", "lastReasonCode")] {
                        if let Some(value) = row.get(key).filter(|_| !machine.contains_key(last)) {
                            machine.set(last, value.clone());
                        }
                    }
                }
                machine.set("state", Value::string("unknown"));
                machine.set("reasonCode", Value::string(reason));
            }
            let platform = text(field(&machine, "platform"))
                .filter(|s| matches!(*s, "mac" | "windows" | "linux"))
                .unwrap_or("machine");
            let state = text(field(&machine, "state"))
                .filter(|s| matches!(*s, "up" | "down" | "unknown"))
                .unwrap_or("unknown");
            let reason = text(field(&machine, "reasonCode"))
                .filter(|s| {
                    (1..=64).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .unwrap_or("unknown");
            observations.push(format!("{platform}: {state} ({reason})"));
            machines.push(machine);
        }
    }
    let diagnosis = if observations.is_empty() {
        "Owner actions are locked while L2 is closed. No cached machine \
                    observations are available; readiness is unknown."
            .to_string()
    } else {
        format!(
            "Owner actions are locked while L2 is closed. Cached observations: {}.",
            observations.join("; ")
        )
    };
    let next = "Complete and verify the L2 handover, then explicitly start the monitor \
                    with --l2-open before requesting this action again.";
    Value::object(vec![
        ("status", Value::string("needs-action")),
        ("reasonCode", Value::string("l2_closed")),
        ("readOnly", Value::Bool(true)),
        ("message", Value::string(format!("{diagnosis} {next}"))),
        ("diagnosis", Value::string(diagnosis)),
        ("nextStep", Value::string(next)),
        ("machines", Value::Array(machines)),
        ("sampledAt", sampled.cloned().unwrap_or(Value::Null)),
        ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ("steps", Value::Array(vec![])),
        ("operationId", Value::integer(0)),
        ("action", action.map_or(Value::Null, Value::string)),
    ])
}

pub trait Guard {
    // online_code_repair.py: def hold_router(self)
    fn release(self: Box<Self>) -> Result<()>;
}

static ROUTER_HOLDS: AtomicUsize = AtomicUsize::new(0);
pub static WINDOWS_WORKER_IO_LOCK: Mutex<()> = Mutex::new(());

struct Hold(&'static AtomicUsize);

impl Drop for Hold {
    // telemetry.py: def release(self)
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// telemetry.py: def monitor_router_hold()
fn monitor_router_hold() -> Hold {
    ROUTER_HOLDS.fetch_add(1, Ordering::SeqCst);
    Hold(&ROUTER_HOLDS)
}

// telemetry.py: def _monitor_holds_router_owner()
pub fn monitor_holds_router_owner() -> bool {
    ROUTER_HOLDS.load(Ordering::SeqCst) != 0
}

pub use crate::telemetry_windows_worker_live::windows_worker_held;

pub type Runner = dyn Fn(&[&str], Option<&[u8]>, f64) -> Result<CommandResult> + Send + Sync;
pub type Probe<T> = Arc<dyn Fn() -> Result<T> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type Bridge = Arc<dyn Fn(f64) -> Result<Value> + Send + Sync>;
pub type VerifiedListener = Arc<dyn Fn() -> Option<(String, u16, u64)> + Send + Sync>;

pub struct Options {
    pub l2_open: bool,
    pub runner: Arc<Runner>,
    pub snapshot_read: Option<Arc<dyn Fn() -> Value + Send + Sync>>,
    pub guard_windows_reader: bool,
    pub stuck_readers: Arc<dyn Fn() -> Option<usize> + Send + Sync>,
    pub share: Option<Arc<dyn Share>>,
    pub inference_probe: Option<Probe<Value>>,
    pub bridge_probe: Bridge,
    pub pc_llm: Option<PathBuf>,
    pub sleep: Option<Arc<dyn Fn(f64) + Send + Sync>>,
    pub clock: Clock,
    pub monotonic: Clock,
    pub readiness_path: PathBuf,
    pub nisi_pending_path: PathBuf,
    pub router_lock_path: Option<PathBuf>,
    pub fix_journal_path: Option<PathBuf>,
    pub lms_ps: Option<Probe<Value>>,
    pub loopback_sockets: Option<Probe<String>>,
    pub verified_listener: VerifiedListener,
    pub local: Arc<dyn LocalRuntime>,
}

impl Options {
    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn scripted(root: &Path, runner: Arc<Runner>) -> Self {
        let start = Instant::now();
        let bridge_home = root.to_owned();
        Self {
            l2_open: false,
            runner,
            snapshot_read: None,
            guard_windows_reader: false,
            stuck_readers: Arc::new(|| None),
            share: None,
            inference_probe: None,
            bridge_probe: Arc::new(move |now| {
                crate::nisi_v02::probe_nisi_v02_bridge(
                    &Value::Float(now),
                    &bridge_home,
                    None,
                    &Value::Float(2.0),
                )
                .map_err(|error| Error::new(error.code, error.message))
            }),
            pc_llm: None,
            sleep: None,
            clock: Arc::new(wall_time),
            monotonic: Arc::new(move || start.elapsed().as_secs_f64()),
            readiness_path: root.join(".local/state/codemode-launcher/readiness.json"),
            nisi_pending_path: root.join(".local/state/codemode-nisi/pending.json"),
            router_lock_path: None,
            fix_journal_path: None,
            lms_ps: None,
            loopback_sockets: None,
            verified_listener: Arc::new(|| None),
            local: Arc::new(UnavailableRuntime),
        }
    }

    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn production(root: &Path) -> Self {
        Self::production_with_runtime(root, Arc::new(system_runtime()))
    }

    // online_code_repair.py: def _runtime_sources()
    /// Supply a local telemetry runner with its own status cache. Explicit
    /// owner actions still use the native CLI and its ownership checks.
    pub fn production_with_local_runner(
        root: &Path,
        run: impl Fn(&CommandSpec) -> CommandOutcome + Send + Sync + 'static,
    ) -> Self {
        Self::production_with_runtime(root, Arc::new(NativeRuntime::injected(run)))
    }

    // online_code_repair.py: def __init__(self, runner, **options)
    fn production_with_runtime(root: &Path, local: Arc<dyn LocalRuntime>) -> Self {
        let root = root.to_path_buf();
        let home = home();
        Self {
            guard_windows_reader: true,
            stuck_readers: Arc::new(windows_worker_stuck_readers),
            share: Some(Arc::new(ShareControl::default())),
            inference_probe: Some(Arc::new(move || windows_inference_probe(&root))),
            pc_llm: Some(home.join("bin/pc-llm")),
            router_lock_path: Some(home.join(".local/state/codemode-router/owner.lock")),
            fix_journal_path: Some(home.join(".local/state/inference-monitor/fix-journal.jsonl")),
            lms_ps: Some(Arc::new(lms_ps_listing)),
            loopback_sockets: Some(Arc::new(loopback_api_sockets)),
            verified_listener: Arc::new(|| {
                verified_direct_endpoint().map(|(host, port, listener)| (host, port, listener.0))
            }),
            local,
            ..Self::scripted(&home, Arc::new(launcher_runner))
        }
    }

    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn set_l2_open(&mut self, value: &Value) -> Result<()> {
        let Value::Bool(open) = value else {
            return Err(Error::new("VALUEERROR", "L2-open flag must be boolean"));
        };
        self.l2_open = *open;
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
enum WorkerState {
    Idle,
    Running,
    Finished,
    Stopped,
}

struct State {
    operation_id: u64,
    worker: Option<std::thread::ThreadId>,
    payload: Value,
}

impl State {
    // online_code_repair.py: def _transition(self, event, **kwargs)
    fn new() -> Self {
        Self {
            operation_id: 0,
            worker: None,
            payload: Value::object(vec![
                ("status", Value::string("idle")),
                ("message", Value::string("No check requested yet.")),
                ("steps", Value::Array(vec![])),
                ("operationId", Value::integer(0)),
                ("action", Value::Null),
            ]),
        }
    }

    // online_code_repair.py: def _worker_state(self)
    fn worker_state(&self, owner: &OwnerChildren) -> WorkerState {
        if owner.is_cancelled() {
            return WorkerState::Stopped;
        }
        match text(field(&self.payload, "status")) {
            Some("idle") => WorkerState::Idle,
            Some("running") => WorkerState::Running,
            _ => WorkerState::Finished,
        }
    }

    // online_code_repair.py: def _transition(self, event, **kwargs)
    fn settle(&mut self, status: &str, message: &str) {
        self.payload.set("status", Value::string(status));
        self.payload.set("message", Value::string(message));
    }

    // online_code_repair.py: def _transition_requested(self, action)
    fn start(&mut self, action: &str) {
        self.operation_id += 1;
        let message = match action {
            "readiness" => "Invoking the computer-wide readiness entry.",
            "fix-all" => "Checking local runtime, Nisi Inference and the Windows route under their owner guards.",
            "fix-nisi" => "Checking the router, Nisi owner and model server before any Nisi recovery.",
            other if other.starts_with("fix-") => "Checking the selected inference scope.",
            "headless-on" => "Probing the PC before turning headless on.",
            "headless-off" => "Turning PC headless off.",
            _ => "Checking router and host owner state.",
        };
        self.payload = Value::object(vec![
            ("status", Value::string("running")),
            ("message", Value::string(message)),
            ("steps", Value::Array(vec![])),
            ("operationId", Value::integer(self.operation_id.into())),
            ("action", Value::string(action)),
        ]);
    }
}

#[derive(Clone)]
pub struct OnlineCodeRepair {
    options: Arc<Options>,
    owner_children: Arc<OwnerChildren>,
    state: Arc<Mutex<State>>,
    finished: Arc<Condvar>,
    inference_started: Arc<AtomicBool>,
    last_windows_reason: Arc<Mutex<Option<String>>>,
}

impl OnlineCodeRepair {
    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn new(options: Options) -> Self {
        Self {
            options: Arc::new(options),
            owner_children: Arc::new(OwnerChildren::default()),
            state: Arc::new(Mutex::new(State::new())),
            finished: Arc::new(Condvar::new()),
            inference_started: Arc::new(AtomicBool::new(false)),
            last_windows_reason: Arc::new(Mutex::new(None)),
        }
    }

    // online_code_repair.py: def read(self)
    fn snapshot(&self) -> Value {
        self.options
            .snapshot_read
            .as_ref()
            .map_or(Value::Null, |read| read())
    }

    // online_code_repair.py: def read(self)
    pub fn read(&self) -> Value {
        self.read_with(|| Ok::<_, std::convert::Infallible>(self.snapshot()))
            .unwrap_or_else(|never| match never {})
    }

    // online_code_repair.py: def read(self)
    pub(crate) fn read_with<E>(
        &self,
        read: impl FnOnce() -> std::result::Result<Value, E>,
    ) -> std::result::Result<Value, E> {
        let state = self.state.lock().expect("repair state");
        if text(field(&state.payload, "reasonCode")) == Some("l2_closed") {
            Ok(read_only_diagnosis(
                text(field(&state.payload, "action")),
                &read()?,
                (self.options.clock)(),
            ))
        } else {
            Ok(state.payload.clone())
        }
    }

    // online_code_repair.py: def request(self)
    pub fn request(&self) -> Value {
        self.request_action("check-and-repair", || Ok(self.snapshot()))
            .unwrap_or_else(|_| self.read())
    }

    // online_code_repair.py: def request_entry(self)
    pub fn request_entry(&self) -> Value {
        self.request_action("readiness", || Ok(self.snapshot()))
            .unwrap_or_else(|_| self.read())
    }

    // online_code_repair.py: def request_fix(self, scope)
    pub fn request_fix(&self, scope: &str) -> Result<Value> {
        self.request_fix_with(scope, || Ok(self.snapshot()))
    }

    // online_code_repair.py: def request_fix(self, scope)
    pub(crate) fn request_fix_with(
        &self,
        scope: &str,
        read: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        if !FIX_SCOPES.contains(&scope) {
            return Err(Error::new("VALUEERROR", "invalid inference repair scope"));
        }
        self.request_action(&format!("fix-{scope}"), read)
    }

    // online_code_repair.py: def request_headless(self, action)
    pub fn request_headless(&self, action: &str) -> Result<Value> {
        self.request_headless_with(action, || Ok(self.snapshot()))
    }

    // online_code_repair.py: def request_headless(self, action)
    pub(crate) fn request_headless_with(
        &self,
        action: &str,
        read: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        if !matches!(action, "on" | "off") {
            return Err(Error::new("VALUEERROR", "invalid headless action"));
        }
        self.request_action(&format!("headless-{action}"), read)
    }

    // online_code_repair.py: def _request(self, action)
    fn request_action(&self, action: &str, read: impl FnOnce() -> Result<Value>) -> Result<Value> {
        let mut state = self.state.lock().expect("repair state");
        if !self.options.l2_open {
            state.payload = read_only_diagnosis(Some(action), &read()?, (self.options.clock)());
        } else if matches!(
            state.worker_state(&self.owner_children),
            WorkerState::Idle | WorkerState::Finished
        ) {
            self.inference_started.store(false, Ordering::Release);
            state.start(action);
            let id = state.operation_id;
            let controller = self.clone();
            let action = action.to_owned();
            let worker = std::thread::Builder::new()
                .name("online-code-repair".into())
                .spawn(move || {
                    controller.work(id, &action);
                });
            match worker {
                Ok(worker) => state.worker = Some(worker.thread().id()),
                Err(error) => {
                    state.worker = None;
                    state.settle(
                        "error",
                        "Repair worker could not start; no maintenance action was run.",
                    );
                    return Err(Error::new("RUNTIMEERROR", error.to_string()));
                }
            }
        }
        Ok(state.payload.clone())
    }

    // online_code_repair.py: def _transition_cancel_requested(self, groups_stopped)
    fn cancelled_message(&self, action: &str, groups_stopped: bool, requested: bool) -> String {
        let message = match action {
            "headless-on" if requested => "Monitor stopped while pc-llm was probing the PC; check the headless switch \
                    before retrying.",
            "fix-nisi" => FIX_NISI_CANCELLED,
            "fix-all" => FIX_ALL_CANCELLED,
            "fix-route" | "fix-both" => FIX_ROUTE_CANCELLED,
            _ if self.inference_started.load(Ordering::Acquire) => FIX_ROUTE_CANCELLED,
            _ if groups_stopped => return "Monitor stopped before this check completed. No model inference was run.".into(),
            _ => return "Monitor stopped; an owner process group could not be confirmed terminated. \
                    Inspect owner processes before retrying. No model inference was run.".into(),
        };
        if groups_stopped {
            message.into()
        } else {
            format!("{message} An owner process group could not be confirmed terminated.")
        }
    }

    // online_code_repair.py: def cancel(self)
    pub fn cancel(&self) {
        let stopped = self.owner_children.cancel();
        let mut state = self.state.lock().expect("repair state");
        if text(field(&state.payload, "status")) == Some("running") {
            let action = text(field(&state.payload, "action")).expect("running action");
            let message = self.cancelled_message(action, stopped, true);
            state.settle("needs-action", &message);
        }
    }

    // online_code_repair.py: def join(self, timeout)
    pub fn join(&self, timeout: f64) -> bool {
        let state = self.state.lock().expect("repair state");
        let Some(id) = state.worker else { return true };
        if id == std::thread::current().id() {
            return true;
        }
        let (state, _) = self
            .finished
            .wait_timeout_while(state, Duration::from_secs_f64(timeout.max(0.0)), |state| {
                state.worker == Some(id)
            })
            .expect("wait for worker");
        state.worker != Some(id)
    }

    // online_code_repair.py: def _raise_if_cancelled(owner)
    fn check_cancelled(&self) -> Result<()> {
        raise_if_cancelled(Some(&self.owner_children))
    }

    // online_code_repair.py: def _pause(self, seconds)
    fn pause(&self, seconds: f64) -> Result<()> {
        self.check_cancelled()?;
        if let Some(sleep) = &self.options.sleep {
            sleep(seconds)
        } else {
            self.owner_children.wait(seconds)
        }
        self.check_cancelled()
    }

    // online_code_repair.py: def _step(self, name, result, **identities)
    fn step(&self, name: &str, result: &str, identities: &[(&str, &str)]) {
        let mut step = Value::object(vec![
            ("name", Value::string(name)),
            ("result", Value::string(result)),
        ]);
        for (key, value) in identities {
            step.set(key, Value::string(value));
        }
        let mut state = self.state.lock().expect("repair state");
        let Value::Object(fields) = &mut state.payload else {
            panic!("repair payload")
        };
        let (_, Value::Array(steps)) = fields
            .iter_mut()
            .find(|(k, _)| k == "steps")
            .expect("steps")
        else {
            panic!("steps array")
        };
        steps.push(step);
    }

    // online_code_repair.py: def _require_l2(self)
    fn require_l2(&self) -> Result<()> {
        if !self.options.l2_open {
            let diagnosis = read_only_diagnosis(None, &Value::Null, wall_time());
            return Err(Error::stop(
                "needs-action",
                text(field(&diagnosis, "message")).expect("diagnosis"),
            ));
        }
        Ok(())
    }

    // online_code_repair.py: def _prove_windows_inference(self)
    fn begin_inference(&self) -> Result<()> {
        let _state = self.state.lock().expect("repair state");
        self.check_cancelled()?;
        self.inference_started.store(true, Ordering::Release);
        Ok(())
    }

    // telemetry.py: def hold_windows_worker_probe(timeout)
    fn hold_windows_worker_probe(
        &self,
        force: bool,
    ) -> Option<crate::telemetry_windows_worker_live::WindowsWorkerHold> {
        if !self.options.guard_windows_reader && !force {
            return None;
        }
        Some(crate::telemetry_windows_worker_live::hold_windows_worker_probe())
    }

    // telemetry.py: def _windows_worker_reader_blocked()
    fn windows_worker_reader_blocked(&self) -> bool {
        crate::telemetry_windows_worker_live::reader_blocked((self.options.stuck_readers)())
    }

    // online_code_repair.py: def _runner(self, args, data, timeout)
    fn runner(&self, args: &[&str], data: Option<&[u8]>, timeout: f64) -> Result<CommandResult> {
        self.require_l2()?;
        (self.options.runner)(args, data, timeout)
    }

    // online_code_repair.py: def _call(self, args, *, data=None, timeout=12)
    fn call(&self, args: &[&str], data: Option<&[u8]>, timeout: f64) -> Result<(i32, Value)> {
        self.require_l2()?;
        self.check_cancelled()?;
        let windows_io = self.options.guard_windows_reader
            && [
                WINDOWS_STATUS,
                WINDOWS_RECONCILE,
                READINESS,
                ENTRY_READINESS,
            ]
            .contains(&args);
        let gate = if windows_io {
            let lock = WINDOWS_WORKER_IO_LOCK.try_lock().map_err(|_| {
                self.step("windows-preflight", "paused", &[]);
                Error::stop(
                    "needs-action",
                    "SharedChami worker status is already being read; wait for that bounded \
                    check before retrying.",
                )
            })?;
            if self.windows_worker_reader_blocked() {
                self.step("windows-preflight", "paused", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "SharedChami worker status could not be read; check the mounted connection \
                    before retrying.",
                ));
            }
            Some(lock)
        } else {
            None
        };
        let reply = self.runner(args, data, timeout)?;
        drop(gate);
        let value = if args == READINESS {
            Value::object(vec![])
        } else {
            decode(&reply.stdout)?
        };
        Ok((reply.returncode, value))
    }

    // online_code_repair.py: def _work(self, operation_id, action)
    fn dispatch(&self, action: &str) -> Outcome {
        self.check_cancelled()?;
        let started_at = wall_time();
        match action {
            "readiness" => {
                let _hold = self.hold_windows_worker_probe(false);
                self.check_entry(started_at)
            }
            "fix-local" => self.fix_local_runtime(),
            "fix-all" | "fix-both" => self.fix_combined(started_at, action == "fix-all"),
            "fix-route" | "check-and-repair" => {
                self.check_and_repair(started_at, action == "fix-route")
            }
            "fix-nisi" => self.fix_nisi(),
            "headless-on" | "headless-off" => self.headless(&action[9..]),
            _ => Err(Error::new("VALUEERROR", "unsupported maintenance action")),
        }
    }

    // online_code_repair.py: def _work(self, operation_id, action)
    fn work(&self, id: u64, action: &str) {
        let (status, message) =
            crate::catch_panic(|| self.run_action(id, action)).unwrap_or_else(|_| {
                (
                    "error",
                    "Repair interrupted. Inspect owner state before retrying.".into(),
                )
            });
        let mut state = self.state.lock().expect("repair state");
        if state.operation_id == id && !self.owner_children.is_cancelled() {
            state.settle(status, &message);
        }
        state.worker = None;
        self.finished.notify_all();
    }

    fn run_action(&self, id: u64, action: &str) -> (&'static str, String) {
        let result = with_owner(self.owner_children.clone(), || self.dispatch(action));
        let (status, message) =
            match result {
                Ok(outcome) => outcome,
                Err(e) if e.code == "_CANCELLED" => {
                    ("needs-action", self.cancelled_message(action, true, false))
                }
                Err(Error {
                    status: Some(status),
                    message,
                    ..
                }) => (status, message),
                Err(error) => {
                    let message = match action {
                    _ if !error.is_status_failure() && error.code != "TYPEERROR" =>
                        "The repair check failed; inspect owner state before retrying.",
                    "fix-local" | "fix-both" =>
                        "A bounded inference check failed; no further action was attempted.",
                    "fix-all" =>
                        "A bounded Fix inference check failed; inspect the recorded steps, Nisi \
                    status and Windows owner state before retrying.",
                    "fix-nisi" =>
                        "A bounded Fix Nisi Inference check failed; no further action was \
                    attempted. The recorded steps show whether the launcher's recover ran.",
                    _ => "A bounded launcher check failed; no further action was attempted.",
                };
                    ("error", message.into())
                }
            };
        if matches!(action, "fix-nisi" | "fix-all") {
            self.journal_fix(id, action, status, &message)
        }
        (status, message)
    }
}
