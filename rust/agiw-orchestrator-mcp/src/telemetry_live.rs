use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::python_str::{decimal_value, isspace, lstrip, splitlines, strip, universal_newlines};
use crate::telemetry::{lsof_pid, parse_lsof};
use crate::telemetry_inventory::{
    merge_cli_rows, parse_lms_detailed, parse_lms_server_status, LmsFailure,
};
use crate::telemetry_records::{finite, json_object, TelemetryError};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, PipeReader, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, LazyLock, Mutex, TryLockError};
use std::time::{Duration, Instant};

const ROUTER_READ_RETRIES: usize = 3;
const ROUTER_READ_RETRY: Duration = Duration::from_millis(20);
const ROUTER_SCAN: usize = 4096;
const ROUTER_NOTE_MAX: usize = 4096;
const ROUTER_LSOF_MAX: usize = 65_536;
const MAX_CLI: usize = 512 * 1024;
const LMS_STATUS_MAX: usize = 4096;
const LMS_STATUS_RETRY: f64 = 60.0;
const LMS_COMMAND_TIMEOUT: Duration = Duration::from_secs(1);
const LMSTUDIO_PROCESS_MAX: usize = 1_048_576;
pub(crate) const LMSTUDIO_NOT_RUNNING: TelemetryError = TelemetryError("_LMSTUDIONOTRUNNINGERROR");
pub(crate) const LMSTUDIO_UNKNOWN: TelemetryError = TelemetryError("_LMSTUDIOUNKNOWNERROR");

// telemetry.py: _LMStudioNotRunningError, _LMStudioUnknownError and _require_lmstudio_running
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LmsError {
    pub kind: TelemetryError,
    pub message: Option<&'static str>,
    pub cause: Option<Box<Self>>,
}

impl From<TelemetryError> for LmsError {
    // telemetry.py: def _bounded_lms_json(arguments, limit, *, timeout)
    fn from(kind: TelemetryError) -> Self {
        Self {
            kind,
            message: None,
            cause: None,
        }
    }
}

impl std::fmt::Display for LmsError {
    // telemetry.py: def _require_lmstudio_running()
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.message {
            Some(text) => f.write_str(text),
            None => f.write_str(self.kind.0),
        }
    }
}

impl std::error::Error for LmsError {
    // telemetry.py: def _require_lmstudio_running()
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause
            .as_deref()
            .map(|cause| cause as &dyn std::error::Error)
    }
}

