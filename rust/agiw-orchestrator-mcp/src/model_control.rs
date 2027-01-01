mod cli;
mod inventory;
pub mod journal;

use crate::eci_fast_check::values::{get, s, text};
use crate::json::{PyStr, Value};
use crate::mem_guard_common::{int_in, number};
use crate::telemetry_inventory::valid_model_id;
pub use cli::*;
pub use inventory::*;
use journal::{DurableModelJournal, Identity, JournalError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(12);
pub type Outcome<T> = Result<T, ControlError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlError {
    pub status: Option<u16>,
    pub class: &'static str,
    pub message: PyStr,
}

impl ControlError {
    // model_control.py: def __init__(self, status: int, message: str)
    pub fn new(status: u16, message: impl Into<PyStr>) -> Self {
        Self {
            status: Some(status),
            class: "ControlError",
            message: message.into(),
        }
    }

    // model_control.py: def __init__(self)
    fn cancelled() -> Self {
        Self {
            class: "_Cancelled",
            ..Self::new(409, "Model operation was cancelled.")
        }
    }

    // model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
    pub fn exception(class: &'static str, message: impl Into<PyStr>) -> Self {
        Self {
            status: None,
            class,
            message: message.into(),
        }
    }

    // model_control.py: def __init__(self, status: int, message: str)
    pub fn code(&self) -> String {
        self.class.to_ascii_uppercase()
    }
}

pub struct Operation {
    identifier: String,
    action: String,
    model_id: String,
    model_key: String,
    automatic_unload: bool,
    unload_refused: AtomicBool,
    cancelled: AtomicBool,
    process: AtomicU32,
    attempted: AtomicBool,
    cleanup_failed: AtomicBool,
    group_signal_sent: AtomicBool,
    worker: OnceLock<JoinHandle<()>>,
}

impl Operation {
    // model_control.py: def __init__(self, identifier)
    pub fn new(id: Identity<'_>) -> Self {
        Self {
            identifier: id.operation_id.into(),
            action: id.action.into(),
            model_id: id.model_id.into(),
            model_key: id.model_key.into(),
            automatic_unload: false,
            unload_refused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            process: AtomicU32::new(0),
            attempted: AtomicBool::new(false),
            cleanup_failed: AtomicBool::new(false),
            group_signal_sent: AtomicBool::new(false),
            worker: OnceLock::new(),
        }
    }

    // model_control.py: def __init__(self, identifier)
    fn identity(&self) -> Identity<'_> {
        Identity {
            operation_id: &self.identifier,
            action: &self.action,
            model_id: &self.model_id,
            model_key: &self.model_key,
        }
    }

    // model_control.py: def check(self)
    pub fn check(&self) -> Outcome<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(ControlError::cancelled())
        } else {
            Ok(())
        }
    }

    // model_control.py: def register(self, process)
    fn register(&self, pid: u32) {
        self.process.store(pid, Ordering::Release);
        self.attempted.store(true, Ordering::Release);
    }

    // model_control.py: def cancel(self)
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(worker) = self.worker.get() {
            worker.thread().unpark();
        }
    }

    // model_control.py: def release(self, process)
    fn release(&self, pid: u32) {
        let _ = self
            .process
            .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    // model_control.py: def read(self)
    fn clean(&self) -> bool {
        self.process.load(Ordering::Acquire) == 0 && !self.cleanup_failed.load(Ordering::Acquire)
    }
}

pub type PlainRunner = dyn Fn(&str, &str) -> Outcome<()> + Send + Sync;
pub type DraftRunner = dyn Fn(&str, &str, &Value) -> Outcome<()> + Send + Sync;
pub type GuardExit = Box<dyn FnOnce() -> Outcome<()>>;
pub type ActionGuard = Box<dyn FnOnce() -> Outcome<GuardExit> + Send>;

// model_control.py: ModelControl.request(..., action_guard=None, automatic=False)
pub(crate) enum RequestSource {
    Explicit(Option<ActionGuard>),
    AutoUnload(ActionGuard),
}

pub enum Runner {
    Cli(Cli),
    Injected(Box<PlainRunner>),
}

