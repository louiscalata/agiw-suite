use super::*;
use agiw_posix_sys::peer_feed::stat_at;
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, LazyLock};
use std::time::Duration;

pub const SHARE_READ_DEADLINE: f64 = 1.5;
const LEGACY: &str = "windows-status.json";

struct Record {
    host: Option<String>,
    raw: FeedResult<Vec<u8>>,
}

// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
fn folder_error(error: FeedError, message: &str) -> FeedError {
    if refused_folder(&error) {
        FeedError::new("ShareRefused", message)
    } else {
        error
    }
}

// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
fn records(root: Option<&Path>, anchor: Option<&Path>, all_hosts: bool) -> FeedResult<Vec<Record>> {
    let root = root.unwrap_or(Path::new(SHARE_STATUS));
    let anchor = share_anchor(root, anchor)?;
    let parts = if root.is_relative() && anchor == Path::new(".") {
        root
    } else {
        root.strip_prefix(&anchor).map_err(|_| {
            FeedError::new("ShareRefused", "status folder is not below the share root")
        })?
    };
    let status = match open_below(&anchor, parts) {
        Ok(file) => file,
        Err(e) if e.class == "FileNotFoundError" => {
            return if all_hosts {
                Err(FeedError::unavailable("share_unmounted"))
            } else {
                Ok(Vec::new())
            }
        }
        Err(e) => {
            return Err(folder_error(
                e,
                "a share status folder is a symbolic link or not a folder; refused",
            ))
        }
    };
    let mut records = Vec::new();
    let dir = OsStr::new("agiw-peers");
    match agiw_posix_sys::openat_read(&status, dir, true) {
        Ok(peers) => {
            let opened = peers.metadata().map_err(|e| FeedError::io(e, None))?;
            for name in peer_names(&peers)? {
                let raw = read_at(&peers, &name);
                if raw.is_ok() || all_hosts {
                    records.push(Record {
                        host: Some(
                            name.strip_suffix(".json")
                                .expect("peer filename")
                                .to_owned(),
                        ),
                        raw,
                    });
                }
            }
            if !stat_at(&status, dir)
                .is_ok_and(|info| (info.dev, info.ino) == (opened.dev(), opened.ino()))
            {
                return Err(FeedError::new(
                    "ShareRefused",
                    "agiw-peers was replaced while it was read; refused",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(folder_error(
                FeedError::io(e, Some(Path::new(dir))),
                "agiw-peers is a symbolic link or not a folder; refused",
            ))
        }
    }
    let raw = read_at(&status, LEGACY);
    if raw.is_ok() || (all_hosts && !matches!(&raw, Err(e) if e.class == "FileNotFoundError")) {
        records.push(Record { host: None, raw });
    }
    Ok(records)
}

// peer_feed.py: def from_share_hosts(now, root=None, anchor=None)
pub fn from_share_hosts(
    now: f64,
    root: Option<&Path>,
    anchor: Option<&Path>,
) -> FeedResult<Vec<Value>> {
    let mut rows = Vec::new();
    let mut legacy = None;
    for Record { host, raw } in records(root, anchor, true)? {
        let platform = host.is_none().then_some("windows");
        let mut row = match raw {
            Ok(bytes) => summarize_bytes(&bytes, "share", now, platform, host.as_deref()),
            Err(e) => feed_failure(
                platform.unwrap_or("unknown"),
                host.as_deref().unwrap_or("windows"),
                failure_reason(&e),
                None,
            ),
        };
        if host.is_some() {
            rows.push(row);
        } else {
            mutable_field(&mut row, "source").set("legacy", Value::Bool(true));
            legacy = Some(row);
        }
    }
    let platform = |row: &Value| string(field(field(row, "source"), "platform")) == Some("windows");
    if !rows
        .iter()
        .any(|row| field(row, "feed").truthy() && platform(row))
    {
        if let Some(mut legacy) = legacy {
            if field(&legacy, "feed").truthy() {
                let mut retained = Vec::new();
                for row in rows {
                    if !field(&row, "feed").truthy()
                        && matches!(
                            string(field(field(&row, "source"), "platform")),
                            Some("windows" | "unknown")
                        )
                    {
                        attach_diagnostic(&mut legacy, &row, &[])?;
                    } else {
                        retained.push(row);
                    }
                }
                rows = retained;
            }
            rows.push(legacy);
        }
    }
    Ok(rows)
}

// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
pub fn from_share(
    now: f64,
    root: Option<&Path>,
    anchor: Option<&Path>,
) -> FeedResult<Option<Value>> {
    let mut best = None;
    let mut best_observed = f64::NEG_INFINITY;
    for record in records(root, anchor, false)? {
        let Ok(row) = record
            .raw
            .and_then(|raw| strict_json(&raw))
            .and_then(|doc| summary(&doc, "share", now, "windows"))
        else {
            continue;
        };
        let observed = parse_iso(field(&row, "observedAt"))?;
        if now - observed <= FRESH_SECONDS && observed > best_observed {
            best = Some(row);
            best_observed = observed;
        }
    }
    Ok(best)
}

#[derive(Default)]
struct Flight(Arc<AtomicBool>);

impl Flight {
    // peer_feed.py: def read(self, now)
    fn run<T: Send + 'static>(
        &self,
        start: ThreadStart,
        name: &str,
        timeout: Duration,
        read: impl FnOnce() -> FeedResult<T> + Send + 'static,
    ) -> FeedResult<Option<FeedResult<T>>> {
        if self.0.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        let running = Arc::clone(&self.0);
        let (tx, rx) = mpsc::sync_channel(1);
        if let Err(error) = start(
            name,
            Box::new(move || {
                // The receiver may already have timed out.
                let result = crate::catch_panic(read);
                running.store(false, Ordering::Release);
                drop(tx.send(result));
            }),
        ) {
            self.0.store(false, Ordering::Release);
            return Err(start_error(error));
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(result)) => Ok(Some(result)),
            Ok(Err(_)) => Err(FeedError::new("RuntimeError", "share reader failed")),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.0.store(false, Ordering::Release);
                Err(FeedError::new("RuntimeError", "share reader failed"))
            }
        }
    }
}