impl LmsError {
    // telemetry.py: def _require_lmstudio_running()
    fn process_check(cause: Self) -> Self {
        if crate::service::os_error_class(cause.kind.0).is_some()
            || matches!(cause.kind, LMSTUDIO_NOT_RUNNING | LMSTUDIO_UNKNOWN)
            || matches!(
                cause.kind.0,
                "VALUEERROR"
                    | "UNICODEERROR"
                    | "UNICODEDECODEERROR"
                    | "UNICODEENCODEERROR"
                    | "UNICODETRANSLATEERROR"
                    | "JSONDECODEERROR"
                    | "SUBPROCESSERROR"
                    | "CALLEDPROCESSERROR"
                    | "TIMEOUTEXPIRED"
            )
        {
            Self {
                kind: LMSTUDIO_UNKNOWN,
                message: Some("process table unavailable"),
                cause: Some(Box::new(cause)),
            }
        } else {
            cause
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryRoots {
    pub home: PathBuf,
    pub current_dir: PathBuf,
    pub default_search_path: OsString,
    pub router_root: PathBuf,
    pub router_script: PathBuf,
    pub system_applications: PathBuf,
    pub uid: u32,
}

#[derive(Clone, Debug)]
pub struct CommandSpec<A = String> {
    pub arguments: Vec<A>,
    pub limit: usize,
    pub timeout: Duration,
    pub cancel: Option<Arc<AtomicBool>>,
    pub ok_codes: Vec<i32>,
    pub merge_stderr: bool,
    pub return_on_exit: bool,
    pub kill_process_group: bool,
    pub env_remove: Vec<String>,
    pub env_set: Vec<(String, OsString)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Exited { code: Option<i32>, stdout: Vec<u8> },
    NotStarted(TelemetryError),
    ReadFailed(TelemetryError),
    Oversized,
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    size: u64,
    modified_ns: i128,
    changed_ns: i128,
}

#[derive(Clone, Debug, Default)]
pub struct RouterRecordCache {
    entries: HashMap<String, (FileIdentity, Value)>,
}

impl RouterRecordCache {
    // telemetry.py: def _router_observation(now: float) -> dict[str, Any]
    pub fn retain_keys(&mut self, cached: &std::collections::HashSet<String>) {
        self.entries.retain(|key, _| cached.contains(key));
    }

    // telemetry.py: def _router_observation(now: float) -> dict[str, Any]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    // telemetry.py: def _router_observation(now: float) -> dict[str, Any]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessInfo {
    pub started: f64,
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opener {
    pub pid: PyInt,
    pub access: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LmsStatusCache {
    pub next_check: f64,
    pub value: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipeProgress {
    Data,
    Interrupted,
    Open,
    Eof,
    Oversized,
}

enum RealPathPart {
    Name(OsString),
    Marker(PathBuf),
}

#[derive(PartialEq, Eq)]
enum Cleanup {
    Child,
    GroupOnFailure,
    GroupIfRunning,
}

struct ChildGuard {
    child: Option<Child>,
    group: i32,
    cleanup: Cleanup,
}

// Unix errno values shared by Darwin and Linux.
const ESRCH: i32 = 3;
const ECHILD: i32 = 10;

// CPython subprocess._active: sampling may move between threads. Sending a
// still-owned child never waits for another sampler to finish reaping.
struct PendingLms {
    sender: mpsc::Sender<Child>,
    receiver: Mutex<mpsc::Receiver<Child>>,
}

static PENDING_LMS: LazyLock<PendingLms> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::channel();
    PendingLms {
        sender,
        receiver: Mutex::new(receiver),
    }
});

// CPython subprocess._cleanup. Bound the work per spawn, never evict a live
// leader. Take the batch before requeueing so each child is polled once.
fn reap_pending_lms() {
    let receiver = match PENDING_LMS.receiver.try_lock() {
        Ok(receiver) => receiver,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    let batch: Vec<_> = receiver.try_iter().take(16).collect();
    drop(receiver);
    for mut child in batch {
        // _internal_poll(_deadstate=...) discards non-waitable handles.
        if matches!(child.try_wait(), Ok(None)) {
            PENDING_LMS.sender.send(child).expect("static LMS receiver");
        }
    }
}

impl Drop for ChildGuard {
    // telemetry.py: _bounded_command and _bounded_lms_json finally blocks
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if self.cleanup == Cleanup::GroupIfRunning {
                // The explicit finally path already attempted cleanup. A timeout
                // or error leaves the handle here for nonblocking reaping only.
                PENDING_LMS.sender.send(child).expect("static LMS receiver");
                return;
            }
            if self.cleanup == Cleanup::Child {
                drop(child.kill());
                drop(child.wait());
                return;
            }
            drop(agiw_posix_sys::kill(-self.group, agiw_posix_sys::SIGKILL));
            drop(child.kill());
            let deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        }
    }
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn error_code(error: &std::io::Error) -> TelemetryError {
    TelemetryError(match error.kind() {
        ErrorKind::NotFound => "FILENOTFOUNDERROR",
        ErrorKind::PermissionDenied => "PERMISSIONERROR",
        ErrorKind::AlreadyExists => "FILEEXISTSERROR",
        ErrorKind::InvalidInput if error.raw_os_error().is_none() => "VALUEERROR",
        ErrorKind::TimedOut => "TIMEOUTERROR",
        ErrorKind::WouldBlock => "BLOCKINGIOERROR",
        ErrorKind::Interrupted => "INTERRUPTEDERROR",
        ErrorKind::NotADirectory => "NOTADIRECTORYERROR",
        ErrorKind::IsADirectory => "ISADIRECTORYERROR",
        _ => "OSERROR",
    })
}

// telemetry_records.py: def _file_identity(info: os.stat_result) -> tuple[int, ...]
fn file_identity(info: &std::fs::Metadata) -> FileIdentity {
    FileIdentity {
        device: info.dev(),
        inode: info.ino(),
        size: info.size(),
        modified_ns: i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec()),
        changed_ns: i128::from(info.ctime()) * 1_000_000_000 + i128::from(info.ctime_nsec()),
    }
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
pub(crate) fn pathlib_path(path: &Path) -> Result<PathBuf, TelemetryError> {
    let raw = path.as_os_str().as_bytes();
    if raw.contains(&0) {
        return Err(TelemetryError("VALUEERROR"));
    }
    let double_root = raw.starts_with(b"//") && !raw.starts_with(b"///");
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => normalized.push(if double_root { "//" } else { "/" }),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => normalized.push(".."),
            std::path::Component::Normal(name) => normalized.push(name),
            std::path::Component::Prefix(_) => return Err(TelemetryError("VALUEERROR")),
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    Ok(normalized)
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
pub fn safe_file(path: &Path, limit: usize, uid: u32) -> Result<Value, TelemetryError> {
    safe_file_with(path, limit, uid, |file, bytes| file.read_to_end(bytes))
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn safe_file_with(
    path: &Path,
    limit: usize,
    uid: u32,
    read: impl FnOnce(&mut std::io::Take<&std::fs::File>, &mut Vec<u8>) -> std::io::Result<usize>,
) -> Result<Value, TelemetryError> {
    let path = pathlib_path(path)?;
    let before = std::fs::symlink_metadata(&path).map_err(|error| error_code(&error))?;
    if before.file_type().is_symlink() || !before.is_file() {
        return Err(TelemetryError("VALUEERROR"));
    }
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(&path)
        .map_err(|error| error_code(&error))?;
    let result = read_record(&file, &path, &before, limit, uid, read);
    crate::mem_guard_common::close_file(file).map_err(|error| error_code(&error))?;
    result
}

// telemetry_records.py: def _safe_file(path, limit)
fn read_record(
    file: &std::fs::File,
    path: &Path,
    before: &std::fs::Metadata,
    limit: usize,
    uid: u32,
    read: impl FnOnce(&mut std::io::Take<&std::fs::File>, &mut Vec<u8>) -> std::io::Result<usize>,
) -> Result<Value, TelemetryError> {
    let opened = file.metadata().map_err(|error| error_code(&error))?;
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino())
        || matches!(opened.nlink(), 0 | 2)
    {
        return Err(TelemetryError("_RECORDCHANGED"));
    }
    if !opened.is_file() || opened.uid() != uid || opened.mode() & 0o077 != 0 || opened.nlink() != 1
    {
        return Err(TelemetryError("VALUEERROR"));
    }
    let mut raw = Vec::new();
    read(&mut file.take((limit as u64).saturating_add(1)), &mut raw)
        .map_err(|error| error_code(&error))?;
    let after = file.metadata().map_err(|error| error_code(&error))?;
    let current = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(TelemetryError("_RECORDCHANGED"));
        }
        Err(error) => return Err(error_code(&error)),
    };
    if file_identity(before) != file_identity(&after)
        || file_identity(&after) != file_identity(&current)
    {
        return Err(TelemetryError("_RECORDCHANGED"));
    }
    json_object(&raw, limit)
}

// telemetry.py: def _afm_status(path: Path = _AFM_EXECUTABLE) -> dict[str, Any]
pub fn afm_status(path: &Path, uid: u32) -> Result<Value, TelemetryError> {
    let path = pathlib_path(path)?;
    let mut result = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("host", Value::string("mac")),
        ("state", Value::string("unknown")),
        ("callability", Value::string("unknown")),
        ("inference", Value::string("NOT_TESTED")),
        ("role", Value::string("optional-advisory-intake")),
        ("source", Value::string("local-executable-metadata")),
    ]);
    let info = match std::fs::symlink_metadata(&path) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            result.set("state", Value::string("missing"));
            result.set("callability", Value::string("not-installed"));
            return Ok(result);
        }
        Err(_) => return Ok(result),
    };
    if !info.is_file() || info.uid() != uid {
        result.set("state", Value::string("untrusted"));
        result.set("callability", Value::string("not-accepted"));
    } else if !agiw_posix_sys::access_executable(&path) {
        result.set("state", Value::string("not-executable"));
        result.set("callability", Value::string("permission-denied"));
    } else {
        result.set("state", Value::string("executable"));
        result.set("callability", Value::string("permission-granted"));
    }
    Ok(result)
}

// telemetry.py: def _router_namespace_initialized() -> bool
pub fn router_namespace_initialized(root: &Path, uid: u32) -> Result<bool, TelemetryError> {
    let root = pathlib_path(root)?;
    for directory in [root.clone(), root.join("archive"), root.join("checkpoints")] {
        let Ok(info) = std::fs::symlink_metadata(directory) else {
            return Ok(false);
        };
        if info.file_type().is_symlink()
            || !info.is_dir()
            || info.uid() != uid
            || info.mode() & 0o077 != 0
        {
            return Ok(false);
        }
    }
    let Ok(lock) = std::fs::symlink_metadata(root.join("owner.lock")) else {
        return Ok(false);
    };
    Ok(lock.is_file()
        && !lock.file_type().is_symlink()
        && lock.uid() == uid
        && lock.mode() & 0o077 == 0
        && lock.nlink() == 1)
}

// telemetry.py: def _observe_retry(path: Path, limit: int) -> tuple[str, dict[str, Any] | None]
pub fn observe_retry<R, S>(
    path: &Path,
    limit: usize,
    reader: &mut R,
    sleeper: &mut S,
) -> (String, Option<Value>)
where
    R: FnMut(&Path, usize) -> Result<Value, TelemetryError>,
    S: FnMut(Duration),
{
    for attempt in 0..ROUTER_READ_RETRIES {
        match reader(path, limit) {
            Ok(value) => return ("ok".to_string(), Some(value)),
            Err(TelemetryError("FILENOTFOUNDERROR")) => {
                return ("absent".to_string(), None);
            }
            Err(TelemetryError("_RECORDCHANGED")) if attempt + 1 < ROUTER_READ_RETRIES => {
                sleeper(ROUTER_READ_RETRY);
            }
            Err(TelemetryError("_RECORDCHANGED")) => {}
            Err(_) => return ("unreadable".to_string(), None),
        }
    }
    ("unreadable".to_string(), None)
}

// telemetry.py: def _router_listing(directory: Path, suffix: str) -> tuple[list[str], bool, str]
pub(crate) fn valid_run_id(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    (1..=80).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
}