pub struct Options {
    pub store: Box<dyn Fn() -> Outcome<Value> + Send + Sync>,
    pub runner: Runner,
    pub memory_config: Box<dyn Fn() -> Option<Value> + Send + Sync>,
    pub journal_path: Option<PathBuf>,
    pub dflash_runner: Option<Box<DraftRunner>>,
    pub now: Box<dyn Fn() -> f64 + Send + Sync>,
    pub verify_timeout: Duration,
}

impl Options {
    // model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
    pub fn new(store: impl Fn() -> Outcome<Value> + Send + Sync + 'static, runner: Runner) -> Self {
        Self {
            store: Box::new(store),
            runner,
            memory_config: Box::new(|| {
                let home = std::env::var_os("HOME")?;
                Some(memory_config(
                    &PathBuf::from(home).join(".config/agiw/mem-guard.json"),
                ))
            }),
            journal_path: None,
            dflash_runner: None,
            now: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("system clock")
                    .as_secs_f64()
            }),
            verify_timeout: VERIFY_TIMEOUT,
        }
    }
}

struct State {
    operation: Option<Arc<Operation>>,
    status: Value,
    journal: Option<DurableModelJournal>,
    durable_fault: Option<String>,
    generation: Option<u64>,
    recovery_started_at: f64,
}

impl State {
    // model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
    fn recover(&mut self, record: &Value) {
        self.generation = Some(generation(record));
        if get(record, "phase") != &s("pending") {
            return;
        }
        let saved = get(record, "operation");
        let operation = Operation::new(Identity {
            operation_id: text(get(saved, "operationId")),
            action: text(get(saved, "action")),
            model_id: text(get(saved, "modelId")),
            model_key: text(get(saved, "modelKey")),
        });
        operation.attempted.store(true, Ordering::Release);
        operation
            .cleanup_failed
            .store(!get(saved, "cleanupConfirmed").truthy(), Ordering::Release);
        self.operation = Some(Arc::new(operation));
        self.status.set("status", s("failed"));
        for name in ["operationId", "action", "modelId", "startedAt"] {
            self.status.set(name, get(saved, name).clone());
        }
        self.status.set(
            "message",
            s("Recovered an unconfirmed model operation; no command was repeated."),
        );
        let finished = saved
            .get("finishedAt")
            .filter(|v| v.truthy())
            .unwrap_or_else(|| get(saved, "startedAt"));
        self.status.set("finishedAt", finished.clone());
        self.status.set("settlement", s("unconfirmed"));
    }

    // model_control.py: def _worker_active(self)
    fn worker_active(&self) -> bool {
        self.operation
            .as_ref()
            .and_then(|op| op.worker.get())
            .is_some_and(|worker| !worker.is_finished())
    }

    // model_control.py: def _check_available(self)
    fn check_available(&self) -> Outcome<()> {
        if self.durable_fault.is_some() {
            return Err(ControlError::new(
                409,
                "Model operation journal is unavailable; no action can start.",
            ));
        }
        if get(&self.status, "status") == &s("running") || self.worker_active() {
            return Err(ControlError::new(
                409,
                "A model operation is already running.",
            ));
        }
        if get(&self.status, "settlement") == &s("unconfirmed") {
            return Err(ControlError::new(409,"The previous model operation is unconfirmed; reconcile fresh inventory before another operation."));
        }
        Ok(())
    }

    // model_control.py: def _selected_operation(self, operation_id)
    fn selected(&self, id: Option<&Value>) -> Outcome<Option<Arc<Operation>>> {
        if id.is_some_and(|id| get(&self.status, "operationId") != id) {
            return Err(ControlError::new(
                409,
                "The selected model operation is no longer current.",
            ));
        }
        Ok(self.operation.clone())
    }

