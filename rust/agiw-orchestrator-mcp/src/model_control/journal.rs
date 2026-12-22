use super::valid_model_id;
use crate::eci_fast_check::{fields, values::at};
use crate::json::{self, Value};
use crate::mem_guard_common::{int_in, number};
use crate::py_int::PyInt;
use crate::urandom::token_hex;
use agiw_posix_sys::{getuid, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::cmp::Ordering;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

pub(super) const OVERFLOW: JournalError = JournalError("int too large to convert to float");
const MAX_BYTES: usize = 4096;
const LOCK_ERROR: JournalError = JournalError("Journal lock is unavailable.");
const READ_ERROR: JournalError = JournalError("Journal cannot be read safely.");
const WRITE_ERROR: JournalError = JournalError("Durable journal write failed.");
const EXISTS: JournalError = JournalError("Existing journal cannot be reprovisioned.");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalError(pub &'static str);

impl JournalError {
    // durable_model_journal.py: def _validate(record)
    pub fn code(&self) -> &'static str {
        if *self == OVERFLOW {
            "OVERFLOWERROR"
        } else {
            "JOURNALERROR"
        }
    }
}

impl std::fmt::Display for JournalError {
    // model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for JournalError {}

type Outcome<T> = Result<T, JournalError>;

#[derive(Clone, Copy, Debug)]
pub struct Identity<'a> {
    pub operation_id: &'a str,
    pub action: &'a str,
    pub model_id: &'a str,
    pub model_key: &'a str,
}

#[derive(Debug)]
pub struct DurableModelJournal {
    path: PathBuf,
    lock_path: PathBuf,
}

// durable_model_journal.py: def _finite_time(value)
pub fn finite_time(value: &Value) -> Outcome<bool> {
    if !matches!(value, Value::Integer(_) | Value::Float(_)) {
        return Ok(false);
    }
    let n = crate::eci_fast_check::values::number(value).map_err(|_| OVERFLOW)?;
    Ok(n.is_finite() && n > 0.0)
}

// durable_model_journal.py: def _validate(record)
fn time_order(left: &Value, right: &Value) -> Ordering {
    let l = number(Some(left)).expect("valid time");
    let r = number(Some(right)).expect("valid time");
    if l != r || l < (1_u64 << 53) as f64 {
        return l.total_cmp(&r);
    }
    let exact = |value: &Value| match value {
        Value::Integer(digits) => PyInt::from_digits(false, digits),
        Value::Float(n) => PyInt::from_f64(*n),
        _ => unreachable!(),
    };
    exact(left).cmp(&exact(right))
}

// durable_model_journal.py: def _validate(record)
pub fn validate(record: &Value) -> Outcome<()> {
    fields(record, "schema generation phase operation")
        .map_err(|_| JournalError("Invalid journal envelope."))?;
    if at(record, "schema") != &Value::integer(1) {
        return Err(JournalError("Unsupported journal schema."));
    }
    let generation = int_in(record.get("generation"), 0, i64::MAX.into())
        .ok_or(JournalError("Invalid journal generation."))?;
    let operation = at(record, "operation");
    let phase = match at(record, "phase") {
        Value::String(phase)
            if matches!(
                phase.as_str(),
                Some("ready") | Some("pending") | Some("confirmed") | Some("not-started")
            ) =>
        {
            phase
        }
        _ => return Err(JournalError("Invalid journal phase.")),
    };
    if phase == "ready" {
        if operation != &Value::Null || generation != 0 {
            return Err(JournalError("Invalid ready journal."));
        }
        return Ok(());
    }
    fields(operation, "operationId action modelId modelKey startedAt updatedAt finishedAt cleanupConfirmed observedAt")
        .map_err(|_| JournalError("Invalid journal operation."))?;
    if !matches!(at(operation, "operationId").as_str(), Some(id) if id.len() == 32 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
    {
        return Err(JournalError("Invalid journal operation ID."));
    }
    if !matches!(at(operation, "action"), Value::String(action) if matches!(action.as_str(), Some("load") | Some("unload")))
    {
        return Err(JournalError("Invalid journal action."));
    }
    for key in ["modelId", "modelKey"] {
        if !matches!(at(operation, key), Value::String(id) if id.as_str().is_some_and(valid_model_id))
        {
            return Err(JournalError("Invalid journal model identity."));
        }
    }
    let started = at(operation, "startedAt");
    let updated = at(operation, "updatedAt");
    if !finite_time(started)? || !finite_time(updated)? {
        return Err(JournalError("Invalid journal time."));
    }
    if time_order(updated, started).is_lt() {
        return Err(JournalError("Journal time moved backward."));
    }
    let finished = at(operation, "finishedAt");
    if finished != &Value::Null
        && (!finite_time(finished)? || time_order(finished, started).is_lt())
    {
        return Err(JournalError("Invalid journal finish time."));
    }
    let Value::Bool(cleanup) = at(operation, "cleanupConfirmed") else {
        return Err(JournalError("Invalid cleanup evidence."));
    };
    let observed = at(operation, "observedAt");
    if observed != &Value::Null
        && (!finite_time(observed)? || !time_order(observed, started).is_gt())
    {
        return Err(JournalError("Invalid observation time."));
    }
    if phase == "confirmed" && (!cleanup || observed == &Value::Null) {
        return Err(JournalError(
            "Confirmed journal lacks cleanup or observation evidence.",
        ));
    }
    if phase == "not-started"
        && (generation == 0
            || at(operation, "action").as_str() != Some("unload")
            || finished == &Value::Null
            || !time_order(finished, updated).is_eq()
            || *cleanup
            || observed != &Value::Null)
    {
        return Err(JournalError("Invalid not-started unload record."));
    }
    Ok(())
}

impl DurableModelJournal {
    // durable_model_journal.py: def __init__(self, path: str | Path)
    pub fn new(path: impl Into<PathBuf>) -> Outcome<Self> {
        let path = path.into();
        if !path.is_absolute() {
            return Err(JournalError("Journal path must be absolute."));
        }
        if path.parent().is_none() {
            let root = crate::posix_path::pure(path.to_str().expect("root path"));
            panic!("VALUEERROR: PosixPath('{root}') has an empty name");
        }
        let path: PathBuf = path.components().collect();
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        Ok(Self {
            path,
            lock_path: PathBuf::from(lock_path),
        })
    }

    // durable_model_journal.py: def _check_parent(self)
    fn check_parent(&self) -> Outcome<()> {
        let parent = self
            .path
            .parent()
            .ok_or(JournalError("Journal directory is unavailable."))?;
        let info = fs::symlink_metadata(parent)
            .map_err(|_| JournalError("Journal directory is unavailable."))?;
        if !info.is_dir() || info.uid() != getuid() || info.mode() & 0o022 != 0 {
            return Err(JournalError(
                "Journal directory is not private to this user.",
            ));
        }
        Ok(())
    }

    // durable_model_journal.py: def _check_file(fd)
    fn check_file(info: &Metadata) -> Outcome<()> {
        if !info.is_file()
            || info.uid() != getuid()
            || info.mode() & 0o077 != 0
            || info.nlink() != 1
        {
            return Err(JournalError("Journal file is not a private regular file."));
        }
        Ok(())
    }

    // durable_model_journal.py: def _locked(self, *, provision_lock=False)
    fn locked(&self, provision_lock: bool) -> Outcome<File> {
        self.check_parent()?;
        let lock = File::options()
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .create_new(provision_lock)
            .open(&self.lock_path)
            .map_err(|_| LOCK_ERROR)?;
        let info = lock.metadata().map_err(|_| LOCK_ERROR)?;
        Self::check_file(&info)?;
        lock.lock().map_err(|_| LOCK_ERROR)?;
        if fs::symlink_metadata(&self.lock_path)
            .map_err(|_| LOCK_ERROR)?
            .ino()
            != info.ino()
        {
            return Err(JournalError("Journal lock identity changed."));
        }
        Ok(lock)
    }

    // durable_model_journal.py: def _read_locked(self)
    fn read_locked(&self) -> Outcome<Value> {
        let file = File::options()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(&self.path)
            .map_err(|error| match error.kind() {
                ErrorKind::NotFound => JournalError(
                    "Journal is missing; explicit clean-install provisioning is required.",
                ),
                _ => READ_ERROR,
            })?;
        Self::check_file(&file.metadata().map_err(|_| READ_ERROR)?)?;
        Self::read_record(file)
    }

    // durable_model_journal.py: def _read_locked(self)
    pub fn read_record(file: impl Read) -> Outcome<Value> {
        let mut buf = [0; MAX_BYTES + 1];
        let mut file = file;
        let size = loop {
            match file.read(&mut buf) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                result => break result.map_err(|_| READ_ERROR)?,
            }
        };
        drop(file);
        let raw = &buf[..size];
        if raw.len() > MAX_BYTES {
            return Err(JournalError("Journal exceeds the safety limit."));
        }
        let text = std::str::from_utf8(raw).map_err(|_| JournalError("Journal is corrupt."))?;
        let record = json::decode_journal(text).map_err(|code| match code {
            "OBJECT_PAIRS_HOOK" => JournalError("Duplicate journal key."),
            "PARSE_CONSTANT" => JournalError("Non-finite journal number."),
            "JSONDECODEERROR" | "VALUEERROR" => JournalError("Journal is corrupt."),
            _ => panic!("unexpected journal decode error {code}"),
        })?;
        validate(&record)?;
        Ok(record)
    }

    // durable_model_journal.py: def read(self)
    pub fn read(&self) -> Outcome<Value> {
        let _lock = self.locked(false)?;
        self.read_locked()
    }

    // durable_model_journal.py: def _write_locked(self, record)
    fn write_locked(&self, record: &Value) -> Outcome<()> {
        validate(record)?;
        let data = json::dumps(record, json::DUMPS_COMPACT_SORTED);
        if data.len() > MAX_BYTES {
            return Err(JournalError("Journal record exceeds the safety limit."));
        }
        let mut temp = self.path.as_os_str().to_owned();
        temp.push(format!(".{}.tmp", token_hex(16).map_err(|_| WRITE_ERROR)?));
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(&temp)
            .map_err(|_| WRITE_ERROR)?;
        let install = || {
            file.write_all(data.as_bytes())
                .map_err(|error| match error.kind() {
                    ErrorKind::WriteZero => JournalError("Journal write made no progress."),
                    _ => WRITE_ERROR,
                })?;
            file.sync_all().map_err(|_| WRITE_ERROR)?;
            drop(file);
            fs::rename(&temp, &self.path).map_err(|_| WRITE_ERROR)
        };
        if let Err(error) = install() {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        File::options()
            .read(true)
            .custom_flags(O_DIRECTORY)
            .open(self.path.parent().expect("checked parent"))
            .and_then(|directory| directory.sync_all())
            .map_err(|_| WRITE_ERROR)
    }

    // durable_model_journal.py: def provision_new(self)
    pub fn provision_new(&self) -> Outcome<()> {
        self.check_parent()?;
        match fs::symlink_metadata(&self.path) {
            Ok(_) => return Err(EXISTS),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(_) => {
                return Err(JournalError(
                    "Existing journal state cannot be inspected safely.",
                ))
            }
        }
        let _lock = self.locked(true)?;
        if self.path.exists() || self.path.is_symlink() {
            return Err(EXISTS);
        }
        self.write_locked(&Value::object(vec![
            ("schema", Value::integer(1)),
            ("generation", Value::integer(0)),
            ("phase", Value::string("ready")),
            ("operation", Value::Null),
        ]))
    }

    // durable_model_journal.py: def begin(self, *, operation_id, action, model_id, model_key, started_at)
    pub fn begin(&self, id: Identity<'_>, started_at: f64) -> Outcome<Value> {
        self.begin_value(id, Value::Float(started_at))
    }

    // durable_model_journal.py: def begin(self, *, operation_id, action, model_id, model_key, started_at)
    pub fn begin_value(&self, id: Identity<'_>, started_at: Value) -> Outcome<Value> {
        let _lock = self.locked(false)?;
        let before = self.read_locked()?;
        if at(&before, "phase") == &Value::string("pending") {
            return Err(JournalError("A previous model operation is unconfirmed."));
        }
        let generation =
            int_in(before.get("generation"), 0, i64::MAX.into()).expect("validated generation");
        let operation = Value::object(vec![
            ("operationId", Value::string(id.operation_id)),
            ("action", Value::string(id.action)),
            ("modelId", Value::string(id.model_id)),
            ("modelKey", Value::string(id.model_key)),
            ("startedAt", started_at.clone()),
            ("updatedAt", started_at),
            ("finishedAt", Value::Null),
            ("cleanupConfirmed", Value::Bool(false)),
            ("observedAt", Value::Null),
        ]);
        let record = Value::object(vec![
            ("schema", Value::integer(1)),
            ("generation", Value::integer(generation + 1)),
            ("phase", Value::string("pending")),
            ("operation", operation),
        ]);
        self.write_locked(&record)?;
        Ok(record)
    }

    // durable_model_journal.py: def _match(record, *, operation_id, action, model_id, model_key, generation)
    pub fn match_operation(record: &Value, id: Identity<'_>, generation: u64) -> Outcome<()> {
        let op = at(record, "operation");
        if at(record, "phase") != &Value::string("pending")
            || !crate::fleet_state::equal(
                at(record, "generation"),
                &Value::integer(generation.into()),
            )
            || at(op, "operationId") != &Value::string(id.operation_id)
            || at(op, "action") != &Value::string(id.action)
            || at(op, "modelId") != &Value::string(id.model_id)
            || at(op, "modelKey") != &Value::string(id.model_key)
        {
            return Err(JournalError("Exact journal operation identity changed."));
        }
        Ok(())
    }

    // durable_model_journal.py: DurableModelJournal.refuse_unload
    pub(super) fn refuse_unload(
        &self,
        id: Identity<'_>,
        generation: u64,
        finished_at: f64,
    ) -> Outcome<Value> {
        let _lock = self.locked(false)?;
        let mut record = self.read_locked()?;
        Self::match_operation(&record, id, generation)?;
        let mut op = at(&record, "operation").clone();
        if at(&op, "finishedAt") != &Value::Null
            || !time_order(at(&op, "updatedAt"), at(&op, "startedAt")).is_eq()
        {
            return Err(JournalError("Pending operation was already updated."));
        }
        op.set("finishedAt", Value::Float(finished_at));
        op.set("updatedAt", Value::Float(finished_at));
        record.set("operation", op);
        record.set("phase", Value::string("not-started"));
        self.write_locked(&record)?;
        Ok(record)
    }

    // durable_model_journal.py: def finish(self, *, operation_id, action, model_id, model_key, generation, finished_at, cleanup_confirmed, observed_at=None)
    pub fn finish(
        &self,
        id: Identity<'_>,
        generation: u64,
        finished_at: f64,
        cleanup_confirmed: bool,
        observed_at: Option<&Value>,
    ) -> Outcome<Value> {
        self.finish_value(
            id,
            generation,
            Value::Float(finished_at),
            Value::Bool(cleanup_confirmed),
            observed_at,
        )
    }

    // durable_model_journal.py: def finish(self, *, operation_id, action, model_id, model_key, generation, finished_at, cleanup_confirmed, observed_at=None)
    pub fn finish_value(
        &self,
        id: Identity<'_>,
        generation: u64,
        finished: Value,
        cleanup: Value,
        observed_at: Option<&Value>,
    ) -> Outcome<Value> {
        let _lock = self.locked(false)?;
        let mut record = self.read_locked()?;
        Self::match_operation(&record, id, generation)?;
        let mut op = at(&record, "operation").clone();
        if !finite_time(&finished)? || time_order(&finished, at(&op, "startedAt")).is_lt() {
            return Err(JournalError("Invalid finish time."));
        }
        let Value::Bool(cleanup_confirmed) = cleanup else {
            return Err(JournalError("Invalid cleanup evidence."));
        };
        let observed_at = observed_at.filter(|v| **v != Value::Null);
        if observed_at.is_some() && !cleanup_confirmed {
            return Err(JournalError(
                "Observation cannot confirm without owner cleanup.",
            ));
        }
        if !time_order(&finished, at(&op, "updatedAt")).is_lt() {
            op.set("updatedAt", finished.clone());
        }
        op.set("finishedAt", finished);
        op.set("cleanupConfirmed", Value::Bool(cleanup_confirmed));
        op.set("observedAt", observed_at.cloned().unwrap_or(Value::Null));
        record.set("operation", op);
        if observed_at.is_some() {
            record.set("phase", Value::string("confirmed"));
        }
        self.write_locked(&record)?;
        Ok(record)
    }

    // durable_model_journal.py: def confirm_recovered(self, *, operation_id, action, model_id, model_key, generation, observed_at, recovery_started_at)
    pub fn confirm_recovered(
        &self,
        id: Identity<'_>,
        generation: u64,
        observed_at: &Value,
        recovery_started_at: f64,
    ) -> Outcome<Value> {
        self.confirm_recovered_value(
            id,
            generation,
            observed_at,
            &Value::Float(recovery_started_at),
        )
    }

    // durable_model_journal.py: def confirm_recovered(self, *, operation_id, action, model_id, model_key, generation, observed_at, recovery_started_at)
    pub fn confirm_recovered_value(
        &self,
        id: Identity<'_>,
        generation: u64,
        observed_at: &Value,
        recovery_started_at: &Value,
    ) -> Outcome<Value> {
        let _lock = self.locked(false)?;
        let mut record = self.read_locked()?;
        Self::match_operation(&record, id, generation)?;
        let mut op = at(&record, "operation").clone();
        if at(&op, "cleanupConfirmed") != &Value::Bool(true)
            || at(&op, "finishedAt") == &Value::Null
        {
            return Err(JournalError(
                "Original worker cleanup was not durably confirmed.",
            ));
        }
        let observed = observed_at.clone();
        if !finite_time(&observed)?
            || !finite_time(recovery_started_at)?
            || !time_order(&observed, at(&op, "updatedAt")).is_gt()
            || !time_order(&observed, recovery_started_at).is_gt()
        {
            return Err(JournalError(
                "A fresh post-restart observation is required.",
            ));
        }
        op.set("observedAt", observed.clone());
        op.set("updatedAt", observed);
        record.set("operation", op);
        record.set("phase", Value::string("confirmed"));
        self.write_locked(&record)?;
        Ok(record)
    }
}

#[test]
// durable_model_journal.py: DurableModelJournal.refuse_unload and _match
fn refusal_requires_the_exact_untouched_admission() -> Result<(), Box<dyn std::error::Error>> {
    let home = crate::urandom::mkdtemp("refusal-").map_err(|(_, e)| std::io::Error::other(e))?;
    let journal = DurableModelJournal::new(home.join("journal"))?;
    let id = Identity {
        operation_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        action: "unload",
        model_id: "publisher/model",
        model_key: "publisher/model",
    };
    journal.provision_new()?;
    journal.begin(id, 100.0)?;
    let started = journal.read()?;
    let other = Identity {
        model_id: "other/model",
        ..id
    };
    assert!(journal.refuse_unload(other, 1, 101.0).is_err());
    assert!(journal.refuse_unload(id, 2, 101.0).is_err());
    assert_eq!(journal.read()?, started);
    journal.finish(id, 1, 101.0, true, None)?;
    let pending = journal.read()?;
    assert_eq!(
        journal.refuse_unload(id, 1, 102.0),
        Err(JournalError("Pending operation was already updated."))
    );
    assert_eq!(journal.read()?, pending);
    fs::remove_dir_all(home)?;
    Ok(())
}