// telemetry.py: def _router_listing(directory: Path, suffix: str) -> tuple[list[str], bool, str]
pub fn router_listing(
    directory: &Path,
    suffix: &str,
    uid: u32,
) -> Result<(Vec<String>, bool, String), TelemetryError> {
    let directory = pathlib_path(directory)?;
    let info = match std::fs::symlink_metadata(&directory) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((Vec::new(), false, "absent".to_string()));
        }
        Err(_) => return Ok((Vec::new(), false, "unsafe".to_string())),
    };
    if info.file_type().is_symlink()
        || !info.is_dir()
        || info.uid() != uid
        || info.mode() & 0o077 != 0
    {
        return Ok((Vec::new(), false, "unsafe".to_string()));
    }
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((Vec::new(), false, "absent".to_string()));
        }
        Err(_) => return Ok((Vec::new(), false, "unsafe".to_string())),
    };
    let mut names = Vec::new();
    let mut truncated = false;
    for (count, entry) in entries.enumerate() {
        if count >= ROUTER_SCAN {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            return Ok((Vec::new(), false, "unsafe".to_string()));
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(run_id) = name.strip_suffix(suffix) else {
            continue;
        };
        if !suffix.is_empty() && valid_run_id(run_id) {
            names.push(run_id.to_string());
        }
    }
    names.sort();
    Ok((names, truncated, "ok".to_string()))
}

// telemetry.py: def _private_dir(directory: Path) -> str
pub fn private_dir(directory: &Path, uid: u32) -> Result<String, TelemetryError> {
    let directory = pathlib_path(directory)?;
    let info = match std::fs::symlink_metadata(&directory) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok("absent".to_string()),
        Err(_) => return Ok("unsafe".to_string()),
    };
    if info.file_type().is_symlink()
        || !info.is_dir()
        || info.uid() != uid
        || info.mode() & 0o077 != 0
    {
        Ok("unsafe".to_string())
    } else {
        Ok("ok".to_string())
    }
}

// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
fn note_has_exact_keys(note: &Value) -> bool {
    let Value::Object(pairs) = note else {
        return false;
    };
    let Some(actual): Option<HashSet<&str>> = pairs.iter().map(|(key, _)| key.as_str()).collect()
    else {
        return false;
    };
    actual
        == HashSet::from([
            "schemaVersion",
            "kind",
            "runId",
            "inputSha256",
            "operation",
            "client",
            "host",
            "admission",
            "phase",
            "resource",
            "step",
            "sinceUnix",
            "untilUnix",
            "pid",
        ])
}

// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
fn optional_choice(value: Option<&Value>, choices: &[&str], allow_null: bool) -> bool {
    match value {
        Some(Value::Null) => allow_null,
        Some(Value::String(candidate)) => candidate.as_str().is_some_and(|s| choices.contains(&s)),
        _ => false,
    }
}

// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
fn positive_integer(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Integer(lexeme)) if !lexeme.starts_with('-') && lexeme != "0")
}

// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
pub fn router_note(root: &Path, run_id: &str, uid: u32) -> Option<Value> {
    let path = root.join("notes").join(format!("{run_id}.json"));
    let mut reader = |candidate: &Path, limit| safe_file(candidate, limit, uid);
    let mut sleeper = std::thread::sleep;
    let (status, note) = observe_retry(&path, ROUTER_NOTE_MAX, &mut reader, &mut sleeper);
    let note = note?;
    if status != "ok" || !note_has_exact_keys(&note) {
        return None;
    }
    let digest = note.get("inputSha256")?.as_str()?;
    let valid_digest = digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let valid_resource = matches!(note.get("resource"), Some(Value::Null))
        || optional_choice(
            note.get("resource"),
            &["mac-pair", "pc-route", "pc-lane-deep", "pc-lane-fast"],
            false,
        );
    let valid_until = matches!(note.get("untilUnix"), Some(Value::Null))
        || note.get("untilUnix").is_some_and(finite);
    let valid = note.get("schemaVersion") == Some(&Value::integer(1))
        && note.get("kind") == Some(&Value::string("codemode.router.note.v1"))
        && note.get("runId") == Some(&Value::string(run_id.to_string()))
        && valid_digest
        && optional_choice(note.get("operation"), &["work", "feedback"], true)
        && optional_choice(note.get("client"), &["codex", "claude", "opencode"], true)
        && optional_choice(note.get("host"), &["mac", "windows", "auto"], true)
        && optional_choice(
            note.get("step"),
            &["pre-begin", "backend", "mac-return", "draft", "review"],
            true,
        )
        && optional_choice(note.get("admission"), &["shared", "exclusive"], false)
        && optional_choice(
            note.get("phase"),
            &["admitting", "waiting", "running"],
            false,
        )
        && valid_resource
        && note.get("sinceUnix").is_some_and(finite)
        && valid_until
        && positive_integer(note.get("pid"));
    valid.then_some(note)
}

// telemetry.py: def _router_record(path: Path, info: os.stat_result) -> tuple[str, dict[str, Any] | None]
pub fn router_record(
    path: &Path,
    info: &std::fs::Metadata,
    limit: usize,
    uid: u32,
    cache: &mut RouterRecordCache,
) -> (String, Option<Value>) {
    let path = match pathlib_path(path) {
        Ok(path) => path,
        Err(_) => return ("unreadable".to_string(), None),
    };
    let key = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_string();
    let identity = file_identity(info);
    if let Some((cached_identity, value)) = cache.entries.get(&key) {
        if cached_identity == &identity && info.nlink() == 1 {
            return ("ok".to_string(), Some(value.clone()));
        }
    }
    let mut reader = |candidate: &Path, bound| safe_file(candidate, bound, uid);
    let mut sleeper = std::thread::sleep;
    let (status, value) = observe_retry(&path, limit, &mut reader, &mut sleeper);
    if status == "ok" {
        if let (Some(value), Ok(current)) = (&value, std::fs::symlink_metadata(&path)) {
            if file_identity(&current) == identity && current.nlink() == 1 {
                cache.entries.insert(key, (identity, value.clone()));
            }
        }
    }
    (status, value)
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub(crate) fn read_pipe(
    pipe: &mut PipeReader,
    output: &mut Vec<u8>,
    limit: usize,
    buffer: &mut [u8],
) -> std::io::Result<PipeProgress> {
    let size = buffer.len().min(limit.saturating_add(1) - output.len());
    match pipe.read(&mut buffer[..size]) {
        Ok(0) => Ok(PipeProgress::Eof),
        Ok(count) => {
            output.extend_from_slice(&buffer[..count]);
            Ok(if output.len() > limit {
                PipeProgress::Oversized
            } else {
                PipeProgress::Data
            })
        }
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(PipeProgress::Open),
        Err(error) if error.kind() == ErrorKind::Interrupted => Ok(PipeProgress::Interrupted),
        Err(error) => Err(error),
    }
}

impl<A> CommandSpec<A> {
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
    }
}

impl ChildGuard {
    // telemetry.py: _bounded_command and _bounded_lms_json
    fn new<A>(child: Child, request: &CommandSpec<A>) -> Self {
        let cleanup = match (request.kill_process_group, request.return_on_exit) {
            (false, _) => Cleanup::Child,
            (true, false) => Cleanup::GroupOnFailure,
            (true, true) => Cleanup::GroupIfRunning,
        };
        Self {
            group: child.id() as i32,
            child: Some(child),
            cleanup,
        }
    }