    // model_control.py: def read(self)
    fn read(&self) -> Value {
        let mut result = self.status.clone();
        let op = self.operation.as_ref();
        result.set("workerActive", Value::Bool(self.worker_active()));
        result.set(
            "cleanupConfirmed",
            Value::Bool(self.durable_fault.is_none() && op.is_none_or(|op| op.clean())),
        );
        result.set("cleanupScope", s("cli-leader"));
        result.set(
            "groupSignalSent",
            Value::Bool(op.is_some_and(|op| op.group_signal_sent.load(Ordering::Acquire))),
        );
        if self.journal.is_some() {
            result.set(
                "durableJournal",
                Value::object(vec![
                    ("enabled", Value::Bool(true)),
                    ("blocked", Value::Bool(self.durable_fault.is_some())),
                    (
                        "reason",
                        self.durable_fault.as_deref().map_or(Value::Null, s),
                    ),
                    (
                        "generation",
                        self.generation
                            .map_or(Value::Null, |g| Value::integer(g.into())),
                    ),
                ]),
            );
        }
        result
    }
}

// model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
fn generation(record: &Value) -> u64 {
    int_in(record.get("generation"), 0, i64::MAX.into()).expect("validated journal generation")
        as u64
}

// model_control.py: def request(self, action, model_id, *, action_guard=None, speculative=None)
fn operation_id() -> Outcome<String> {
    let mut bytes = crate::urandom::bytes(16).map_err(|error| {
        let (_, message) = crate::mem_guard_common::io_error_parts(&error, None);
        ControlError::exception(crate::http::socket_class(&error), message)
    })?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone)]
pub struct ModelControl {
    options: Arc<Options>,
    state: Arc<Mutex<State>>,
}

impl ModelControl {
    // model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
    pub fn new(options: Options) -> Result<Self, JournalError> {
        let mut state = State {
            operation: None,
            journal: options
                .journal_path
                .as_ref()
                .map(DurableModelJournal::new)
                .transpose()?,
            durable_fault: None,
            generation: None,
            recovery_started_at: (options.now)(),
            status: Value::object(vec![
                ("status", s("idle")),
                ("operationId", Value::Null),
                ("action", Value::Null),
                ("modelId", Value::Null),
                ("message", s("No model operation has been requested.")),
                ("startedAt", Value::Null),
                ("finishedAt", Value::Null),
                ("settlement", s("not-started")),
                ("cancellationRequested", Value::Bool(false)),
            ]),
        };
        if let Some(journal) = &state.journal {
            match journal.read() {
                Ok(record) => state.recover(&record),
                Err(journal::OVERFLOW) => return Err(journal::OVERFLOW),
                Err(error) => {
                    state.durable_fault = Some(error.to_string());
                    state.status.set("status", s("failed"));
                    state.status.set("settlement", s("unconfirmed"));
                    state.status.set(
                        "message",
                        s(format!("Model operation journal is unavailable: {error}")),
                    );
                }
            }
        }
        Ok(Self {
            options: Arc::new(options),
            state: Arc::new(Mutex::new(state)),
        })
    }

