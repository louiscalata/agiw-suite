use super::route::set_member;
use super::*;
use crate::activity::hex64;
use crate::py_int::PyInt;
use crate::telemetry_inventory::valid_model_id;
use crate::telemetry_records::finite;
use agiw_posix_sys::online_code_repair::{
    directory_names, openat_private, renameat_private, unlinkat_private, OpenPrivate,
};
use agiw_posix_sys::{getuid, openat_read, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{DirBuilder, Metadata, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};

const MARKER_KIND: &str = "codemode.nisi.pending.v1";
const DEFAULT_AUTHOR: &str = "google/gemma-4-26b-a4b-qat";
const ROUTE_ACTIVE_MESSAGE: &str =
    "An unresolved router run is open; Fix Nisi Inference never recovers Nisi \
    under it, so Nisi recovery was not attempted. If that run stopped on its own \
    Mac Nisi call, confirm the model server is idle, recover the marker yourself \
    with initiate-online-code-mode --nisi recover --confirm-server-idle, then \
    reconcile the run with --route reconcile-review-unavailable or --route \
    reconcile-finish-refused using the recovered file. Otherwise resolve the run \
    with its owner first.";

// online_code_repair.py: def __init__(self, reason)
fn unsafe_state(reason: impl Into<String>) -> Error {
    Error::new("_UNSAFE", reason)
}

// online_code_repair.py: def _private_dir_fd(path)
pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        })
}

// online_code_repair.py: def _private_dir_fd(path)
pub fn private_dir_fd(path: &Path) -> Result<File> {
    let dir = open_directory(path).map_err(|err| {
        unsafe_state(if err.kind() == io::ErrorKind::NotFound {
            "state directory is missing"
        } else {
            "state directory is linked or unreadable"
        })
    })?;
    let info = dir.metadata()?;
    if !info.is_dir() || info.uid() != getuid() || info.mode() & 0o077 != 0 {
        return Err(unsafe_state("state directory is not private"));
    }
    Ok(dir)
}

// online_code_repair.py: def _read_private(dir_fd, name, limit=NISI_MARKER_MAX_BYTES, subject="marker")
fn file_identity(info: &Metadata) -> (u64, u64) {
    (info.dev(), info.ino())
}

// online_code_repair.py: def _read_private(dir_fd, name, limit=NISI_MARKER_MAX_BYTES, subject="marker")
pub fn read_private(
    dir: &File,
    name: &OsStr,
    limit: u64,
    subject: &str,
) -> Result<(Vec<u8>, Metadata)> {
    #[cfg(target_os = "macos")]
    const ELOOP: i32 = 62;
    #[cfg(target_os = "linux")]
    const ELOOP: i32 = 40;
    let file = openat_read(dir, name, false).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            let filename = mem_guard_common::filename(Path::new(name));
            let refusal = mem_guard_common::os_error(&err, Some(filename), None);
            Error::new(refusal.code(), refusal.text())
        } else if err.raw_os_error() == Some(ELOOP) {
            unsafe_state(format!("{subject} is a symbolic link"))
        } else {
            unsafe_state(format!("{subject} cannot be opened"))
        }
    })?;
    let before = file.metadata()?;
    let refuse = |reason: &str| unsafe_state(format!("{subject} {reason}"));
    if !before.is_file() {
        return Err(refuse("is not a regular file"));
    }
    if before.uid() != getuid() {
        return Err(refuse("is not owned by this user"));
    }
    if before.mode() & 0o7777 != 0o600 {
        return Err(refuse("mode is not 0600"));
    }
    if before.nlink() != 1 {
        return Err(refuse("has another hard link"));
    }
    if before.len() > limit {
        return Err(refuse("is larger than 4 KiB"));
    }
    let mut raw = Vec::new();
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut raw)?;
    let after = file.metadata()?;
    let stamp = |info: &Metadata| {
        (
            file_identity(info),
            info.len(),
            info.mtime(),
            info.mtime_nsec(),
            info.ctime(),
            info.ctime_nsec(),
        )
    };
    if raw.len() as u64 != before.len() || stamp(&before) != stamp(&after) {
        return Err(refuse("changed while it was read"));
    }
    Ok((raw, before))
}

// online_code_repair.py: def _parse_nisi_marker(raw)
fn field_count(value: &Value) -> usize {
    match value {
        Value::Object(fields) => fields.len(),
        _ => 0,
    }
}

// online_code_repair.py: def _parse_nisi_marker(raw)
pub fn parse_nisi_marker(raw: &[u8]) -> Result<Value> {
    let value = decode(raw).map_err(|_| unsafe_state("marker is not valid JSON"))?;
    let count = field_count(&value);
    if !matches!(count, 3 | 5)
        || text(field(&value, "kind")) != Some(MARKER_KIND)
        || !finite(field(&value, "started_unix"))
        || !hex64(field(&value, "input_sha256"))
        || (count == 5
            && (!text(field(&value, "runId")).is_some_and(|id| valid_run_id(id, 128))
                || set_member(field(&value, "operation"), &["answer", "review"])?.is_none()))
    {
        return Err(unsafe_state("marker is not a recognized form"));
    }
    Ok(value)
}