    // telemetry.py: _bounded_lms_json finally
    fn finish_lms(
        &mut self,
        clock: impl Fn() -> Instant,
        mut sleep: impl FnMut(Duration),
        kill: impl FnOnce(i32, i32) -> std::io::Result<()>,
        mut wait: impl FnMut(&mut Child) -> std::io::Result<Option<std::process::ExitStatus>>,
    ) -> std::io::Result<()> {
        // poll() disarms the guard on exit, including a failed CLI that left
        // a service holding the pipe. Only an unreaped leader pins the PGID.
        if self.child.is_none() || self.poll()?.is_some() {
            return Ok(());
        }
        if let Err(error) = kill(-self.group, agiw_posix_sys::SIGKILL) {
            if error.raw_os_error() != Some(ESRCH) && error.kind() != ErrorKind::PermissionDenied {
                return Err(error);
            }
        }
        let deadline = clock() + Duration::from_millis(100);
        loop {
            if self.try_wait(&mut wait)?.is_some() {
                break;
            }
            let remaining = deadline.saturating_duration_since(clock());
            if remaining.is_zero() {
                break;
            }
            sleep(remaining.min(Duration::from_millis(1)));
        }
        Ok(())
    }

    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn poll(&mut self) -> std::io::Result<Option<i32>> {
        match self.try_wait(Child::try_wait) {
            // Popen._internal_poll leaves other OS errors pending.
            Err(_) if self.cleanup == Cleanup::GroupIfRunning => Ok(None),
            result => result,
        }
    }

