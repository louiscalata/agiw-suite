use super::*;
use crate::http::compare_digest;
use crate::inference_stats::type_name;
#[cfg(not(test))]
use crate::peer_link::storage::try_default_state_dir;
use crate::python_casefold::casefold;
use crate::python_str::strip;
use crate::sha256;
use agiw_posix_sys::{getuid, openat_read};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

#[cfg(test)]
mod tests;
mod transport;
#[cfg(test)]
use tests::{random_hex, try_default_state_dir};
pub use transport::control_response;

pub const CONTROL_DEADLINE: f64 = 1.0;
pub const CONTROL_HELLO_LIMIT: usize = 1024;
pub const CONTROL_LIMIT: usize = (MAX_PEERS + 1) * MAX_FILE;
const CONTROL_TOKEN: &str = "control-token";
const STATUS_PORT: u16 = 8768;
const LISTING: &str = "/control/peers";
const UNPROVEN: &str =
    "the process on the peer-link port did not prove it is your peer link; nothing was sent";
const LOOSE: &str =
    "control token could have been read or written by another user (the peer link replaces it)";

// peer_link.py: def default_state_dir()
fn default_state_dir() -> FeedResult<PathBuf> {
    try_default_state_dir().map_err(|e| FeedError::new("RuntimeError", e.message))
}

// peer_feed.py: def _observer_token(state_dir)
fn unavailable(message: &str) -> FeedError {
    FeedError::new("LinkUnavailable", message)
}

// peer_feed.py: def _observer_token(state_dir)
fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// peer_feed.py: def _observer_token(state_dir)
fn observer_token(state_dir: &Path) -> FeedResult<[u8; 64]> {
    let folder_error = |_| unavailable("peer-link folder unreadable");
    let info = fs::symlink_metadata(state_dir).map_err(folder_error)?;
    if !info.is_dir() {
        return Err(unavailable("peer-link folder is a link or not a folder"));
    }
    if info.uid() != getuid() {
        return Err(unavailable("peer-link folder belongs to another user"));
    }
    if info.mode() & 0o022 != 0 {
        return Err(unavailable("peer-link folder is writable by other users"));
    }
    if info.mode() & 0o7777 != 0o700 {
        return Err(unavailable(
            "peer-link folder mode is not owner-only 0700 (the peer link repairs it)",
        ));
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(agiw_posix_sys::O_DIRECTORY | agiw_posix_sys::O_NOFOLLOW)
        .open(state_dir)
        .map_err(folder_error)?;
    let opened = directory.metadata().map_err(folder_error)?;
    if (info.dev(), info.ino(), info.mode(), info.uid())
        != (opened.dev(), opened.ino(), opened.mode(), opened.uid())
    {
        return Err(unavailable("peer-link folder unreadable"));
    }
    #[cfg(target_os = "macos")]
    if crate::peer_link::storage::verify_access(state_dir, &opened).is_err()
        || fd_has_extended_acl(&directory).unwrap_or(true)
    {
        return Err(unavailable(
            "peer-link folder access list is not owner-only (extended ACL)",
        ));
    }
    let names = agiw_posix_sys::peer_feed::entries(&directory, usize::MAX).map_err(folder_error)?;
    if names.iter().any(|name| {
        name != CONTROL_TOKEN && name.to_str().is_some_and(|s| casefold(s) == CONTROL_TOKEN)
    }) {
        return Err(unavailable(
            "a case-variant control token is present (the peer link removes it)",
        ));
    }
    let unreadable = |_| unavailable("control token unreadable");
    let file = openat_read(&directory, OsStr::new(CONTROL_TOKEN), false).map_err(unreadable)?;
    drop(directory);
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(unavailable("control token unreadable"));
    }
    if metadata.uid() != getuid() || metadata.mode() & 0o077 != 0 {
        return Err(unavailable(LOOSE));
    }
    #[cfg(target_os = "macos")]
    if fd_has_extended_acl(&file).map_err(unreadable)? {
        return Err(unavailable(LOOSE));
    }
    let path = state_dir.join(CONTROL_TOKEN);
    #[cfg(target_os = "macos")]
    crate::peer_link::storage::verify_access(&path, &metadata).map_err(|error| {
        unavailable(if error.code == "LOOSESECRET" {
            LOOSE
        } else {
            "control token unreadable"
        })
    })?;
    let stored = crate::peer_link::storage::read_private_text(file, &path)
        .map_err(|_| unavailable("control token unreadable"))?;
    let value = strip(&stored);
    if !lower_hex(value, 64) {
        return Err(unavailable(
            "control token malformed (the peer link replaces it)",
        ));
    }
    value
        .as_bytes()
        .try_into()
        .map_err(|_| unavailable("control token unreadable"))
}

// peer_feed.py: def _observer_token(state_dir)
pub fn check_observer_token(state_dir: &Path) -> FeedResult<()> {
    observer_token(state_dir).map(drop)
}

// peer_link.py: def control_server_proof(token, nc, ns)
fn proof(secret: &[u8; 64], message: &str) -> String {
    let mut inner = secret.map(|b| b ^ 0x36).to_vec();
    inner.extend_from_slice(message.as_bytes());
    let mut outer = secret.map(|b| b ^ 0x5c).to_vec();
    outer.extend_from_slice(&sha256::digest(&inner));
    sha256::hexdigest(&outer)
}

