use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::json::Value;
use crate::telemetry_live::safe_file;
use crate::telemetry_records::finite_number;

const WINDOWS_HEADLESS_KIND: &str = "codemode.online-mode.v1";

// telemetry.py: def _windows_headless(now: float)
pub fn windows_headless(path: &Path, uid: u32, now: f64) -> Value {
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return off("never turned on"),
        Err(_) => return off("mode file unreadable"),
    };
    if !info.is_file() || info.nlink() != 1 || info.uid() != uid || (info.mode() & 0o077) != 0 {
        return off("mode file unsafe");
    }
    let mode = match safe_file(path, 4096, uid) {
        Ok(mode) => mode,
        Err(_) => return off("mode file unreadable"),
    };
    if !matches!(mode, Value::Object(_)) {
        return off("mode file unreadable");
    }
    if mode.get("kind").and_then(Value::as_str) != Some(WINDOWS_HEADLESS_KIND)
        || !schema_version_one(mode.get("schemaVersion"))
    {
        return off("mode file malformed");
    }
    if mode.get("state").and_then(Value::as_str) != Some("on") {
        return off("turned off");
    }
    let granted = match mode.get("grantedAtUnix") {
        Some(value) => finite_number(value, 0.0, 1e12),
        None => None,
    };
    let expires = match mode.get("expiresAtUnix") {
        Some(value) => finite_number(value, 0.0, 1e12),
        None => None,
    };
    let (Some(granted), Some(expires)) = (granted, expires) else {
        return off("mode file malformed");
    };
    if granted > now + 60.0 {
        return off("mode file future-dated");
    }
    if expires <= now {
        return off("expired");
    }
    if expires - granted > 12.0 * 3600.0 + 60.0 {
        return off("mode file malformed");
    }
    let granted_by = match mode.get("grantedBy").and_then(Value::as_str) {
        Some(text) if windows_client(text) => Value::string(text),
        _ => Value::Null,
    };
    Value::object(vec![
        ("state", Value::string("on")),
        ("reason", Value::Null),
        (
            "expiresInSeconds",
            Value::integer(round_half_even(expires - now)),
        ),
        ("grantedBy", granted_by),
    ])
}

// telemetry.py: def _windows_headless(now: float)
fn off(reason: &str) -> Value {
    Value::object(vec![
        ("state", Value::string("off")),
        ("reason", Value::string(reason)),
        ("expiresInSeconds", Value::Null),
        ("grantedBy", Value::Null),
    ])
}

// telemetry.py: def _windows_headless(now: float)
fn schema_version_one(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Integer(lexeme)) => lexeme == "1",
        _ => false,
    }
}

// telemetry.py: def _windows_headless(now: float)
fn round_half_even(value: f64) -> i128 {
    value.round_ties_even() as i128
}

// telemetry.py: def _windows_headless(now: float)
fn windows_client(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !client_alnum(first) {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        count += 1;
        if count > 40 || !(client_alnum(ch) || matches!(ch, '.' | '_' | '-')) {
            return false;
        }
    }
    true
}

// telemetry.py: def _windows_headless(now: float)
fn client_alnum(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '\u{0130}' | '\u{0131}' | '\u{017F}' | '\u{212A}')
}