    fn try_wait(
        &mut self,
        wait: impl FnOnce(&mut Child) -> std::io::Result<Option<std::process::ExitStatus>>,
    ) -> std::io::Result<Option<i32>> {
        let child = self.child.as_mut().expect("live child");
        if self.cleanup == Cleanup::GroupOnFailure {
            return agiw_posix_sys::peek_exit_code(child);
        }
        let code = match wait(child) {
            Ok(None) => return Ok(None),
            Ok(Some(status)) => status
                .code()
                .unwrap_or_else(|| -status.signal().expect("signal exit")),
            // CPython Popen._internal_poll and _try_wait: already reaped.
            Err(error)
                if self.cleanup == Cleanup::GroupIfRunning
                    && error.raw_os_error() == Some(ECHILD) =>
            {
                0
            }
            Err(error) => return Err(error),
        };
        self.child.take();
        Ok(Some(code))
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub fn system_run(request: &CommandSpec) -> CommandOutcome {
    system_run_os(request)
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub(crate) fn system_run_os(request: &CommandSpec<impl AsRef<OsStr>>) -> CommandOutcome {
    if request.cancelled() {
        return CommandOutcome::TimedOut;
    }
    let executable = request
        .arguments
        .first()
        .expect("bounded command has an executable");
    let (output_reader, output_writer) = match std::io::pipe() {
        Ok(pair) => pair,
        Err(error) => return CommandOutcome::NotStarted(error_code(&error)),
    };
    if let Err(error) = agiw_posix_sys::set_nonblocking(&output_reader) {
        return CommandOutcome::NotStarted(error_code(&error));
    }
    let error_writer = if request.merge_stderr {
        match output_writer.try_clone() {
            Ok(writer) => Some(writer),
            Err(error) => return CommandOutcome::NotStarted(error_code(&error)),
        }
    } else {
        None
    };
    let mut command = Command::new(executable);
    command
        .args(&request.arguments[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(output_writer))
        .stderr(error_writer.map_or_else(Stdio::null, Stdio::from));
    for name in &request.env_remove {
        command.env_remove(name);
    }
    for (name, value) in &request.env_set {
        command.env(name, value);
    }
    if let Err(error) = agiw_posix_sys::start_new_session(&mut command) {
        return CommandOutcome::NotStarted(error_code(&error));
    }
    reap_pending_lms();
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return CommandOutcome::NotStarted(error_code(&error)),
    };
    let guard = ChildGuard::new(child, request);
    drop(command);
    read_command(
        request,
        guard,
        output_reader,
        Instant::now,
        std::thread::sleep,
    )
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn read_command<A>(
    request: &CommandSpec<A>,
    mut guard: ChildGuard,
    output_reader: PipeReader,
    clock: impl Fn() -> Instant,
    sleep: impl FnMut(Duration),
) -> CommandOutcome {
    read_command_with_cleanup(
        request,
        &mut guard,
        output_reader,
        clock,
        sleep,
        agiw_posix_sys::kill,
        Child::try_wait,
    )
}

// telemetry.py: _bounded_lms_json closes stdout before its final poll. A
// cleanup exception takes precedence over the result from the read loop.
fn read_command_with_cleanup<A>(
    request: &CommandSpec<A>,
    guard: &mut ChildGuard,
    output_reader: PipeReader,
    clock: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
    kill: impl FnOnce(i32, i32) -> std::io::Result<()>,
    wait: impl FnMut(&mut Child) -> std::io::Result<Option<std::process::ExitStatus>>,
) -> CommandOutcome {
    let result = read_output(request, guard, output_reader, &clock, &mut sleep);
    if guard.cleanup == Cleanup::GroupIfRunning {
        if let Err(error) = guard.finish_lms(clock, sleep, kill, wait) {
            return CommandOutcome::ReadFailed(match error.raw_os_error() {
                Some(ESRCH) => TelemetryError("PROCESSLOOKUPERROR"),
                _ => error_code(&error),
            });
        }
    }
    result
}

// telemetry.py: _bounded_command and _bounded_lms_json
fn read_output<A>(
    request: &CommandSpec<A>,
    guard: &mut ChildGuard,
    mut output_reader: PipeReader,
    clock: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
) -> CommandOutcome {
    let deadline = clock() + request.timeout;
    let poll_interval = Duration::from_millis(100);
    let tick = Duration::from_millis(5);
    let mut poll_at = clock() + poll_interval;
    let mut output = Vec::new();
    let mut buffer = vec![0; if request.return_on_exit { 65536 } else { 4096 }];
    let mut exit = None;
    loop {
        let now = clock();
        if request.cancelled() || now >= deadline {
            return CommandOutcome::TimedOut;
        }
        match read_pipe(&mut output_reader, &mut output, request.limit, &mut buffer) {
            Ok(PipeProgress::Oversized) => return CommandOutcome::Oversized,
            Ok(PipeProgress::Eof) => break,
            Ok(PipeProgress::Interrupted) => continue,
            Ok(PipeProgress::Data) => poll_at = clock() + poll_interval,
            Ok(PipeProgress::Open) => {
                let wake = if request.return_on_exit {
                    poll_at.min(deadline)
                } else {
                    deadline
                };
                sleep(tick.min(wake.saturating_duration_since(clock())));
                if request.return_on_exit && clock() >= wake {
                    if exit.is_none() {
                        exit = match guard.poll() {
                            Ok(status) => status,
                            Err(error) => return CommandOutcome::ReadFailed(error_code(&error)),
                        };
                    }
                    if exit.is_some() {
                        match agiw_posix_sys::pipe_ready(&output_reader) {
                            Ok(false) => break,
                            Ok(true) => {}
                            Err(error) => return CommandOutcome::ReadFailed(error_code(&error)),
                        }
                    }
                    poll_at = clock() + poll_interval;
                }
            }
            Err(error) => return CommandOutcome::ReadFailed(error_code(&error)),
        }
    }
    let wait_until = if request.return_on_exit {
        deadline.max(clock() + Duration::from_millis(10))
    } else {
        deadline
    };
    let code = loop {
        if let Some(status) = exit {
            break status;
        }
        let remaining = wait_until.saturating_duration_since(clock());
        if request.cancelled() || remaining.is_zero() {
            return CommandOutcome::TimedOut;
        }
        match guard.try_wait(Child::try_wait) {
            Ok(Some(status)) => break status,
            Ok(None) => sleep(tick.min(remaining)),
            Err(error) => return CommandOutcome::ReadFailed(error_code(&error)),
        }
    };
    if guard.cleanup == Cleanup::GroupOnFailure
        && request.ok_codes.contains(&code)
        && std::str::from_utf8(&output).is_ok()
    {
        if let Some(mut child) = guard.child.take() {
            if let Err(error) = child.wait() {
                return CommandOutcome::ReadFailed(error_code(&error));
            }
        }
    }
    CommandOutcome::Exited {
        code: Some(code),
        stdout: output,
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub fn bounded_command<R, A>(
    runner: &mut R,
    request: &CommandSpec<A>,
) -> Result<String, TelemetryError>
where
    R: FnMut(&CommandSpec<A>) -> CommandOutcome,
{
    if request.cancelled() {
        return Err(TelemetryError("TIMEOUTERROR"));
    }
    match runner(request) {
        CommandOutcome::Exited { code, stdout } => {
            if stdout.len() > request.limit {
                return Err(TelemetryError("VALUEERROR"));
            }
            let Some(code) = code else {
                return Err(TelemetryError("OSERROR"));
            };
            if !request.ok_codes.contains(&code) {
                return Err(TelemetryError("OSERROR"));
            }
            String::from_utf8(stdout).map_err(|_| TelemetryError("UNICODEDECODEERROR"))
        }
        CommandOutcome::NotStarted(error) | CommandOutcome::ReadFailed(error) => Err(error),
        CommandOutcome::Oversized => Err(TelemetryError("VALUEERROR")),
        CommandOutcome::TimedOut => Err(TelemetryError("TIMEOUTERROR")),
    }
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
pub(crate) fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match quote {
            Some('\'') => {
                if character == '\'' {
                    quote = None;
                } else {
                    word.push(character);
                }
            }
            Some('"') => match character {
                '"' => quote = None,
                '\\' => {
                    let escaped = characters.next()?;
                    if matches!(escaped, '"' | '\\') {
                        word.push(escaped);
                    } else {
                        word.push('\\');
                        word.push(escaped);
                    }
                }
                _ => word.push(character),
            },
            Some(_) => unreachable!("only shell quote characters are stored"),
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    started = true;
                }
                '\\' => {
                    word.push(characters.next()?);
                    started = true;
                }
                ' ' | '\t' | '\r' | '\n' => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                _ => {
                    word.push(character);
                    started = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted = year - i64::from(month <= 2);
    let era = adjusted.div_euclid(400);
    let year_of_era = adjusted - era * 400;
    let shifted_month = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

// telemetry.py: def _runs_as(pid: int, path: str) -> bool
fn runs_as(pid: &PyInt, path: &str) -> bool {
    let Some(executable) = listener_executable(pid.clone()) else {
        return false;
    };
    if !Path::new(path).is_absolute() {
        return false;
    }
    match (std::fs::metadata(path), std::fs::metadata(executable)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

// telemetry.py: def _process_argv(command: str, pid: int) -> list[str]
fn process_argv(command: &str, router_script: &str, pid: &PyInt) -> Option<Vec<String>> {
    // ps prints argv unquoted: keep a router script path that word splitting
    // would break up (space or quote) whole.
    let breaks = |c: char| isspace(c) || matches!(c, '\'' | '"' | '\\');
    if router_script.contains(breaks) {
        for mode in ["work", "feedback"] {
            let suffix = format!(" -I -B {router_script} {mode}");
            let Some(interpreter) = command.strip_suffix(&suffix) else {
                continue;
            };
            let one_word = !interpreter.is_empty() && !interpreter.contains(isspace);
            if one_word || runs_as(pid, interpreter) {
                return Some(
                    [interpreter, "-I", "-B", router_script, mode]
                        .map(String::from)
                        .to_vec(),
                );
            }
        }
    }
    shell_words(command)
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn process_line(line: &str, router_script: &str) -> Option<(PyInt, ProcessInfo)> {
    let text = lstrip(line);
    let pid_end = text.find(isspace)?;
    let pid: String = text[..pid_end]
        .chars()
        .map(|character| decimal_value(character).and_then(|value| char::from_digit(value, 10)))
        .collect::<Option<_>>()?;
    if pid.is_empty() || pid.len() > json::INT_MAX_STR_DIGITS {
        return None;
    }
    let timestamp = lstrip(&text[pid_end..]);
    let stamp: Vec<char> = timestamp.chars().take(24).collect();
    if stamp.len() < 24 {
        return None;
    }
    let decimal = |character| decimal_value(character).is_some();
    let layout = stamp[0].is_ascii_uppercase()
        && stamp[1..3]
            .iter()
            .all(|character| character.is_ascii_lowercase())
        && stamp[3] == ' '
        && stamp[4].is_ascii_uppercase()
        && stamp[5..7]
            .iter()
            .all(|character| character.is_ascii_lowercase())
        && stamp[7] == ' '
        && (stamp[8] == ' ' || decimal(stamp[8]))
        && decimal(stamp[9])
        && stamp[10] == ' '
        && stamp[11..13].iter().copied().all(decimal)
        && stamp[13] == ':'
        && stamp[14..16].iter().copied().all(decimal)
        && stamp[16] == ':'
        && stamp[17..19].iter().copied().all(decimal)
        && stamp[19] == ' '
        && stamp[20..24].iter().copied().all(decimal);
    if !layout {
        return None;
    }
    let rest: String = timestamp.chars().skip(24).collect();
    if !rest.chars().next().is_some_and(isspace) {
        return None;
    }
    let month: String = stamp[4..7].iter().collect();
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|candidate| candidate == &month)? as u32
        + 1;
    let digits = |characters: &[char]| {
        characters
            .iter()
            .filter(|character| **character != ' ')
            .map(|character| {
                decimal_value(*character).and_then(|value| char::from_digit(value, 10))
            })
            .collect::<Option<String>>()
    };
    let day = digits(&stamp[8..10])?.parse::<u32>().ok()?;
    let year = digits(&stamp[20..24])?.parse::<i64>().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let clock: String = stamp[11..19].iter().collect();
    let mut clock_parts = clock.split(':');
    let hour = digits(&clock_parts.next()?.chars().collect::<Vec<_>>())?
        .parse::<u32>()
        .ok()?;
    let minute = digits(&clock_parts.next()?.chars().collect::<Vec<_>>())?
        .parse::<u32>()
        .ok()?;
    let second = digits(&clock_parts.next()?.chars().collect::<Vec<_>>())?
        .parse::<u32>()
        .ok()?;
    if clock_parts.next().is_some() {
        return None;
    }
    let pid = PyInt::from_digits(false, &pid);
    let arguments = process_argv(strip(&rest), router_script, &pid)?;
    let days = days_from_civil(year, month, 1) + i64::from(day) - 1;
    let seconds = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    Some((
        pid,
        ProcessInfo {
            started: seconds as f64,
            arguments,
        },
    ))
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
pub fn process_table<R>(
    runner: &mut R,
    pids: &[PyInt],
) -> Result<BTreeMap<PyInt, ProcessInfo>, TelemetryError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    // telemetry.py: _ROUTER_SCRIPT is under Path.home().
    let router_script = std::env::var_os("HOME")
        .map(|home| {
            PathBuf::from(home)
                .join(".codex/skills/local-llm-orchestrator/scripts/pipeline_router.py")
        })
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_default();
    process_table_for(runner, pids, &router_script)
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
pub fn process_table_for<R>(
    runner: &mut R,
    pids: &[PyInt],
    router_script: &str,
) -> Result<BTreeMap<PyInt, ProcessInfo>, TelemetryError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let mut wanted: Vec<_> = pids
        .iter()
        .filter(|pid| !pid.is_negative() && !pid.is_zero())
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    wanted.truncate(16);
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }
    let numbers: Vec<_> = wanted.iter().map(|pid| pid.lexeme()).collect();
    if numbers
        .iter()
        .any(|value| value.len() > json::INT_MAX_STR_DIGITS)
    {
        return Err(TelemetryError("VALUEERROR"));
    }
    let request = CommandSpec {
        arguments: vec![
            "/bin/ps".to_string(),
            "-p".to_string(),
            numbers.join(","),
            "-o".to_string(),
            "pid=".to_string(),
            "-o".to_string(),
            "lstart=".to_string(),
            "-o".to_string(),
            "command=".to_string(),
        ],
        limit: 4096 * wanted.len(),
        timeout: Duration::from_millis(500),
        cancel: None,
        ok_codes: vec![0, 1],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: vec!["LC_ALL".to_string()],
        env_set: vec![
            ("LC_TIME".to_string(), "C".into()),
            ("TZ".to_string(), "UTC0".into()),
        ],
    };
    let listing = bounded_command(runner, &request)?;
    Ok(splitlines(&listing)
        .into_iter()
        .filter_map(|line| process_line(line, router_script))
        .collect())
}

// telemetry.py: def _real_root(root: Path) -> Path
pub fn real_root(root: &Path) -> Result<PathBuf, TelemetryError> {
    if root.as_os_str().as_bytes().contains(&0) {
        return Err(TelemetryError("VALUEERROR"));
    }
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| error_code(&error))?
            .join(root)
    };
    let mut rest: Vec<RealPathPart> = absolute
        .as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'/')
        .rev()
        .map(|part| RealPathPart::Name(OsString::from_vec(part.to_vec())))
        .collect();
    let mut resolved = PathBuf::from("/");
    let mut seen = HashMap::<PathBuf, Option<PathBuf>>::new();
    while let Some(part) = rest.pop() {
        let name = match part {
            RealPathPart::Marker(link) => {
                seen.insert(link, Some(resolved.clone()));
                continue;
            }
            RealPathPart::Name(name) => name,
        };
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            resolved.pop();
            continue;
        }
        let candidate = resolved.join(&name);
        let Ok(info) = std::fs::symlink_metadata(&candidate) else {
            resolved = candidate;
            continue;
        };
        if !info.file_type().is_symlink() {
            resolved = candidate;
            continue;
        }
        if let Some(target) = seen.get(&candidate) {
            resolved = target.clone().unwrap_or(candidate);
            continue;
        }
        let Ok(target) = std::fs::read_link(&candidate) else {
            resolved = candidate;
            continue;
        };
        if target.is_absolute() {
            resolved = PathBuf::from("/");
        }
        seen.insert(candidate.clone(), None);
        rest.push(RealPathPart::Marker(candidate));
        rest.extend(
            target
                .as_os_str()
                .as_bytes()
                .split(|byte| *byte == b'/')
                .rev()
                .map(|part| RealPathPart::Name(OsString::from_vec(part.to_vec()))),
        );
    }
    Ok(resolved)
}

// telemetry.py: def _router_openers(root: Path) -> list[tuple[int, str, str]] | None
fn openers(value: Value) -> Vec<Opener> {
    let Value::Array(rows) = &value else {
        panic!("lsof rows are an array")
    };
    rows.iter()
        .map(|row| {
            let Value::Array(fields) = row else {
                panic!("lsof row is an array")
            };
            let [Value::Integer(pid), Value::String(access), Value::String(name)] =
                fields.as_slice()
            else {
                panic!("lsof row shape")
            };
            Opener {
                pid: PyInt::from_digits(false, pid),
                access: access.as_str().expect("lsof access").to_owned(),
                name: name.as_str().expect("lsof name").to_owned(),
            }
        })
        .collect()
}

// telemetry.py: def _router_openers(root: Path) -> list[tuple[int, str, str]] | None
pub fn router_openers<R>(runner: &mut R, root: &Path) -> Result<Option<Vec<Opener>>, TelemetryError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let root = real_root(root)?;
    let lock_dir = root.join("locks");
    let mut arguments = vec![
        "/usr/sbin/lsof".to_string(),
        "-nP".to_string(),
        "-F".to_string(),
        "pfan".to_string(),
    ];
    if std::fs::symlink_metadata(&lock_dir)
        .is_ok_and(|info| info.is_dir() && !info.file_type().is_symlink())
    {
        arguments.push("+d".to_string());
        arguments.push(
            lock_dir
                .to_str()
                .ok_or(TelemetryError("UNICODEENCODEERROR"))?
                .to_string(),
        );
    }
    arguments.push("--".to_string());
    arguments.push(
        root.join("owner.lock")
            .to_str()
            .ok_or(TelemetryError("UNICODEENCODEERROR"))?
            .to_string(),
    );
    let request = CommandSpec {
        arguments,
        limit: ROUTER_LSOF_MAX,
        timeout: Duration::from_millis(500),
        cancel: None,
        ok_codes: vec![0, 1],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: Vec::new(),
        env_set: Vec::new(),
    };
    let Ok(listing) = bounded_command(runner, &request) else {
        return Ok(None);
    };
    let Ok(parsed) = parse_lsof(&listing) else {
        return Ok(None);
    };
    Ok(Some(openers(parsed)))
}

// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
fn listener_owner(listing: &str, port: u16) -> Option<PyInt> {
    let mut pid = None;
    let mut owner = None;
    let names = [format!("127.0.0.1:{port}"), format!("*:{port}")];
    for line in splitlines(listing) {
        if let Some(raw) = line.strip_prefix('p') {
            pid = lsof_pid(raw).ok()?;
        } else if let Some(name) = line.strip_prefix('n') {
            if names.iter().any(|candidate| candidate == name) {
                let candidate = pid.as_ref()?;
                if candidate == "0" || owner.as_ref().is_some_and(|seen| seen != candidate) {
                    return None;
                }
                owner = Some(candidate.clone());
            }
        }
    }
    Some(PyInt::from_digits(false, &owner?))
}

// telemetry.py: def _listener_executable(pid: int) -> str | None
pub fn listener_executable(pid: PyInt) -> Option<PathBuf> {
    let digits = pid.lexeme();
    let low = digits
        .trim_start_matches('-')
        .bytes()
        .fold(0i32, |acc, digit| {
            acc.wrapping_mul(10).wrapping_add(i32::from(digit - b'0'))
        });
    let pid = if pid.is_negative() {
        low.wrapping_neg()
    } else {
        low
    };
    agiw_posix_sys::process_path(pid)?
        .into_string()
        .ok()
        .map(PathBuf::from)
}

// telemetry.py: def _inventory_listener(port: int) -> tuple[int, str, str] | None
pub fn inventory_listener<R, E>(
    runner: &mut R,
    executable: &mut E,
    roots: &TelemetryRoots,
    port: u16,
) -> Option<(PyInt, String, String)>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
    E: FnMut(PyInt) -> Option<PathBuf>,
{
    let request = CommandSpec {
        arguments: vec![
            "/usr/sbin/lsof".to_string(),
            "-nP".to_string(),
            "-b".to_string(),
            "-w".to_string(),
            "-a".to_string(),
            format!("-i4TCP:{port}"),
            "-sTCP:LISTEN".to_string(),
            "-F".to_string(),
            "pfn".to_string(),
        ],
        limit: 8192,
        timeout: Duration::from_millis(500),
        cancel: None,
        ok_codes: vec![0, 1],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: Vec::new(),
        env_set: Vec::new(),
    };
    let listing = bounded_command(runner, &request).ok()?;
    let pid = listener_owner(&listing, port)?;
    let found = executable(pid.clone())?;
    let path = found.to_str()?;
    let accepted = [
        roots
            .system_applications
            .join("LM Studio.app/Contents/MacOS/LM Studio"),
        roots
            .home
            .join("Applications/LM Studio.app/Contents/MacOS/LM Studio"),
    ];
    accepted
        .iter()
        .any(|path| path.as_os_str() == found.as_os_str())
        .then(|| (pid, "lmstudio".to_string(), path.to_string()))
}

// telemetry.py: def _find_lms() -> str | None
fn executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|info| info.is_file() && agiw_posix_sys::access_executable(path))
}

// telemetry.py: def _find_lms() -> str | None
fn path_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|info| !info.is_dir() && agiw_posix_sys::access_executable(path))
}