// online_code_repair.py: def _format_age(seconds)
pub fn format_age(seconds: f64) -> Result<String> {
    let seconds = seconds.max(0.0);
    if !seconds.is_finite() {
        return Err(Error::new(
            "OVERFLOWERROR",
            "cannot convert float infinity to integer",
        ));
    }
    if seconds >= 172800.0 {
        let (days, secs) = PyInt::from_f64(seconds).divmod(&PyInt::from_i128(86400));
        let hours = secs.divmod(&PyInt::from_i128(3600)).0;
        return Ok(format!("{} d {} h", days.lexeme(), hours.lexeme()));
    }
    let seconds = seconds as u64;
    Ok(match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
    })
}

// online_code_repair.py: def _lms_idle_verdict(listing)
pub fn lms_idle_verdict(listing: &Value) -> Result<(&'static str, String)> {
    let invalid = || Ok(("unknown", "lms=invalid".to_owned()));
    let Value::Array(items) = listing else {
        return invalid();
    };
    if items.len() > 256 {
        return invalid();
    }
    let mut llms = 0;
    for item in items {
        match set_member(field(item, "type"), &["llm", "embedding"])? {
            Some("embedding") => continue,
            Some("llm") => llms += 1,
            _ => return invalid(),
        }
        let (Some(status), Value::Integer(queued)) =
            (text(field(item, "status")), field(item, "queued"))
        else {
            return invalid();
        };
        if queued.starts_with('-') {
            return invalid();
        }
        if status != "idle" || queued != "0" {
            let label = if (1..=32).contains(&status.len())
                && status
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'-'))
            {
                status
            } else {
                "other"
            };
            return Ok(("busy", format!("lms=llm-{label}; queued={queued}")));
        }
    }
    Ok(("idle", format!("lms={llms}-llm-idle")))
}

// online_code_repair.py: def _lsof_sockets(text)
pub fn lsof_sockets(listing: &Value) -> Result<Value> {
    let invalid = |message| Error::new("VALUEERROR", message);
    let listing = text(listing)
        .filter(|s| s.chars().count() <= 65536)
        .ok_or_else(|| invalid("invalid socket listing"))?;
    let mut sockets: Vec<Value> = Vec::new();
    let mut pid = None;
    let mut command = None;
    let mut current: Option<usize> = None;
    for line in listing.split('\n').filter(|line| !line.is_empty()) {
        let (tag, value) = line
            .split_at_checked(1)
            .ok_or_else(|| invalid("unexpected socket listing field"))?;
        match tag {
            "p" => {
                if !(1..=10).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid("invalid pid"));
                }
                pid = Some(value.parse::<i128>().expect("pid"));
                command = None;
                current = None;
            }
            "c" if pid.is_some() && command.is_none() => command = Some(value),
            "f" if pid.is_some() => {
                current = Some(sockets.len());
                sockets.push(Value::object(vec![
                    ("pid", Value::integer(pid.expect("pid"))),
                    ("command", command.map_or(Value::Null, Value::string)),
                    ("name", Value::Null),
                    ("state", Value::Null),
                ]));
            }
            "n" if current.is_some_and(|i| field(&sockets[i], "name") == &Value::Null) => {
                sockets[current.expect("socket")].set("name", Value::string(value));
            }
            "T" if current.is_some() => {
                if let Some(state) = value.strip_prefix("ST=") {
                    let socket = &mut sockets[current.expect("socket")];
                    if field(socket, "state") != &Value::Null {
                        return Err(invalid("duplicate socket state"));
                    }
                    socket.set("state", Value::string(state));
                }
            }
            _ => return Err(invalid("unexpected socket listing field")),
        }
    }
    if sockets.iter().any(|item| {
        field(item, "name") == &Value::Null
            || !matches!(
                text(field(item, "state")),
                Some(
                    "CLOSED"
                        | "LISTEN"
                        | "SYN_SENT"
                        | "SYN_RCVD"
                        | "ESTABLISHED"
                        | "CLOSE_WAIT"
                        | "FIN_WAIT_1"
                        | "CLOSING"
                        | "LAST_ACK"
                        | "FIN_WAIT_2"
                        | "TIME_WAIT"
                )
            )
    }) {
        return Err(invalid("incomplete socket listing"));
    }
    Ok(Value::Array(sockets))
}

// online_code_repair.py: def _server_client_verdict(sockets, own_pid)
fn loopback_address(name: &str) -> bool {
    name.strip_prefix("127.0.0.1:").is_some_and(|port| {
        (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit())
    })
}