#[derive(Default)]
// peer_feed.py: class _HostShareReader
pub struct HostShareReader(Flight);

#[derive(Default)]
// peer_feed.py: class _ShareReader
pub struct ShareReader(Flight);

pub type ShareRead = (&'static str, Option<Value>, Option<PyStr>);

impl HostShareReader {
    // peer_feed.py: def __init__(self)
    pub fn new() -> Self {
        Self::default()
    }

    // peer_feed.py: def read(self, now)
    pub fn read_with(
        &self,
        now: f64,
        timeout: Duration,
        read: impl FnOnce(f64) -> FeedResult<Vec<Value>> + Send + 'static,
    ) -> FeedResult<Vec<Value>> {
        self.read_with_start(now, timeout, read, start_thread)
    }

    // peer_feed.py: def read(self, now)
    pub fn read_with_start(
        &self,
        now: f64,
        timeout: Duration,
        read: impl FnOnce(f64) -> FeedResult<Vec<Value>> + Send + 'static,
        start: ThreadStart,
    ) -> FeedResult<Vec<Value>> {
        self.0
            .run(start, "agiw-host-share-feed", timeout, move || read(now))?
            .unwrap_or_else(|| Err(FeedError::unavailable("timeout")))
    }

    // peer_feed.py: def read(self, now)
    pub fn read(&self, now: f64) -> FeedResult<Vec<Value>> {
        self.read_with(now, Duration::from_secs_f64(SHARE_READ_DEADLINE), |now| {
            from_share_hosts(now, None, None)
        })
    }
}

impl ShareReader {
    // peer_feed.py: def __init__(self)
    pub fn new() -> Self {
        Self::default()
    }

    // peer_feed.py: def read(self, now)
    pub fn read_with(
        &self,
        now: f64,
        timeout: Duration,
        read: impl FnOnce(f64) -> FeedResult<Option<Value>> + Send + 'static,
    ) -> FeedResult<ShareRead> {
        self.read_with_start(now, timeout, read, start_thread)
    }

    // peer_feed.py: def read(self, now)
    pub fn read_with_start(
        &self,
        now: f64,
        timeout: Duration,
        read: impl FnOnce(f64) -> FeedResult<Option<Value>> + Send + 'static,
        start: ThreadStart,
    ) -> FeedResult<ShareRead> {
        Ok(
            match self
                .0
                .run(start, "agiw-share-feed", timeout, move || read(now))?
            {
                None => ("stuck", None, None),
                Some(Err(e)) => (
                    "error",
                    None,
                    (e.class == "ShareRefused").then_some(e.message),
                ),
                Some(Ok(feed)) => ("ok", feed, None),
            },
        )
    }

    // peer_feed.py: def read(self, now)
    pub fn read(&self, now: f64) -> FeedResult<ShareRead> {
        self.read_with(now, Duration::from_secs_f64(SHARE_READ_DEADLINE), |now| {
            from_share(now, None, None)
        })
    }
}

// peer_link.py: def default_state_dir()
fn peer_state_dir() -> FeedResult<std::path::PathBuf> {
    crate::peer_link::storage::try_default_state_dir()
        .map_err(|e| FeedError::new("RuntimeError", e.message))
}

static HOST_READER: LazyLock<HostShareReader> = LazyLock::new(HostShareReader::new);
static SHARE_READER: LazyLock<ShareReader> = LazyLock::new(ShareReader::new);

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
pub fn peer_feeds_with(
    now: f64,
    local_host: &str,
    peer_reader: impl FnOnce(f64) -> FeedResult<Vec<Value>>,
    share_reader: impl FnOnce(f64) -> FeedResult<Vec<Value>>,
) -> FeedResult<Vec<Value>> {
    merge_feeds(local_host, peer_reader(now), share_reader(now))
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
pub fn peer_feeds(now: f64) -> FeedResult<Vec<Value>> {
    peer_feeds_with(
        now,
        &host_id()?,
        |now| from_peer_link_hosts(now, Some(&peer_state_dir()?), None),
        |now| HOST_READER.read(now),
    )
}

// peer_feed.py: def windows_feed(now)
pub fn windows_feed(now: f64) -> FeedResult<(Option<Value>, Value)> {
    windows_feed_with(
        now,
        |now| from_peer_link(now, Some(&peer_state_dir()?), None),
        |now| SHARE_READER.read(now),
    )
}

// peer_feed.py: def windows_feed(now)
pub fn windows_feed_with(
    now: f64,
    lan_reader: impl FnOnce(f64) -> FeedResult<Option<Value>>,
    share_reader: impl FnOnce(f64) -> FeedResult<ShareRead>,
) -> FeedResult<(Option<Value>, Value)> {
    let source = |state: &str, age: Value, detail: PyStr| {
        Value::object(vec![
            ("id", Value::string("windows-telemetry")),
            ("label", Value::string("Windows")),
            ("state", Value::string(state)),
            ("ageSeconds", age),
            ("detail", Value::String(detail)),
        ])
    };
    let lan_note = match lan_reader(now) {
        Ok(Some(feed)) if feed.truthy() => {
            let host = string(field(&feed, "host"))
                .filter(|s| !s.is_empty())
                .unwrap_or("the PC");
            let row = source("live",field(&feed,"ageSeconds").clone(), format!("Reported by {host} over the paired LAN link (signed by the paired peer; its own report of its state)").into());
            return Ok((Some(feed), row));
        }
        Err(e) if e.class == "LinkUnavailable" => e.message,
        Err(e) => e.class.into(),
        _ => PyStr::new(),
    };
    let (outcome, feed, note) = share_reader(now)?;
    if let Some(feed) = feed.filter(Value::truthy) {
        let host = string(field(&feed, "host"))
            .filter(|s| !s.is_empty())
            .unwrap_or("the PC");
        let suffix = if lan_note.is_empty() {
            PyStr::new()
        } else {
            PyStr::from(": ") + &lan_note
        };
        let row = source("recorded",field(&feed,"ageSeconds").clone(),PyStr::from(format!("Unsigned report from {host} in SharedChami status files (not verified; LAN link not connected")) + &suffix + ")");
        return Ok((Some(feed), row));
    }
    let why = if let Some(note) = note.filter(|n| !n.is_empty()) {
        note
    } else {
        PyStr::from(match outcome {
            "stuck" => "share read did not finish (PC asleep or share dropped)",
            "error" => "share status unreadable",
            "ok" => "no fresh PC status on the share",
            _ => return Err(FeedError::new("KeyError", crate::python_str::repr(outcome))),
        })
    };
    let detail = if lan_note.is_empty() {
        PyStr::new()
    } else {
        PyStr::from(" (") + &lan_note + ")"
    };
    Ok((
        None,
        source(
            "unavailable",
            Value::Null,
            PyStr::from("Not linked: peer link not connected") + &detail + "; " + &why,
        ),
    ))
}