// telemetry.py: def _find_lms() -> str | None
pub fn find_lms(roots: &TelemetryRoots, path: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(path) = path
        .or(Some(roots.default_search_path.as_os_str()))
        .filter(|value| !value.is_empty())
    {
        for directory in std::env::split_paths(path) {
            let candidate = directory.join("lms");
            if path_executable(&roots.current_dir.join(&candidate)) {
                return Some(candidate);
            }
        }
    }
    let fixed = roots.home.join(".lmstudio/bin/lms");
    executable_file(&roots.current_dir.join(&fixed)).then_some(fixed)
}

// telemetry.py: def _is_lmstudio_executable(path: str) -> bool
fn is_lmstudio_executable(path: &str) -> bool {
    path.ends_with("/LM Studio.app/Contents/MacOS/LM Studio")
        || path.rsplit('/').next() == Some("llmster")
}

// telemetry.py: def _require_lmstudio_running() -> None
pub(crate) fn require_lmstudio_running(
    runner: &mut impl FnMut(&CommandSpec) -> CommandOutcome,
) -> Result<(), LmsError> {
    #[cfg(test)]
    tests::LMSTUDIO_PROBED.set(true);
    let request = CommandSpec {
        arguments: vec![
            "/bin/ps".into(),
            "-axo".into(),
            "uid=,comm=".into(),
            "-ww".into(),
        ],
        limit: LMSTUDIO_PROCESS_MAX,
        timeout: Duration::from_secs(1),
        cancel: None,
        ok_codes: vec![0],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: Vec::new(),
        env_set: Vec::new(),
    };
    let listing =
        bounded_command(runner, &request).map_err(|error| LmsError::process_check(error.into()))?;
    let mut rows = splitlines(&listing)
        .into_iter()
        .filter_map(|line| strip(line).split_once(isspace))
        .peekable();
    if rows.peek().is_none() {
        return Err(LmsError::process_check(LmsError {
            kind: TelemetryError("VALUEERROR"),
            message: Some("process table is empty"),
            cause: None,
        }));
    }
    let uid = agiw_posix_sys::getuid().to_string();
    if rows.any(|(owner, path)| owner == uid && is_lmstudio_executable(lstrip(path))) {
        return Ok(());
    }
    Err(LmsError {
        kind: LMSTUDIO_NOT_RUNNING,
        message: Some("LM Studio is not running"),
        cause: None,
    })
}

