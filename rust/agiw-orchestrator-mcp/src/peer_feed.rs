use crate::eci_fast_check::values::get as field;
use crate::fleet_state::text as string;
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{filename, os_error};
use std::path::Path;

mod control;
mod files;
mod presence;
mod publisher;
mod readers;
mod summary;

pub use control::*;
pub use files::*;
pub use presence::*;
pub use publisher::*;
pub use readers::*;
pub use summary::*;

pub const SHARE_ANCHOR: &str = "/Volumes/SharedChami";
pub const SHARE_STATUS: &str = "/Volumes/SharedChami/llm-lab/status";
pub const FRESH_SECONDS: f64 = 30.0;
pub const MAX_FILE: usize = 65536;
pub const MAX_MODELS: usize = 32;
pub const MAX_PEERS: usize = 32;
pub const PEER_MAX_FILES: usize = 32;
pub const LOADED_STATES: [&str; 3] = ["loaded", "inactive", "unknown"];
pub use crate::auto_unload::MEMORY_LEVELS;
pub const REASON_CODES: [&str; 16] = [
    "ok",
    "timeout",
    "refused",
    "non_json",
    "oversize",
    "schema_invalid",
    "stale",
    "host_key_mismatch",
    "share_unmounted",
    "asleep",
    "clock_skew",
    "not_connected",
    "not_observed",
    "unverified",
    "unavailable",
    "not_configured",
];

#[derive(Clone, Debug, Eq, PartialEq)]
// peer_feed.py: class InventoryUnknown(ValueError), peer_feed.py: class LinkUnavailable(Exception), peer_feed.py: class ShareRefused(ValueError), peer_feed.py: class FeedUnavailable(Exception)
pub struct FeedError {
    pub class: &'static str,
    pub message: PyStr,
    pub errno: Option<i32>,
}

pub type FeedResult<T> = Result<T, FeedError>;
pub type ThreadStart = fn(&str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

// peer_feed.py: def read(self, now)
pub(crate) fn start_thread(name: &str, run: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .stack_size(crate::http::THREAD_STACK)
        .name(name.into())
        .spawn(run)
        .map(drop)
}

// peer_feed.py: def read(self, now)
fn start_error(_: std::io::Error) -> FeedError {
    FeedError::new("RuntimeError", "can't start new thread")
}

impl FeedError {
    // peer_feed.py: def __init__(self, reason_code)
    pub fn new(class: &'static str, message: impl Into<PyStr>) -> Self {
        let mut message = message.into();
        if class == "FeedUnavailable"
            && !message.as_str().is_some_and(|s| REASON_CODES.contains(&s))
        {
            message = "unavailable".into();
        }
        Self {
            class,
            message,
            errno: None,
        }
    }

    // peer_feed.py: def __init__(self, reason_code)
    pub fn unavailable(reason: &str) -> Self {
        Self::new("FeedUnavailable", reason)
    }

    // peer_feed.py: def failure_reason(exc)
    pub fn code(&self) -> String {
        self.class.to_ascii_uppercase()
    }

    // peer_feed.py: def failure_reason(exc)
    pub fn io(error: std::io::Error, path: Option<&Path>) -> Self {
        if error.raw_os_error().is_none() && error.kind() == std::io::ErrorKind::InvalidInput {
            return Self::new("ValueError", "embedded null byte");
        }
        if error.raw_os_error().is_none() {
            return Self::new(crate::http::socket_class(&error), error.to_string());
        }
        let exception = os_error(&error, path.map(filename), None);
        let class = match exception.code() {
            "FILENOTFOUNDERROR" => "FileNotFoundError",
            "PERMISSIONERROR" => "PermissionError",
            "ISADIRECTORYERROR" => "IsADirectoryError",
            "NOTADIRECTORYERROR" => "NotADirectoryError",
            "FILEEXISTSERROR" => "FileExistsError",
            "INTERRUPTEDERROR" => "InterruptedError",
            "BLOCKINGIOERROR" => "BlockingIOError",
            "TIMEOUTERROR" => "TimeoutError",
            "BROKENPIPEERROR" => "BrokenPipeError",
            "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
            "CONNECTIONRESETERROR" => "ConnectionResetError",
            "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
            "OSERROR" => "OSError",
            code => panic!("unexpected error {code}"),
        };
        Self {
            class,
            message: exception.text().into(),
            errno: error.raw_os_error(),
        }
    }
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn random_hex<const N: usize>() -> FeedResult<String> {
    let mut bytes = [0; N];
    agiw_posix_sys::entropy::fill(&mut bytes).map_err(|e| FeedError::io(e, None))?;
    Ok(crate::peer_link::crypto::hex(&bytes))
}

// peer_feed.py: def failure_reason(exc)
pub fn failure_reason(exc: &FeedError) -> &str {
    match exc.class {
        "FeedUnavailable" => exc.message.as_str().unwrap_or("unavailable"),
        "TimeoutError" => "timeout",
        "ConnectionRefusedError" | "ShareRefused" | "PermissionError" => "refused",
        "FileNotFoundError" => "share_unmounted",
        "LinkUnavailable" => "unverified",
        "JSONDecodeError"
        | "UnicodeError"
        | "UnicodeDecodeError"
        | "UnicodeEncodeError"
        | "UnicodeTranslateError" => "non_json",
        "ValueError" | "InventoryUnknown" if exc.message.contains("too large") => "oversize",
        "ValueError" | "InventoryUnknown" => "schema_invalid",
        _ => "unavailable",
    }
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
pub fn valid_host(host: &str) -> bool {
    (1..=63).contains(&host.len())
        && host.as_bytes()[0].is_ascii_alphanumeric()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

// peer_feed.py: def _no_duplicate_keys(pairs)
fn strict_text(text: &str) -> FeedResult<Value> {
    json::decode_at(text, json::LOADS_UNIQUE_FINITE).map_err(|(code, reason, at)| {
        if code == "OBJECT_PAIRS_HOOK" {
            return FeedError::new("ValueError", "duplicate key");
        }
        if reason == "Expecting value" {
            let rest: String = text.chars().skip(at).take(9).collect();
            for name in ["NaN", "Infinity", "-Infinity"] {
                if rest.starts_with(name) {
                    return reject_constant(name);
                }
            }
        }
        let class = match code {
            "VALUEERROR" => "ValueError",
            "JSONDECODEERROR" => "JSONDecodeError",
            "RECURSIONERROR" => "RecursionError",
            _ => panic!("unexpected JSON error {code}"),
        };
        FeedError::new(
            class,
            json::loads_with_message(text).expect_err("invalid JSON"),
        )
    })
}

// peer_feed.py: def _reject_constant(name)
fn reject_constant(name: &str) -> FeedError {
    FeedError::new("ValueError", format!("non-finite number {name}"))
}

// peer_link.py: def strict_json(raw)
pub fn strict_json(raw: &[u8]) -> FeedResult<Value> {
    crate::peer_link::strict_json(raw).map_err(|error| {
        let class = match error.code {
            "UNICODEDECODEERROR" => "UnicodeDecodeError",
            "VALUEERROR" => "ValueError",
            "JSONDECODEERROR" => "JSONDecodeError",
            "RECURSIONERROR" => "RecursionError",
            code => panic!("unexpected JSON error {code}"),
        };
        FeedError::new(class, error.message)
    })
}