// online_code_repair.py: def _server_client_verdict(sockets, own_pid)
pub fn server_client_verdict(
    sockets: &Value,
    own_pid: u64,
    verified: Option<(&str, u16, u64)>,
) -> (&'static str, String) {
    let Some((host, port, listener)) = verified else {
        return ("unknown", "listener=identity-unverified".into());
    };
    let Value::Array(rows) = sockets else {
        return ("unknown", "listener=absent-or-not-lm-studio".into());
    };
    let address = format!("{host}:{port}");
    let wildcard = format!("*:{port}");
    let server = Value::integer(listener.into());
    let monitor = Value::integer(own_pid.into());
    let mut listening = false;
    for item in rows
        .iter()
        .filter(|item| text(field(item, "state")) == Some("LISTEN"))
    {
        let name = text(field(item, "name"));
        if (name != Some(&address) && name != Some(&wildcard)) || field(item, "pid") != &server {
            return ("unknown", "listener=absent-or-not-lm-studio".into());
        }
        listening = true;
    }
    if !listening {
        return ("unknown", "listener=absent-or-not-lm-studio".into());
    }
    let mut peers = Vec::new();
    let mut visible = HashSet::new();
    let (mut foreign, mut reads, mut half_closed) = (0, 0, 0);
    let invalid = || ("unknown", "socket=unrecognized".to_owned());
    for item in rows {
        match text(field(item, "state")) {
            Some("SYN_SENT" | "SYN_RCVD") => return ("busy", "clients=connecting".into()),
            Some("LISTEN" | "TIME_WAIT" | "CLOSED") => continue,
            Some("ESTABLISHED") => {}
            _ => half_closed += 1,
        }
        let Some((local, remote)) =
            text(field(item, "name")).and_then(|name| name.split_once("->"))
        else {
            return invalid();
        };
        if !loopback_address(local) || !loopback_address(remote) {
            return invalid();
        }
        let pid = field(item, "pid");
        if local == address && remote != address && pid == &server {
            peers.push(remote);
        } else if remote == address && local != address {
            visible.insert(local);
            if pid == &monitor {
                reads += 1;
            } else if pid != &server {
                foreign += 1;
            }
        } else {
            return invalid();
        }
    }
    let unseen = peers
        .into_iter()
        .filter(|peer| !visible.contains(peer))
        .count();
    if foreign != 0 || unseen != 0 {
        (
            "busy",
            format!("clients={foreign}; unseen-clients={unseen}; half-closed={half_closed}"),
        )
    } else {
        ("idle", format!("clients=0; monitor-reads={reads}"))
    }
}

pub type ResidentPair<'a> = (&'static str, Option<&'a str>, Option<&'a str>, usize);

// online_code_repair.py: def _resident_pair(listing)
pub fn resident_pair(listing: &Value) -> Result<ResidentPair<'_>> {
    let unavailable = Ok(("unavailable", None, None, 0));
    let Value::Array(items) = listing else {
        return unavailable;
    };
    if items.len() > 256 {
        return unavailable;
    }
    let mut identifiers = HashSet::new();
    let mut models = Vec::new();
    for item in items {
        let Some(kind @ ("llm" | "embedding")) =
            set_member(field(item, "type"), &["llm", "embedding"])?
        else {
            return unavailable;
        };
        let (Some(id), Some(key)) = (
            text(field(item, "identifier")),
            text(field(item, "modelKey")),
        ) else {
            return unavailable;
        };
        if !valid_model_id(id) || !valid_model_id(key) {
            return unavailable;
        }
        identifiers.insert(id);
        if kind == "llm" {
            if key != id {
                return Ok(("ambiguous", None, None, 0));
            }
            models.push(id);
        }
    }
    if identifiers.len() != items.len() {
        return Ok(("ambiguous", None, None, 0));
    }
    if models.len() < 2 {
        return Ok(("missing", None, None, models.len()));
    }
    models.sort_unstable();
    let author = if models.contains(&DEFAULT_AUTHOR) {
        DEFAULT_AUTHOR
    } else {
        models[0]
    };
    let reviewer = models.iter().copied().find(|id| *id != author);
    Ok(("resident", Some(author), reviewer, models.len()))
}

// online_code_repair.py: def lms_ps_listing()
pub fn lms_ps_listing() -> Result<Value> {
    lms_ps_listing_with(
        || {
            crate::model_control::find_lms(&home()).map_err(|e| {
                Error::new(
                    "CONTROLERROR",
                    e.message.into_string().expect("fixed CLI error"),
                )
            })
        },
        bounded_command,
    )
}

// online_code_repair.py: def lms_ps_listing()
pub fn lms_ps_listing_with(
    find: impl FnOnce() -> Result<PathBuf>,
    command: impl FnOnce(Vec<String>, usize, f64, &[i32]) -> Result<String>,
) -> Result<Value> {
    raise_if_cancelled(current_owner().as_deref())?;
    let lms = find()?;
    let output = command(
        vec![
            lms.into_os_string().into_string().expect("UTF-8 LMS path"),
            "ps".into(),
            "--json".into(),
        ],
        524288,
        5.0,
        &[0],
    )?;
    strict_json(output.as_bytes())
}

// online_code_repair.py: def loopback_api_sockets()
pub fn loopback_api_sockets() -> Result<String> {
    loopback_api_sockets_with(
        verified_direct_endpoint,
        bounded_command,
        inventory_listener,
    )
}