pub struct ControlRequest<'a> {
    pub port: u16,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub limit: usize,
    pub deadline: f64,
}

// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
pub fn control_get_with(
    secret: &[u8; 64],
    nc: &str,
    port: u16,
    path: &str,
    deadline: f64,
    mut get: impl FnMut(ControlRequest<'_>) -> FeedResult<(u16, Vec<u8>)>,
) -> FeedResult<(u16, Value)> {
    let (status, raw) = get(ControlRequest {
        port,
        path: "/control/hello",
        headers: &[("X-Agiw-Client-Nonce", nc)],
        limit: CONTROL_HELLO_LIMIT,
        deadline: deadline.min(3.0),
    })?;
    let hello = if status == 200 && !raw.is_empty() {
        strict_json(&raw)?
    } else {
        Value::Null
    };
    let ns = string(field(&hello, "ns"))
        .filter(|s| lower_hex(s, 32))
        .ok_or_else(|| unavailable(UNPROVEN))?;
    let provided = hello.get("proof").map_or_else(PyStr::new, |value| {
        crate::mem_guard_common::py_unicode(Some(value))
    });
    let provided = provided.as_str().filter(|s| s.is_ascii()).ok_or_else(|| {
        FeedError::new(
            "TypeError",
            "comparing strings with non-ASCII characters is not supported",
        )
    })?;
    if !compare_digest(
        provided.as_bytes(),
        proof(secret, &format!("agiw-control server\n{nc}\n{ns}")).as_bytes(),
    ) {
        return Err(unavailable(UNPROVEN));
    }
    let client = proof(
        secret,
        &format!(
            "agiw-control client\n{ns}\n{nc}\nGET\n{path}\n{}",
            sha256::hexdigest(b"")
        ),
    );
    let (status, body) = get(ControlRequest {
        port,
        path,
        headers: &[
            ("X-Agiw-Control-Nonce", ns),
            ("Content-Type", "application/json"),
            ("X-Agiw-Control-Proof", &client),
        ],
        limit: CONTROL_LIMIT.saturating_sub(raw.len()),
        deadline,
    })?;
    Ok((
        status,
        if body.is_empty() {
            Value::Object(Vec::new())
        } else {
            strict_json(&body)?
        },
    ))
}

// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
pub fn control_get(
    state_dir: &Path,
    port: u16,
    path: &str,
    deadline: f64,
) -> FeedResult<(u16, Value)> {
    control_get_with(
        &observer_token(state_dir)?,
        &random_hex::<16>()?,
        port,
        path,
        deadline,
        transport::get,
    )
}

// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
fn listing(state_dir: &Path, port: Option<u16>, all: bool) -> FeedResult<Option<(u16, Value)>> {
    let path = state_dir.join(CONTROL_TOKEN);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if all => Err(FeedError::io(e, Some(&path))),
        Err(_) => Err(unavailable("peer-link folder unreadable")),
        Ok(_) => control_get(
            state_dir,
            port.unwrap_or(STATUS_PORT),
            LISTING,
            CONTROL_DEADLINE,
        )
        .map(Some),
    }
}

// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
pub fn from_peer_link_hosts(
    now: f64,
    state_dir: Option<&Path>,
    port: Option<u16>,
) -> FeedResult<Vec<Value>> {
    let state = state_dir
        .map(Path::to_owned)
        .map_or_else(default_state_dir, Ok)?;
    match listing(&state, port, true)? {
        None => Ok(Vec::new()),
        Some((status, rows)) => paired_hosts(now, &state, status, &rows),
    }
}

// peer_feed.py: def from_peer_link(now, state_dir=None, port=None)
pub fn from_peer_link(
    now: f64,
    state_dir: Option<&Path>,
    port: Option<u16>,
) -> FeedResult<Option<Value>> {
    let state = state_dir
        .map(Path::to_owned)
        .map_or_else(default_state_dir, Ok)?;
    match listing(&state, port, false)? {
        None => Ok(None),
        Some((status, rows)) => windows_peer(now, status, &rows),
    }
}

// peer_feed.py: def from_peer_link(now, state_dir=None, port=None)
pub fn windows_peer(now: f64, status: u16, listing: &Value) -> FeedResult<Option<Value>> {
    if status != 200 || !matches!(listing, Value::Object(_)) {
        return Ok(None);
    }
    let peers = match listing.get("peers") {
        None => return Ok(None),
        Some(Value::Array(rows)) => rows,
        Some(value @ (Value::String(_) | Value::Object(_))) => {
            return if value.truthy() {
                Err(FeedError::new(
                    "AttributeError",
                    "'str' object has no attribute 'get'",
                ))
            } else {
                Ok(None)
            }
        }
        Some(value) => {
            return Err(FeedError::new(
                "TypeError",
                format!("'{}' object is not iterable", type_name(value)),
            ))
        }
    };
    for row in peers {
        if !matches!(row, Value::Object(_)) {
            return Err(FeedError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'get'", type_name(row)),
            ));
        }
        if field(row, "paired").truthy()
            && string(field(row, "host")) == Some("windows")
            && string(field(row, "state")) == Some("connected")
            && field(row, "status").truthy()
        {
            let result = summary(field(row, "status"), "lan", now, "windows")?;
            let age = now - parse_iso(field(&result, "observedAt"))?;
            return Ok((age <= FRESH_SECONDS).then_some(result));
        }
    }
    Ok(None)
}