// telemetry.py: def _lms_environment(*, automatic_unload=False)
// CPython 3.13, Modules/_io/textio.c: _io_TextIOWrapper_read_impl, textiowrapper_read_chunk
fn read_lms_pointer(mut file: impl Read) -> std::io::Result<String> {
    let mut remaining = 4096;
    let mut size_hint = remaining;
    let mut bytes = Vec::new();
    let mut text = String::new();
    loop {
        // read1() issues one raw read. A short nonempty read does not flush the decoder.
        let pending = bytes.len();
        bytes.resize(pending + size_hint.max(8192), 0);
        let count = match file.read(&mut bytes[pending..]) {
            Ok(n) => n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                bytes.truncate(pending);
                continue;
            }
            Err(error) => return Err(error),
        };
        bytes.truncate(pending + count);

        // Validate the entire chunk before taking the requested characters.
        // CPython 3.13, Objects/unicodeobject.c: PyUnicode_DecodeUTF8Stateful
        // also defers ED A0..BF until the third byte or EOF.
        let mut end = bytes.len();
        if let Err(error) = std::str::from_utf8(&bytes) {
            let tail = &bytes[error.valid_up_to()..];
            if count == 0 || (error.error_len().is_some() && !matches!(tail, [0xed, 0xa0..=0xbf])) {
                return Err(std::io::Error::new(ErrorKind::InvalidData, error));
            }
            end = error.valid_up_to();
        }
        // _PyIncrementalNewlineDecoder_decode keeps a final CR with any
        // undecoded UTF-8 until it can distinguish CR from CRLF.
        if count != 0 && bytes[..end].ends_with(b"\r") {
            end -= 1;
        }
        let decoded = std::str::from_utf8(&bytes[..end])
            .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
        let chunk = universal_newlines(decoded);
        let chars = chunk.chars().count();
        text.extend(chunk.chars().take(remaining));
        if chars >= remaining || (count == 0 && chars == 0) {
            return Ok(text);
        }
        bytes.drain(..end);
        remaining -= chars;
        size_hint = if chars > 0 && count > chars {
            (count as f64 / chars as f64 * remaining as f64) as usize
        } else {
            remaining
        };
    }
}

// telemetry.py: def _lms_environment(*, automatic_unload=False)
pub(crate) fn lms_environment(
    home: &Path,
    current_dir: &Path,
    automatic_unload: bool,
) -> Result<Vec<(String, OsString)>, TelemetryError> {
    const INFO: &str = "LMS_API_SERVER_INFO_PATH";
    let pointer = current_dir.join(home).join(".lmstudio-home-pointer");
    let named = std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NONBLOCK)
        .open(pointer)
        .and_then(|file| {
            if !file.metadata()?.is_file() {
                return Err(ErrorKind::InvalidData.into());
            }
            read_lms_pointer(file)
        });
    // Only the observer honors an explicitly empty override.
    let info = match std::env::var_os(INFO).filter(|v| !automatic_unload || !v.is_empty()) {
        Some(value) => value,
        None => {
            let home = match named.as_deref().map(strip).map(Path::new) {
                Ok(path) if path.is_absolute() => pathlib_path(path)?,
                _ => pathlib_path(&home.join(".lmstudio"))?,
            };
            home.join(".internal/http-server.json").into_os_string()
        }
    };
    Ok(vec![(INFO.into(), info)])
}

// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
pub fn bounded_lms_json<R>(
    runner: &mut R,
    roots: &TelemetryRoots,
    path: Option<&OsStr>,
    arguments: &[String],
    limit: usize,
    timeout: Duration,
) -> Result<Value, LmsError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let executable = find_lms(roots, path).ok_or(TelemetryError("FILENOTFOUNDERROR"))?;
    require_lmstudio_running(runner)?;
    let mut command = vec![roots
        .current_dir
        .join(executable)
        .to_str()
        .ok_or(TelemetryError("UNICODEENCODEERROR"))?
        .to_string()];
    command.extend_from_slice(arguments);
    let request = CommandSpec {
        arguments: command,
        limit,
        timeout,
        cancel: None,
        ok_codes: vec![0],
        merge_stderr: false,
        return_on_exit: true,
        kill_process_group: true,
        env_remove: Vec::new(),
        // If the process exits after the check, lms must only try to connect.
        env_set: lms_environment(&roots.home, &roots.current_dir, false)?,
    };
    let raw = bounded_command(runner, &request)?;
    json::decode(&raw, json::LOADS).map_err(|code| TelemetryError(code).into())
}

// telemetry.py: def _bounded_lms() -> dict[str, Any]
pub fn bounded_lms<R>(
    runner: &mut R,
    roots: &TelemetryRoots,
    path: Option<&OsStr>,
) -> Result<Value, LmsError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let value = bounded_lms_json(
        runner,
        roots,
        path,
        &["ps".to_string(), "--json".to_string()],
        MAX_CLI,
        LMS_COMMAND_TIMEOUT,
    )?;
    if !matches!(value, Value::Array(_)) {
        return Err(TelemetryError("VALUEERROR").into());
    }
    Ok(Value::object(vec![("models", value)]))
}

// telemetry.py: def _lms_server_status() -> dict[str, Any] | None
pub fn lms_server_status<R, C>(
    runner: &mut R,
    clock: &mut C,
    roots: &TelemetryRoots,
    path: Option<&OsStr>,
    cache: &mut LmsStatusCache,
) -> Option<Value>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
    C: FnMut() -> f64,
{
    lms_server_status_with_path(runner, clock, roots, || path.map(OsStr::to_owned), cache)
}

// telemetry.py: def _lms_server_status()
pub(crate) fn lms_server_status_with_path(
    runner: &mut impl FnMut(&CommandSpec) -> CommandOutcome,
    clock: &mut impl FnMut() -> f64,
    roots: &TelemetryRoots,
    path: impl FnOnce() -> Option<OsString>,
    cache: &mut LmsStatusCache,
) -> Option<Value> {
    let now = clock();
    if now < cache.next_check {
        return cache.value.clone();
    }
    let result = bounded_lms_json(
        runner,
        roots,
        path().as_deref(),
        &[
            "server".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ],
        LMS_STATUS_MAX,
        LMS_COMMAND_TIMEOUT,
    );
    let retry = matches!(&result, Err(error) if error.kind == TelemetryError("FILENOTFOUNDERROR"))
        .then_some(LMS_STATUS_RETRY)
        .unwrap_or(0.0);
    let value = result
        .ok()
        .and_then(|payload| parse_lms_server_status(&payload).ok());
    cache.value.clone_from(&value);
    cache.next_check = now + retry;
    value
}

// telemetry.py: def _collect_lms_activity(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> list[dict[str, Any]]
fn push_source(sources: &mut Value, source: Value) {
    let Value::Array(rows) = sources else {
        panic!("sources annotation violated")
    };
    rows.push(source);
}

// telemetry.py: def _collect_lms_activity(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> list[dict[str, Any]]
fn downgrade_activity(models_by_id: &mut Value) {
    let Value::Object(rows) = models_by_id else {
        panic!("model map annotation violated")
    };
    for (_, row) in rows {
        match row.get("loaded") {
            Some(Value::Bool(true)) => row.set("state", Value::string("loaded")),
            Some(Value::Bool(false)) => row.set("state", Value::string("unloaded")),
            Some(_) => {}
            None => panic!("model row has loaded state"),
        }
    }
}

// telemetry.py: def _collect_lms_activity(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> list[dict[str, Any]]
fn lms_failure(sources: &mut Value, state: &str, detail: &str, complete: Option<bool>) {
    let mut source = Value::object(vec![
        ("id", Value::string("lms-ps")),
        ("label", Value::string("LM Studio activity")),
        ("state", Value::string(state.to_string())),
        ("ageSeconds", Value::Null),
    ]);
    if let Some(complete) = complete {
        source.set("modelsComplete", Value::Bool(complete));
    }
    source.set("detail", Value::string(detail));
    push_source(sources, source);
}

// telemetry.py: def _collect_lms_activity(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> list[dict[str, Any]]
pub fn collect_lms_activity<R>(
    runner: &mut R,
    roots: &TelemetryRoots,
    path: Option<&OsStr>,
    sampled: f64,
    sources: &mut Value,
    models_by_id: &mut Value,
) -> Value
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let payload = match bounded_lms(runner, roots, path) {
        Ok(payload) => payload,
        Err(error) if error.kind == TelemetryError("TIMEOUTERROR") => {
            lms_failure(sources, "unavailable", "lms status timed out", None);
            return Value::Array(Vec::new());
        }
        Err(error) => {
            let (state, detail) = match error.kind {
                LMSTUDIO_NOT_RUNNING => (
                    "unavailable",
                    "LM Studio is not running; loaded models were not sampled",
                ),
                LMSTUDIO_UNKNOWN => (
                    "unavailable",
                    "Could not tell whether LM Studio is running; loaded models were not sampled",
                ),
                _ => ("error", "lms status invalid or unavailable"),
            };
            lms_failure(sources, state, detail, None);
            downgrade_activity(models_by_id);
            return Value::Array(Vec::new());
        }
    };
    let mut rows = match parse_lms_detailed(&payload, sampled) {
        Ok(rows) => rows,
        Err(LmsFailure::Incomplete(detail)) => {
            lms_failure(sources, "error", detail, Some(false));
            return Value::Array(Vec::new());
        }
        Err(LmsFailure::MissingList) => {
            lms_failure(sources, "error", "lms status invalid or unavailable", None);
            downgrade_activity(models_by_id);
            return Value::Array(Vec::new());
        }
    };
    let observations = match merge_cli_rows(models_by_id, &mut rows, true) {
        Ok(observations) => observations,
        Err(TelemetryError("_INCOMPLETEINVENTORYERROR")) => {
            lms_failure(
                sources,
                "error",
                "Local inventory incomplete: instance identifier conflicts with another model key; this source cannot establish the loaded count",
                Some(false),
            );
            return Value::Array(Vec::new());
        }
        Err(TelemetryError(code)) => panic!("unexpected inventory merge refusal: {code}"),
    };
    let Value::Array(models) = payload.get("models").expect("bounded lms models") else {
        unreachable!("bounded lms wraps an array")
    };
    let Value::Array(parsed) = &rows else {
        unreachable!("parsed lms rows are an array")
    };
    let unique: HashSet<_> = parsed
        .iter()
        .map(|row| match row.get("id") {
            Some(Value::String(identifier)) => identifier,
            _ => panic!("parsed lms id is text"),
        })
        .collect();
    push_source(
        sources,
        Value::object(vec![
            ("id", Value::string("lms-ps")),
            ("label", Value::string("LM Studio activity")),
            ("state", Value::string("live")),
            ("modelsComplete", Value::Bool(unique.len() == models.len())),
            ("ageSeconds", Value::Float(0.0)),
            (
                "detail",
                Value::string("Loaded models and reported activity sampled"),
            ),
        ]),
    );
    observations
}

#[cfg(test)]
mod tests;