// online_code_repair.py: def loopback_api_sockets()
pub fn loopback_api_sockets_with(
    verify: impl FnOnce() -> Option<VerifiedEndpoint>,
    command: impl FnOnce(Vec<String>, usize, f64, &[i32]) -> Result<String>,
    listener: impl FnOnce(u16) -> Option<Listener>,
) -> Result<String> {
    raise_if_cancelled(current_owner().as_deref())?;
    let (host, port, original) =
        verify().ok_or_else(|| Error::new("VALUEERROR", "native endpoint identity unavailable"))?;
    let mut arguments = vec!["/usr/sbin/lsof", "-nP", "-b", "-w", "-F", "pcnT"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    arguments.push(format!("-iTCP@{host}:{port}"));
    let output = command(arguments, 65536, 5.0, &[0, 1])?;
    if listener(port) != Some(original) {
        return Err(Error::new("VALUEERROR", "native endpoint listener changed"));
    }
    Ok(output)
}

pub struct RouterHold {
    lock: OwnerLock,
    _mark: Box<dyn Guard>,
}

impl AsRef<File> for RouterHold {
    // online_code_repair.py: def _hold_router_owner(path)
    fn as_ref(&self) -> &File {
        self.lock.as_ref()
    }
}

// online_code_repair.py: def _hold_router_owner(path)
pub fn hold_router_owner(path: Option<&Path>) -> (&'static str, Option<RouterHold>) {
    let Some(path) = path else {
        return ("not-configured", None);
    };
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ("absent", None),
        Err(_) => return ("busy", None),
    };
    let mark = monitor_router_hold();
    let Some(lock) = OwnerLock::acquire(file, path) else {
        return ("busy", None);
    };
    ("held", Some(RouterHold { lock, _mark: mark }))
}

// online_code_repair.py: def _write_all(fd, data)
fn write_all(mut file: &File, mut remaining: &[u8]) -> io::Result<()> {
    while !remaining.is_empty() {
        let written = file.write(remaining)?;
        if written == 0 || written > remaining.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "journal write made no progress",
            ));
        }
        remaining = &remaining[written..];
    }
    Ok(())
}

// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
fn journal_finite(value: &Value) -> bool {
    match value {
        Value::Float(n) => n.is_finite(),
        Value::Object(entries) => entries.iter().all(|(_, v)| journal_finite(v)),
        Value::Array(items) => items.iter().all(journal_finite),
        _ => true,
    }
}

// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
pub fn append_journal(path: &Path, record: &Value, max_bytes: usize) -> bool {
    if !journal_finite(record) {
        return false;
    }
    let serialize = |value| json::dumps(value, json::DUMPS_COMPACT) + "\n";
    let mut line = serialize(record);
    if line.len() > 16384 {
        let mut shortened = Value::object(
            ["kind", "action", "operationId", "finishedUnix", "status"]
                .into_iter()
                .map(|key| (key, field(record, key).clone()))
                .collect(),
        );
        shortened.set("truncated", Value::Bool(true));
        line = serialize(&shortened);
    }
    append_line(path, line.as_bytes(), max_bytes).unwrap_or(false)
}

// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
fn append_line(path: &Path, line: &[u8], max_bytes: usize) -> io::Result<bool> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    if !parent.as_os_str().is_empty() {
        if let Some(ancestor) = parent.parent() {
            fs::create_dir_all(ancestor)?;
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let dir = open_directory(parent)?;
    let info = dir.metadata()?;
    if !info.is_dir() || info.uid() != getuid() || info.mode() & 0o022 != 0 {
        return Ok(false);
    }
    let file = openat_private(&dir, name, OpenPrivate::Append)?;
    let info = file.metadata()?;
    if !private_file(&info) {
        return Ok(false);
    }
    let size = info.len();
    if size > 0 {
        let mut last = [0];
        file.read_exact_at(&mut last, size - 1)?;
        if last != *b"\n" {
            return Ok(false);
        }
    }
    if size + line.len() as u64 <= max_bytes as u64 {
        write_all(&file, line)?;
        return Ok(true);
    }
    let keep = (max_bytes / 2) as u64;
    let mut tail = vec![0; size.min(keep) as usize];
    file.read_exact_at(&mut tail, size.saturating_sub(keep))?;
    let start = if size > keep {
        tail.iter()
            .position(|b| *b == b'\n')
            .map_or(tail.len(), |i| i + 1)
    } else {
        0
    };
    tail.extend_from_slice(line);
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".{}.tmp", std::process::id()));
    let out = openat_private(&dir, &temporary, OpenPrivate::Exclusive)?;
    let result = write_all(&out, &tail[start..]).and_then(|()| out.sync_all());
    drop(out);
    if let Err(error) = result.and_then(|()| renameat_private(&dir, &temporary, name)) {
        let _ = unlinkat_private(&dir, &temporary);
        return Err(error);
    }
    Ok(true)
}

// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
fn private_file(info: &Metadata) -> bool {
    info.is_file() && info.uid() == getuid() && info.mode() & 0o077 == 0 && info.nlink() == 1
}

struct Marker {
    raw: Vec<u8>,
    identity: (u64, u64),
    started: f64,
    digest: String,
    owner: String,
    operation: Option<String>,
}