    fn lock(&self) -> Outcome<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| ControlError::new(503, "Model control state is unknown."))
    }

    // model_control.py: def read(self)
    pub fn read(&self) -> Value {
        match self.lock() {
            Ok(state) => state.read(),
            Err(_) => Value::object(vec![
                ("status", s("unknown")),
                ("settlement", s("unconfirmed")),
                ("cleanupConfirmed", Value::Bool(false)),
            ]),
        }
    }

    // model_control.py: def cancel(self, operation_id=None)
    pub fn cancel(&self, operation_id: Option<&str>) -> Outcome<Value> {
        let mut state = self.lock()?;
        if let Some(op) = state.selected(operation_id.map(s).as_ref())? {
            if get(&state.status, "status") == &s("running")
                || op.cleanup_failed.load(Ordering::Acquire)
            {
                op.cancel();
                state.status.set("cancellationRequested", Value::Bool(true));
            }
        }
        drop(state);
        Ok(self.read())
    }

    // model_control.py: def join(self, timeout, *, operation_id=None)
    pub fn join(&self, timeout: &Value, operation_id: Option<&str>) -> Outcome<bool> {
        if matches!(timeout, Value::Integer(_))
            && number(Some(timeout)).is_some_and(f64::is_infinite)
        {
            return Err(ControlError::exception(
                "OverflowError",
                "int too large to convert to float",
            ));
        }
        let timeout = number(Some(timeout))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| {
                ControlError::exception("ValueError", "join timeout must be finite and nonnegative")
            })?;
        let op = self.lock()?.selected(operation_id.map(s).as_ref())?;
        let Some(worker) = op.as_ref().and_then(|op| op.worker.get()) else {
            return Ok(true);
        };
        if worker.thread().id() == thread::current().id() {
            return Ok(false);
        }
        if timeout >= i64::MAX as f64 / 1e9 {
            return Err(ControlError::exception(
                "OverflowError",
                "timestamp out of range for C PyTime_t",
            ));
        }
        let deadline = Instant::now() + Duration::from_secs_f64(timeout);
        while !worker.is_finished() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            thread::sleep(left.min(Duration::from_millis(1)));
        }
        Ok(true)
    }

    // model_control.py: def reconcile(self, operation_id)
    pub fn reconcile(&self, operation_id: &Value) -> Outcome<Value> {
        self.reconcile_with_store(operation_id, &self.options.store)
    }

    // model_control.py: def reconcile(self, operation_id)
    pub(crate) fn reconcile_with_store(
        &self,
        operation_id: &Value,
        read: impl FnOnce() -> Outcome<Value>,
    ) -> Outcome<Value> {
        if !operation_id.as_pystr().is_some_and(|id| !id.is_empty()) {
            return Err(ControlError::new(
                400,
                "An exact model operation ID is required to reconcile.",
            ));
        }
        let (op, before) = {
            let state = self.lock()?;
            if state.durable_fault.is_some() {
                return Err(ControlError::new(
                    409,
                    "Model operation journal is unavailable; manual recovery is required.",
                ));
            }
            let op = state.selected(Some(operation_id))?;
            if get(&state.status, "status") == &s("running") || state.worker_active() {
                return Err(ControlError::new(
                    409,
                    "The model operation is still running.",
                ));
            }
            if get(&state.status, "settlement") != &s("unconfirmed") {
                return Ok(state.status.clone());
            }
            let op = op.filter(|o| !o.cleanup_failed.load(Ordering::Acquire))
                .ok_or_else(|| ControlError::new(409,"Model command cleanup was not confirmed; inspect its owner before retrying."))?;
            (op, state.status.clone())
        };
        let snapshot = read()?;
        let mut state = self.lock()?;
        if !state
            .selected(Some(operation_id))?
            .is_some_and(|selected| Arc::ptr_eq(&selected, &op))
            || state.status != before
            || state.worker_active()
        {
            return Err(ControlError::new(
                409,
                "The model operation changed during reconciliation; retry its status read.",
            ));
        }
        let after = number(before.get("finishedAt")).expect("finished operation");
        if !inventory::reconcile_evidence(&snapshot, op.identity(), after, (self.options.now)())? {
            return Err(ControlError::new(
                409,
                "Fresh inventory has not confirmed the selected model operation.",
            ));
        }
        if let Some(journal) = &state.journal {
            if !positive_settlement(
                &snapshot,
                &op.action,
                &op.model_id,
                &op.model_key,
                after,
                (self.options.now)(),
            )? {
                return Err(ControlError::new(
                    409,
                    "Exact fresh inventory has not confirmed the selected model operation.",
                ));
            }
            let generation = state.generation.expect("admitted generation");
            let stamp = inventory_stamp(&snapshot);
            let sampled = number(Some(stamp)).expect("fresh sample");
            let saved = journal.read().and_then(|record| {
                DurableModelJournal::match_operation(&record, op.identity(), generation)?;
                Ok(record)
            });
            let confirmation = match saved {
                Ok(record) => {
                    let updated = number(get(&record, "operation").get("updatedAt"))
                        .expect("validated update time");
                    if sampled <= updated.max(state.recovery_started_at) {
                        return Err(ControlError::new(
                            409,
                            "A fresh post-restart model observation is required.",
                        ));
                    }
                    journal.confirm_recovered(
                        op.identity(),
                        generation,
                        stamp,
                        state.recovery_started_at,
                    )
                }
                Err(error) => Err(error),
            };
            if let Err(error) = confirmation {
                if error == journal::OVERFLOW {
                    return Err(ControlError::exception("OverflowError", error.0));
                }
                state.durable_fault = Some(error.to_string());
                return Err(ControlError::new(
                    409,
                    "Durable reconciliation failed; no new action can start.",
                ));
            }
        }
        state.status.set("settlement", s("confirmed"));
        state.status.set("message",s("The interrupted model operation is now confirmed by fresh inventory; no command was repeated."));
        drop(state);
        Ok(self.read())
    }

    // model_control.py: def request(self, action, model_id, *, action_guard=None, speculative=None)
    pub fn request(
        &self,
        action: &Value,
        model_id: &Value,
        guard: Option<ActionGuard>,
        speculative: Option<Value>,
    ) -> Outcome<Value> {
        self.request_with_store(
            action,
            model_id,
            RequestSource::Explicit(guard),
            speculative,
            None,
            &self.options.store,
        )
    }

    // model_control.py: def request(self, action, model_id, *, action_guard=None, speculative=None, automatic=False)
    pub(crate) fn request_with_store(
        &self,
        action: &Value,
        model_id: &Value,
        source: RequestSource,
        speculative: Option<Value>,
        reviewed_key: Option<&str>,
        read: impl FnOnce() -> Outcome<Value>,
    ) -> Outcome<Value> {
        self.lock()?.check_available()?;
        let snapshot = read()?;
        let selected = target(&snapshot, action, model_id, (self.options.now)())?;
        let action = text(action);
        let model_id = text(model_id);
        if action == "load" {
            memory_gate(&snapshot, selected, &self.options.memory_config)?;
        }
        let key = text(get(selected, "modelKey"));
        if reviewed_key.is_some_and(|reviewed| reviewed != key) {
            return Err(ControlError::new(
                409,
                "The model on this instance changed. Review the current model before unloading.",
            ));
        }
        let mut state = self.lock()?;
        state.check_available()?;
        let started = (self.options.now)();
        let mut operation = Operation::new(Identity {
            operation_id: &operation_id()?,
            action,
            model_id,
            model_key: key,
        });
        let guard = match source {
            RequestSource::Explicit(guard) => guard,
            RequestSource::AutoUnload(guard) => {
                operation.automatic_unload = action == "unload";
                Some(guard)
            }
        };
        let op = Arc::new(operation);
        if let Some(journal) = &state.journal {
            match journal.begin(op.identity(), started) {
                Ok(saved) => state.generation = Some(generation(&saved)),
                Err(error) => {
                    if error == journal::OVERFLOW {
                        return Err(ControlError::exception("OverflowError", error.0));
                    }
                    state.durable_fault = Some(error.to_string());
                    state.status.set("status", s("failed"));
                    state.status.set("settlement", s("unconfirmed"));
                    state.status.set(
                        "message",
                        s(format!("Durable model admission was refused: {error}")),
                    );
                    return Err(ControlError::new(
                        409,
                        "Durable model operation admission failed; no command was started.",
                    ));
                }
            }
        }
        state.operation = Some(op.clone());
        state.status = Value::object(vec![
            ("status", s("running")),
            ("operationId", s(&op.identifier)),
            ("action", s(action)),
            ("modelId", s(model_id)),
            (
                "message",
                s(format!(
                    "LM Studio {action} requested; checking current state."
                )),
            ),
            ("startedAt", Value::Float(started)),
            ("finishedAt", Value::Null),
            ("settlement", s("pending")),
            ("cancellationRequested", Value::Bool(false)),
        ]);
        let control = self.clone();
        let operation = op.clone();
        match thread::Builder::new()
            .spawn(move || control.work(&operation, guard, speculative.as_ref()))
        {
            Ok(worker) => op.worker.set(worker).expect("one worker per operation"),
            Err(_) => {
                let settlement = if state.journal.is_some() {
                    "unconfirmed"
                } else {
                    "not-started"
                };
                state.status.set("status", s("failed"));
                state.status.set("settlement", s(settlement));
                state
                    .status
                    .set("finishedAt", Value::Float((self.options.now)()));
                state.status.set(
                    "message",
                    s("Model operation worker could not start; durable admission remains held."),
                );
                return Err(ControlError::exception(
                    "RuntimeError",
                    "can't start new thread",
                ));
            }
        }
        Ok(state.status.clone())
    }

    // model_control.py: def run_plain_load(a, m)
    fn run_plain_load(&self, op: &Operation) -> Outcome<()> {
        match &self.options.runner {
            Runner::Cli(cli) => run_cli(cli, &op.action, &op.model_id, Some(op)),
            Runner::Injected(run) => {
                op.attempted.store(true, Ordering::Release);
                run(&op.action, &op.model_id)
            }
        }
    }

    // speculative_launch.py: def load_with_optional_draft(action, model_id, effective_config, *, run_plain, run_dflash=None)
    fn dispatch(&self, op: &Operation, speculative: Option<&Value>) -> Outcome<()> {
        if op.action == "load" {
            if let Some(config) = speculative.filter(|v| !matches!(v, Value::Null)) {
                if !matches!(config, Value::Object(_)) {
                    return Err(ControlError::exception(
                        "AttributeError",
                        format!(
                            "'{}' object has no attribute 'get'",
                            crate::inference_stats::type_name(config)
                        ),
                    ));
                }
                if get(config, "enabled").truthy()
                    && get(config, "backend") == &s("lmstudio-dflash")
                {
                    if let Some(run) = &self.options.dflash_runner {
                        if run(&op.action, &op.model_id, &draft_fields(config)).is_ok() {
                            return Ok(());
                        }
                    }
                }
            }
        }
        self.run_plain_load(op)
    }

    // model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
    fn run_and_verify(&self, op: &Operation, speculative: Option<&Value>) -> Outcome<Value> {
        op.check()?;
        let action = &op.action;
        let snapshot = (self.options.store)()?;
        let current = target(
            &snapshot,
            &s(action),
            &s(&op.model_id),
            (self.options.now)(),
        )
        .inspect_err(|error| {
            if action == "unload" && error.status.is_some() {
                op.unload_refused.store(true, Ordering::Release);
            }
        })?;
        if text(get(current, "modelKey")) != op.model_key {
            if action == "unload" {
                op.unload_refused.store(true, Ordering::Release);
            }
            return Err(ControlError::new(
                409,
                "Selected model identity changed before the action started.",
            ));
        }
        if action == "load" {
            memory_gate(&snapshot, current, &self.options.memory_config)?;
        }
        op.check()?;
        self.dispatch(op, speculative)?;
        op.check()?;
        let after = (self.options.now)();
        self.lock()?.status.set(
            "message",
            s(format!(
                "LM Studio {action} command completed; waiting for fresh inventory confirmation."
            )),
        );
        let deadline = Instant::now() + self.options.verify_timeout;
        while Instant::now() < deadline {
            op.check()?;
            let current = (self.options.store)()?;
            let positive = if self.options.journal_path.is_some() {
                positive_settlement(
                    &current,
                    action,
                    &op.model_id,
                    &op.model_key,
                    after,
                    (self.options.now)(),
                )?
            } else {
                observed(&current, action, &op.model_id, &op.model_key, after)?
            };
            if positive {
                op.check()?;
                return Ok(inventory_stamp(&current).clone());
            }
            thread::park_timeout(Duration::from_millis(250));
        }
        Err(ControlError::new(504,format!("LM Studio {action} command completed, but fresh inventory did not confirm the change.")))
    }

    // model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
    fn work(&self, op: &Operation, guard: Option<ActionGuard>, speculative: Option<&Value>) {
        let failed = |_| ControlError::exception("RuntimeError", "Model worker failed");
        let result = op.check().and_then(|()| {
            let exit = guard
                .map(|enter| crate::catch_panic(enter).map_err(failed)?)
                .transpose()
                .inspect_err(|error| {
                    if op.action == "unload" && error.status.is_some() {
                        op.unload_refused.store(true, Ordering::Release);
                    }
                })?;
            let result = crate::catch_panic(|| self.run_and_verify(op, speculative));
            if result.is_err() && !op.clean() {
                op.cleanup_failed.store(true, Ordering::Release);
            }
            if let Some(exit) = exit {
                crate::catch_panic(exit).map_err(failed)??;
            }
            result.map_err(failed)?
        });
        let Ok(mut state) = self.lock() else { return };
        let action = &op.action;
        let mut observed_at = result.as_ref().ok();
        let mut message = match &result {
            Ok(_) => format!("Model {action} confirmed by fresh LM Studio inventory.").into(),
            Err(e) if e.status.is_some() => e.message.clone(),
            Err(e)
                if matches!(
                    e.class,
                    "OSError"
                        | "FileNotFoundError"
                        | "PermissionError"
                        | "ConnectionError"
                        | "ConnectionAbortedError"
                        | "ConnectionRefusedError"
                        | "ConnectionResetError"
                        | "ChildProcessError"
                        | "FileExistsError"
                        | "NotADirectoryError"
                        | "IsADirectoryError"
                        | "InterruptedError"
                        | "BlockingIOError"
                        | "TimeoutError"
                        | "BrokenPipeError"
                        | "SubprocessError"
                        | "CalledProcessError"
                        | "TimeoutExpired"
                        | "ProcessLookupError"
                ) =>
            {
                format!("LM Studio {action} could not run: {}.", e.class).into()
            }
            Err(_) => format!("LM Studio {action} failed unexpectedly.").into(),
        };
        let cancelled = op.cancelled.load(Ordering::Acquire);
        if cancelled {
            observed_at = None;
            message = ControlError::cancelled().message;
        }
        let attempted = op.attempted.load(Ordering::Acquire);
        // model_control.py: ModelControl._work. Only the live worker has proof
        // of this refusal. Recovery must still treat pending as a possible dispatch.
        let mut refused = op.unload_refused.load(Ordering::Acquire) && !attempted;
        if let Some(journal) = &state.journal {
            let cleanup = attempted && op.clean() && matches!(self.options.runner, Runner::Cli(_));
            if observed_at.is_some() && !cleanup {
                observed_at = None;
                message =
                    "Model result was observed but command owner cleanup was not confirmed.".into();
            }
            let finished = (self.options.now)();
            let saved = match state.generation {
                Some(generation) if refused => {
                    journal.refuse_unload(op.identity(), generation, finished)
                }
                Some(generation) => {
                    journal.finish(op.identity(), generation, finished, cleanup, observed_at)
                }
                None => Err(JournalError("Missing admitted journal generation.")),
            };
            if let Err(error) = saved {
                state.durable_fault = Some(error.to_string());
                refused = false;
                observed_at = None;
                message =
                    "Durable model journal write failed; settlement remains unconfirmed.".into();
            }
        }
        let settlement = if observed_at.is_some() {
            "confirmed"
        } else if attempted || (state.journal.is_some() && !refused) {
            message
                .push_str(" LM Studio settlement is unconfirmed; no rollback or retry is claimed.");
            "unconfirmed"
        } else {
            if cancelled {
                message.push_str(" No LM Studio command was started.");
            }
            "not-started"
        };
        if op.cleanup_failed.load(Ordering::Acquire) {
            message.push_str(" The CLI process could not be confirmed terminated.");
        }
        let finished_at = (self.options.now)();
        state.status.set(
            "status",
            s(if observed_at.is_some() {
                "succeeded"
            } else {
                "failed"
            }),
        );
        state.status.set("message", Value::string(message));
        state.status.set("finishedAt", Value::Float(finished_at));
        state.status.set("settlement", s(settlement));
        state
            .status
            .set("cancellationRequested", Value::Bool(cancelled));
    }
}

// speculative_launch.py: def lmstudio_dflash_load_fields(effective_config)
pub(crate) fn draft_fields(config: &Value) -> Value {
    let field = |name: &str, value| {
        Value::object(vec![
            ("key", s(format!("llm.load.speculativeDecoding.{name}"))),
            ("value", value),
        ])
    };
    let mut names = [
        "draftDflashSidecar",
        "draftSimple",
        "draftMtp",
        "draftDspark",
        "draftDsparkSidecar",
        "draftMtpSidecar",
    ];
    if get(config, "type") == &s("draft-simple") {
        names.swap(0, 1);
    }
    let mut fields: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, name)| field(name, Value::Bool(i == 0)))
        .collect();
    if let Some(draft) = ["modelKey", "modelPath"]
        .into_iter()
        .map(|name| get(config, name))
        .find(|v| v.truthy())
    {
        fields.push(field("draftModel", draft.clone()));
    }
    Value::Array(fields)
}