// online_code_repair.py: def _fix_nisi_recover(self, marker)
fn recovered_name(name: &str) -> bool {
    name.strip_prefix("recovered-")
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|suffix| {
            suffix.len() == 32
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

impl OnlineCodeRepair {
    // online_code_repair.py: def _fix_nisi(self)
    pub(super) fn fix_nisi(&self) -> Outcome {
        self.fix_nisi_route_idle()?;
        let (required, _) = self.fix_nisi_owner_status("nisi-status")?;
        let done = if required || self.options.nisi_pending_path.symlink_metadata().is_ok() {
            self.step("nisi-status", "recovery-required", &[]);
            let (marker, age) = self.fix_nisi_marker()?;
            let (router, hold) = hold_router_owner(self.options.router_lock_path.as_deref());
            if router == "busy" {
                self.step("owner-lock", "router-busy", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "A route task started (the router owner lock is held or could not be \
                    checked); Nisi recovery was not attempted. Press Fix Nisi Inference \
                    again when it finishes.",
                ));
            }
            if router == "absent" {
                self.step("owner-lock", "router-absent", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "The router owner lock is missing, so it could not be held across the \
                    recovery; Nisi recovery was not attempted. Check the router state with \
                    --route status.",
                ));
            }
            self.fix_nisi_route_idle()?;
            self.fix_nisi_owner_lock(router)?;
            self.fix_nisi_server_idle()?;
            self.fix_nisi_recover(&marker)?;
            drop(hold);
            format!(
                "Recovered the Nisi marker through the launcher (age {}, owner {}, input {}).",
                age,
                marker.owner,
                &marker.digest[..12]
            )
        } else {
            self.step("nisi-status", "clear", &[]);
            "No Nisi marker needed recovery.".to_owned()
        };
        let gaps = [
            self.fix_nisi_pair()?,
            self.fix_nisi_jev()?,
            self.fix_nisi_verify()?,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if gaps.is_empty() {
            Ok((
                "ready",
                format!("Nisi Inference ready. {done} No model inference was run."),
            ))
        } else {
            Ok((
                "needs-action",
                format!(
                    "{done} Nisi Inference not ready: {}. No model inference was run.",
                    gaps.join("; ")
                ),
            ))
        }
    }

    // online_code_repair.py: def _fix_nisi_route_idle(self)
    fn nisi_status_call(&self, args: &[&str], timeout: f64) -> Result<(i32, Value)> {
        match self.call(args, None, timeout) {
            Err(err) if err.is_status_failure() => Ok((-1, Value::Null)),
            reply => reply,
        }
    }

    // online_code_repair.py: def _fix_nisi_route_idle(self)
    fn fix_nisi_route_idle(&self) -> Result<()> {
        let (code, value) = self.nisi_status_call(ROUTE_STATUS, 12.0)?;
        if code == 3 && text(field(&value, "code")) == Some("ROUTER_OWNER_BUSY") {
            self.step("route-status", "busy", &[]);
            return Err(Error::stop(
                "needs-action",
                "A route task holds the router owner; Nisi recovery was not attempted. Press \
                Fix Nisi Inference again when it finishes.",
            ));
        }
        if let Some((step, message)) = route_status_refusal(code, &value) {
            self.step("route-status", step, &[]);
            return Err(Error::stop(
                "needs-action",
                message + " Nisi recovery was not attempted.",
            ));
        }
        let active = field(&value, "active");
        if code != 0
            || field_count(&value) != 2
            || !value.contains_key("active")
            || field(&value, "schemaVersion") != &Value::integer(1)
            || !matches!(active, Value::Null | Value::Object(_))
        {
            self.step("route-status", "unavailable", &[]);
            return Err(Error::stop(
                "error",
                "Router status is unavailable or invalid; Nisi recovery was not attempted.",
            ));
        }
        if active != &Value::Null {
            if let Some(id) = text(field(active, "runId")).filter(|id| valid_run_id(id, 80)) {
                self.step("route-status", "active", &[("runId", id)]);
            } else {
                self.step("route-status", "active", &[]);
            }
            return Err(Error::stop("needs-action", ROUTE_ACTIVE_MESSAGE));
        }
        self.step("route-status", "idle", &[]);
        Ok(())
    }

    // online_code_repair.py: def _fix_nisi_owner_status(self, step="nisi-status")
    fn fix_nisi_owner_status(&self, step: &str) -> Result<(bool, bool)> {
        let (code, value) = self.nisi_status_call(NISI_STATUS, 12.0)?;
        let nisi = field(&value, "nisi");
        let status = text(field(nisi, "status"));
        let required = field(nisi, "recoveryRequired");
        if code != 0
            || field_count(&value) != 2
            || text(field(&value, "kind")) != Some("codemode.integrations.v1")
            || field_count(nisi) != 6
            || !matches!(status, Some("ADAPTER_PRESENT" | "NOT_RUN"))
            || !matches!(required, Value::Bool(_))
            || text(field(nisi, "root")).is_none()
            || text(field(nisi, "ownership_scope")).is_none()
            || text(field(nisi, "model_inference")) != Some("NOT_RUN")
            || text(field(nisi, "workflow_acceptance")) != Some("NOT_RUN")
        {
            self.step(step, "unavailable", &[]);
            return Err(Error::stop(
                "error",
                "Nisi owner status is unavailable or invalid; Nisi recovery was not attempted.",
            ));
        }
        Ok((
            required == &Value::Bool(true),
            status == Some("ADAPTER_PRESENT"),
        ))
    }

    // online_code_repair.py: def _read_nisi_marker(self)
    fn state_directory(&self) -> Result<&Path> {
        self.options
            .nisi_pending_path
            .parent()
            .map(|path| {
                if path.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    path
                }
            })
            .ok_or_else(|| unsafe_state("state directory is missing"))
    }

    // online_code_repair.py: def _read_nisi_marker(self)
    fn read_nisi_marker(&self) -> Result<Marker> {
        let dir = private_dir_fd(self.state_directory()?)?;
        let name = self
            .options
            .nisi_pending_path
            .file_name()
            .ok_or_else(|| unsafe_state("marker cannot be opened"))?;
        let (raw, info) = read_private(&dir, name, 4096, "marker")?;
        let value = parse_nisi_marker(&raw)?;
        Ok(Marker {
            raw,
            identity: file_identity(&info),
            started: number(field(&value, "started_unix")).expect("finite marker timestamp"),
            digest: text(field(&value, "input_sha256"))
                .expect("validated marker digest")
                .into(),
            owner: text(field(&value, "runId"))
                .unwrap_or("anonymous (legacy)")
                .into(),
            operation: text(field(&value, "operation")).map(str::to_owned),
        })
    }

    // online_code_repair.py: def _fix_nisi_marker(self)
    fn fix_nisi_marker(&self) -> Result<(Marker, String)> {
        let marker = match self.read_nisi_marker() {
            Ok(marker) => marker,
            Err(err) if err.code == "FILENOTFOUNDERROR" => {
                self.step("marker", "missing", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "The Nisi pending marker disappeared during the check (another owner may have \
                    recovered it). Press Fix Nisi Inference again.",
                ));
            }
            Err(err) if err.code == "_UNSAFE" => {
                self.step("marker", "unsafe", &[("evidence", &err.message)]);
                return Err(Error::stop(
                    "needs-action",
                    format!(
                        "The Nisi pending marker failed its private-file checks ({}); it was not \
                        recovered. Inspect it with its owner.",
                        err.message
                    ),
                ));
            }
            Err(err) => return Err(err),
        };
        let age = (self.options.clock)() - marker.started;
        let formatted = format_age(age)?;
        let digest = &marker.digest[..12];
        let evidence = format!(
            "kind={MARKER_KIND}; age={formatted}; input={digest}; owner={}",
            marker.owner
        );
        let age_seconds = if age.is_finite() {
            PyInt::from_f64(age).lexeme()
        } else {
            "unknown".to_owned()
        };
        let mut ids = vec![
            ("evidence", evidence.as_str()),
            ("ageSeconds", &age_seconds),
            ("inputSha256", digest),
            ("owner", &marker.owner),
        ];
        if let Some(operation) = &marker.operation {
            ids.push(("runId", &marker.owner));
            ids.push(("operation", operation));
        }
        if !age.is_finite() || age < -5.0 {
            self.step("marker", "future-dated", &ids);
            return Err(Error::stop(
                "needs-action",
                "The Nisi pending marker is dated in the future; it was not recovered. Check \
                the Mac clock and inspect the marker with its owner.",
            ));
        }
        if age < 600.0 {
            self.step("marker", "too-young", &ids);
            return Err(Error::stop(
                "needs-action",
                format!(
                    "The Nisi pending marker is only {formatted} old; recovery waits until it is \
                    at least 10 min old so a slow call can settle. Nothing was changed."
                ),
            ));
        }
        self.step("marker", "stale", &ids);
        Ok((marker, formatted))
    }

    // online_code_repair.py: def _fix_nisi_owner_lock(self, *, router)
    fn fix_nisi_owner_lock(&self, router: &str) -> Result<()> {
        let refuse = |step, message| {
            self.step("owner-lock", step, &[]);
            Error::stop("needs-action", message)
        };
        let parent = self.state_directory()?;
        let file = match private_dir_fd(parent).and_then(|dir| {
            openat_private(&dir, OsStr::new("owner.lock"), OpenPrivate::ReadWrite)
                .map_err(Error::from)
        }) {
            Ok(file) => file,
            Err(err) if err.code == "FILENOTFOUNDERROR" => {
                return Err(refuse(
                    "missing",
                    "The Nisi owner lock is missing; Nisi recovery was not attempted.",
                ))
            }
            Err(_) => {
                return Err(refuse(
                    "unsafe",
                    "The Nisi owner lock is linked or unsafe; Nisi recovery was not attempted.",
                ))
            }
        };
        if !private_file(&file.metadata()?) {
            return Err(refuse(
                "unsafe",
                "The Nisi owner lock is not private; Nisi recovery was not attempted.",
            ));
        }
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(refuse(
                    "busy",
                    "A Nisi call is still running; not recovering.",
                ))
            }
            Err(TryLockError::Error(_)) => {
                return Err(refuse(
                    "unavailable",
                    "The Nisi owner lock could not be checked; Nisi recovery was not attempted.",
                ))
            }
        }
        if !lock_matches_path(&file, &parent.join("owner.lock")) {
            return Err(refuse(
                "changed",
                "The Nisi owner lock changed; Nisi recovery was not attempted.",
            ));
        }
        file.unlock()?;
        drop(file);
        self.step(
            "owner-lock",
            "free",
            &[("evidence", &format!("nisi=free; router={router}"))],
        );
        Ok(())
    }

    // online_code_repair.py: def _server_sample(self)
    fn lms_listing(&self) -> Result<Value> {
        match self.options.lms_ps.as_ref().map(|probe| probe()) {
            Some(Ok(value)) => Ok(value),
            Some(Err(err))
                if err.is_status_failure() || matches!(err.code, "CONTROLERROR" | "TYPEERROR") =>
            {
                self.check_cancelled()?;
                Ok(Value::Null)
            }
            Some(Err(err)) => Err(err),
            None => Ok(Value::Null),
        }
    }

    // online_code_repair.py: def _server_sample(self)
    fn server_sample(&self) -> Result<(&'static str, String)> {
        self.check_cancelled()?;
        let listing = self.lms_listing()?;
        let (lms, evidence) = if listing == Value::Null {
            ("unknown", "lms=unavailable".to_owned())
        } else {
            lms_idle_verdict(&listing)?
        };
        self.check_cancelled()?;
        if lms != "idle" {
            return Ok((lms, evidence));
        }
        let sockets = self
            .options
            .loopback_sockets
            .as_ref()
            .map(|probe| probe().and_then(|listing| lsof_sockets(&Value::string(listing))));
        self.check_cancelled()?;
        let sockets = match sockets {
            Some(Ok(sockets)) => sockets,
            Some(Err(err)) if err.code == "_CANCELLED" || err.status.is_some() => return Err(err),
            _ => return Ok(("unknown", format!("{evidence}; sockets=unavailable"))),
        };
        let verified = (self.options.verified_listener)();
        let (verdict, clients) = server_client_verdict(
            &sockets,
            std::process::id().into(),
            verified
                .as_ref()
                .map(|(host, port, pid)| (host.as_str(), *port, *pid)),
        );
        Ok((verdict, format!("{evidence}; {clients}")))
    }

    // online_code_repair.py: def _fix_nisi_server_idle(self)
    fn fix_nisi_server_idle(&self) -> Result<()> {
        let mut evidence = Vec::new();
        for i in 1..=2 {
            if i > 1 {
                self.pause(2.0)?;
            }
            let (verdict, sample) = self.server_sample()?;
            evidence.push(format!("sample{i}: {sample}"));
            if verdict != "idle" {
                self.step(
                    "server-idle",
                    verdict,
                    &[("evidence", &evidence.join("; "))],
                );
                return Err(Error::stop(
                    "needs-action",
                    "The local model server is busy or its state is unknown; Nisi recovery \
                    was not attempted. Try again when it is idle.",
                ));
            }
        }
        self.step("server-idle", "idle", &[("evidence", &evidence.join("; "))]);
        Ok(())
    }

    // online_code_repair.py: def _recovered_names(self)
    fn recovered_names(&self) -> Result<HashSet<OsString>> {
        let dir = private_dir_fd(self.state_directory()?)?;
        Ok(directory_names(dir)?
            .into_iter()
            .filter(|name| name.as_encoded_bytes().starts_with(b"recovered-"))
            .collect())
    }

    // online_code_repair.py: def _fix_nisi_recover(self, marker)
    fn read_recovered(&self, before: &HashSet<OsString>) -> Result<(String, Vec<u8>, Metadata)> {
        let after = self.recovered_names()?;
        let mut new = after.difference(before);
        let name = new
            .next()
            .and_then(|name| name.to_str())
            .filter(|name| new.next().is_none() && recovered_name(name))
            .ok_or_else(|| unsafe_state("unexpected recovered files"))?;
        let dir = private_dir_fd(self.state_directory()?)?;
        let (raw, info) = read_private(&dir, OsStr::new(name), 4096, "recovered marker")?;
        Ok((name.to_owned(), raw, info))
    }

    // online_code_repair.py: def _fix_nisi_recover(self, marker)
    fn fix_nisi_recover(&self, marker: &Marker) -> Result<()> {
        let refuse = |step, message| {
            self.step("recover", step, &[]);
            Error::stop("needs-action", message)
        };
        let same = match self.read_nisi_marker() {
            Ok(current) => current.raw == marker.raw && current.identity == marker.identity,
            Err(err) if matches!(err.code, "_UNSAFE" | "FILENOTFOUNDERROR") => false,
            Err(err) => return Err(err),
        };
        if !same {
            return Err(refuse(
                "marker-changed",
                "The Nisi pending marker changed before recovery; nothing was recovered. Press \
                Fix Nisi Inference again.",
            ));
        }
        let before = self.recovered_names().map_err(|_| {
            self.step(
                "recover",
                "not-run",
                &[("evidence", "state listing unavailable")],
            );
            Error::stop(
                "needs-action",
                "The Nisi state directory could not be listed; nothing was recovered.",
            )
        })?;
        let (code, value) = match self.call(NISI_RECOVER, None, 15.0) {
            Ok(reply) => reply,
            Err(err) if err.code == "_CANCELLED" => {
                self.step("recover", "interrupted", &[]);
                return Err(err);
            }
            Err(err) if err.code == "TIMEOUTEXPIRED" => return Err(refuse(
                "no-answer",
                "The launcher's recover did not answer within 15 s; its outcome is unknown and \
                it was not retried. Check Nisi status before retrying.",
            )),
            Err(err) if err.status.is_some() || err.code == "TYPEERROR" => return Err(err),
            Err(_) => return Err(refuse(
                "invalid",
                "The launcher's recover returned no readable result; it was not retried. Check \
                Nisi status before retrying.",
            )),
        };
        if code == 3 && text(field(&value, "code")) == Some("NISI_OWNER_BUSY") {
            return Err(refuse(
                "owner-busy",
                "A Nisi call took the owner lock; the launcher did not recover. \
                Try again when it finishes.",
            ));
        }
        if code != 0
            || field_count(&value) != 4
            || text(field(&value, "kind")) != Some("codemode.integrations.v1")
            || text(field(&value, "status")) != Some("RECOVERY_ACKNOWLEDGED")
            || text(field(&value, "remoteInferenceStopped")) != Some("NOT_OBSERVED")
            || text(field(&value, "certification")) != Some("NOT_RUN")
        {
            return Err(refuse(
                "invalid",
                "The launcher's recover returned an unexpected result; it was not retried. \
                Check Nisi status before retrying.",
            ));
        }
        if self.options.nisi_pending_path.symlink_metadata().is_ok() {
            return Err(refuse(
                "marker-still-present",
                "The launcher acknowledged recovery, but the Nisi pending marker is still \
                present. Inspect the Nisi state with its owner.",
            ));
        }
        let (name, raw, info) = self.read_recovered(&before).map_err(|_| {
            refuse(
                "unconfirmed",
                "The launcher acknowledged recovery, but exactly one new private recovered \
                marker was not found. Inspect the Nisi state with its owner.",
            )
        })?;
        if raw != marker.raw || file_identity(&info) != marker.identity {
            self.step(
                "recover",
                "mismatch",
                &[("evidence", &format!("file={name}"))],
            );
            return Err(Error::stop(
                "needs-action",
                "The launcher acknowledged recovery, but the recovered marker is not the one \
                this check measured. Inspect the Nisi state with its owner.",
            ));
        }
        self.step(
            "recover",
            "acknowledged",
            &[(
                "evidence",
                &format!("file={name}; remoteInferenceStopped=NOT_OBSERVED"),
            )],
        );
        Ok(())
    }

    // online_code_repair.py: def _fix_nisi_pair(self)
    fn fix_nisi_pair(&self) -> Result<Option<&'static str>> {
        let listing = self.lms_listing()?;
        let (verdict, author, reviewer, count) = resident_pair(&listing)?;
        Ok(match verdict {
            "resident" => {
                self.step(
                    "pair",
                    "resident",
                    &[
                        ("author", author.expect("resident author")),
                        ("reviewer", reviewer.expect("resident reviewer")),
                    ],
                );
                None
            }
            "missing" => {
                self.step(
                    "pair",
                    "missing",
                    &[("evidence", &format!("resident-llms={count}"))],
                );
                Some("Nisi needs a second resident model")
            }
            "ambiguous" => {
                self.step("pair", "ambiguous", &[]);
                Some("Nisi's resident models are ambiguous (a duplicate or renamed instance is loaded)")
            }
            _ => {
                self.step("pair", "unavailable", &[]);
                Some("LM Studio's loaded-model list is unavailable, so the Nisi pair could not be checked")
            }
        })
    }

    // online_code_repair.py: def _fix_nisi_jev(self)
    fn fix_nisi_jev(&self) -> Result<Option<&'static str>> {
        let (code, value) = self.nisi_status_call(JEV_STATUS, 15.0)?;
        let enabled = field(&value, "enabled");
        if code != 0
            || text(field(&value, "kind")) != Some("chami.intake.typesafe.status.v1")
            || !matches!(enabled, Value::Bool(_))
            || field(&value, "network_contacted") != &Value::Bool(false)
        {
            self.step("jev", "unavailable", &[]);
            return Ok(Some("Jev status is unavailable"));
        }
        if enabled == &Value::Bool(false) {
            self.step("jev", "not-opted-in", &[]);
            return Ok(Some("Jev is not opted in"));
        }
        self.step("jev", "opted-in", &[]);
        Ok(None)
    }

    // online_code_repair.py: def _fix_nisi_verify(self)
    fn fix_nisi_verify(&self) -> Result<Option<&'static str>> {
        let (required, adapter) = match self.fix_nisi_owner_status("verify") {
            Ok(reply) => reply,
            Err(err) if err.status.is_some() => return Ok(Some("Nisi status is unavailable")),
            Err(err) => return Err(err),
        };
        if required || self.options.nisi_pending_path.symlink_metadata().is_ok() {
            self.step("verify", "recovery-required", &[]);
            return Ok(Some("Nisi still reports recovery required"));
        }
        if !adapter {
            self.step("verify", "adapter-missing", &[]);
            return Ok(Some("the Nisi adapter is not installed"));
        }
        self.step("verify", "clear", &[]);
        Ok(None)
    }

    // online_code_repair.py: def _journal_fix(self, operation_id, action, status, message)
    pub(super) fn journal_fix(&self, operation_id: u64, action: &str, status: &str, message: &str) {
        if self.require_l2().is_err() {
            return;
        }
        let Some(path) = self.options.fix_journal_path.as_ref() else {
            return;
        };
        let state = self.read();
        let id = Value::integer(operation_id.into());
        let steps = if field(&state, "operationId") == &id {
            field(&state, "steps").clone()
        } else {
            Value::Array(Vec::new())
        };
        let clock = (self.options.clock)();
        let finished = if clock.is_finite() {
            Value::Float(format!("{clock:.3}").parse().expect("rounded clock"))
        } else {
            Value::Null
        };
        let record = Value::object(vec![
            ("kind", Value::string("inference-monitor.fix-journal.v1")),
            ("action", Value::string(action)),
            ("operationId", id),
            ("finishedUnix", finished),
            ("status", Value::string(status)),
            ("message", Value::string(message)),
            ("steps", steps),
        ]);
        let written = append_journal(path, &record, 262144);
        self.step("journal", if written { "written" } else { "failed" }, &[]);
    }
}
