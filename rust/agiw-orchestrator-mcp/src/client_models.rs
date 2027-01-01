use crate::civil_time::{civil_from_days, from_unix_seconds, weekday_from_days};
use crate::fleet::os_error_code;
use crate::inference_collect::{Outcome, ProbeError};
use crate::json::{self, Parsed, Value};
use crate::json_bytes;
use crate::mem_guard_common::{number, schema_one};
use crate::posix_path;
use crate::process::BoundedChild;
use agiw_posix_sys::{getuid, O_NOFOLLOW, O_NONBLOCK};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const MAX_FILES: usize = 4;
pub const MAX_TAIL: usize = 512 * 1024;
const MAX_CODEX_DEEP_TAIL: usize = 8 * 1024 * 1024;
const MAX_LINE: usize = 256 * 1024;
const CACHE_SECONDS: Duration = Duration::from_millis(2500);
const SUBAGENT_FEED_MAX: usize = 128 * 1024;
const SUBAGENT_EVENTS_MAX: usize = 256;
const SUBAGENT_AGE_MAX: f64 = 30.0;
const MICROS: i64 = 1_000_000;

pub type Roots = HashMap<String, PathBuf>;
pub type ClientRows = (Vec<Value>, Vec<Value>);
type FileId = (u64, u64);
type DeepCache = HashMap<FileId, Option<Observation>>;
static CODEX_DEEP: LazyLock<Mutex<DeepCache>> = LazyLock::new(Mutex::default);
static CACHE: Mutex<Option<(Instant, ClientRows)>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub model: String,
    pub when: f64,
    pub source: String,
    pub state: Option<String>,
}

// client_models.py: def _model(value: Any) -> str | None
fn text(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => s.as_str(),
        _ => None,
    }
}

// client_models.py: def _model(value: Any) -> str | None
fn identifier(value: &str, punctuation: &[u8]) -> bool {
    (1..=160).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || punctuation.contains(&b))
}

// client_models.py: def _model(value: Any) -> str | None
pub fn model(value: &Value) -> Option<&str> {
    text(value).filter(|s| identifier(s, b"._:/+-"))
}

// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
fn subagent_id(value: &str) -> bool {
    identifier(value, b"._:-")
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn year_start(year: i64) -> i64 {
    let y = year - 1;
    y * 365 + y / 4 - y / 100 + y / 400 - 719_162
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn iso_date(s: &str) -> Option<(i64, &str)> {
    let year = digits(s.get(..4)?)?;
    if year == 0 {
        return None;
    }
    let extended = s[4..].starts_with('-');
    let body = &s[4 + usize::from(extended)..];
    if let Some(week) = body.strip_prefix('W') {
        let number = digits(week.get(..2)?)?;
        let mut tail = &week[2..];
        let has_day = if extended {
            tail.starts_with('-')
                && tail.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
                && !tail.as_bytes().get(2).is_some_and(u8::is_ascii_digit)
        } else {
            let run = tail.bytes().take_while(u8::is_ascii_digit).count();
            run == 1 || (run >= 4 && run.is_multiple_of(2))
        };
        let weekday = if has_day {
            let at = usize::from(extended);
            let day = digits(tail.get(at..at + 1)?)?;
            tail = &tail[at + 1..];
            day
        } else {
            1
        };
        let monday = |y| {
            let jan4 = year_start(y) + 3;
            jan4 - i64::from((weekday_from_days(jan4) + 6) % 7)
        };
        let days = monday(year) + (number - 1) * 7 + weekday - 1;
        if number == 0
            || !(1..=7).contains(&weekday)
            || days >= monday(year + 1)
            || days >= year_start(10000)
        {
            return None;
        }
        return Some((days, tail));
    }
    let month = digits(body.get(..2)?)?;
    let rest = if extended {
        body[2..].strip_prefix('-')?
    } else {
        &body[2..]
    };
    let day = digits(rest.get(..2)?)?;
    let start =
        [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334].get((month - 1) as usize)?;
    let leap = month > 2 && year_start(year + 1) - year_start(year) == 366;
    let days = year_start(year) + start + i64::from(leap) + day - 1;
    (civil_from_days(days) == (year, month as u32, day as u32)).then_some((days, &rest[2..]))
}

// CPython 3.13, Modules/_datetimemodule.c: parse_hh_mm_ss_ff
fn iso_fraction(s: &str) -> Option<(&str, &str)> {
    if s.len() >= 8 && s.bytes().take(7).all(|b| b.is_ascii_digit()) {
        return s.split_at_checked(6);
    }
    if matches!(s.as_bytes(), [_, _, b':', _, _, b':', _, _, b':', _, ..]) {
        return Some((s.get(..8)?, s.get(9..)?));
    }
    s.split_once(['.', ','])
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn iso_clock(s: &str, offset: bool) -> Option<i64> {
    let (clock, fraction) = match iso_fraction(s) {
        Some((clock, f)) => {
            let f = match f.split_once('\0') {
                Some((digits, _)) if digits.len() >= 6 => digits,
                _ => f,
            };
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n = f.len().min(6);
            (clock, digits(&f[..n])? * 10i64.pow(6 - n as u32))
        }
        None => (s.strip_suffix('\0').unwrap_or(s), 0),
    };
    let hour = digits(clock.get(..2)?)?;
    let (minute, second) = match clock.len() {
        2 => (0, 0),
        4 => (digits(&clock[2..])?, 0),
        5 if clock.as_bytes()[2] == b':' => (digits(&clock[3..])?, 0),
        6 => (digits(clock.get(2..4)?)?, digits(&clock[4..])?),
        8 if clock.as_bytes()[2] == b':' && clock.as_bytes()[5] == b':' => {
            (digits(&clock[3..5])?, digits(&clock[6..])?)
        }
        _ => return None,
    };
    let total = ((hour * 60 + minute) * 60 + second) * MICROS + fraction;
    if total >= 86400 * MICROS || (!offset && (minute >= 60 || second >= 60)) {
        return None;
    }
    Some(total)
}

// client_models.py: def _timestamp(value: Any) -> float | None
pub(crate) fn fromisoformat(s: &str) -> Option<(i64, Option<i64>)> {
    let (day, tail) = iso_date(s)?;
    let midnight = day * 86400 * MICROS;
    if tail.is_empty() {
        return Some((midnight, None));
    }
    let (_, time) = crate::json::text::split_first(tail)?;
    let (clock, offset) = match time.find(['+', '-']) {
        Some(i) => {
            let sign = if time.as_bytes()[i] == b'-' { -1 } else { 1 };
            (&time[..i], Some(sign * iso_clock(&time[i + 1..], true)?))
        }
        None => time
            .strip_suffix('Z')
            .map_or((time, None), |clock| (clock, Some(0))),
    };
    let clock = if offset.is_some() {
        clock_before_zone(clock)?
    } else {
        clock
    };
    Some((midnight + iso_clock(clock, false)?, offset))
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn local_offset(seconds: i64) -> i64 {
    agiw_posix_sys::utc_offset(seconds).expect("local UTC offset unavailable")
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn local_timestamp(wall: i64) -> f64 {
    let seconds = wall.div_euclid(MICROS);
    let a = local_offset(seconds);
    let first = seconds - a;
    let b = if local_offset(first) == a {
        local_offset(first - 86400)
    } else {
        local_offset(first)
    };
    let second = seconds - b;
    let utc = if local_offset(second) == b {
        second
    } else if local_offset(first) == a {
        first
    } else {
        first.max(second)
    };
    utc as f64 + wall.rem_euclid(MICROS) as f64 / MICROS as f64
}

// client_models.py: def _timestamp(value: Any) -> float | None
fn iso_timestamp(value: &str, require_zone: bool) -> Option<f64> {
    let (wall, offset) = fromisoformat(&value.replace('Z', "+00:00"))?;
    match offset {
        Some(zone) => Some((wall - zone) as f64 / MICROS as f64),
        None if !require_zone && (946598400 * MICROS..=4102531200 * MICROS).contains(&wall) => {
            Some(local_timestamp(wall))
        }
        None => None,
    }
}

// client_models.py: def _timestamp(value: Any) -> float | None
pub fn timestamp(value: &Value) -> Option<f64> {
    let result = match value {
        Value::String(s) => iso_timestamp(&s.isoformat_text()?, false)?,
        _ => {
            let number = number(Some(value))?;
            if number > 1e11 {
                number / 1000.0
            } else {
                number
            }
        }
    };
    (946684800.0..=4102444800.0)
        .contains(&result)
        .then_some(result)
}

// client_models.py: def normalize_claude_subagent_hook(payload: dict[str, Any], observed_at: dt.datetime) -> dict[str, Any]
pub fn normalize_claude_subagent_hook(
    payload: &Value,
    observed_at: &str,
) -> Result<Value, (&'static str, &'static str)> {
    const INVALID: (&str, &str) = (
        "VALUEERROR",
        "invalid Claude subagent hook identity or event",
    );
    let event = match payload.get("hook_event_name") {
        Some(Value::Array(_)) => return Err(("TYPEERROR", "unhashable type: 'list'")),
        Some(Value::Object(_)) => return Err(("TYPEERROR", "unhashable type: 'dict'")),
        Some(Value::String(s)) if s == "SubagentStart" => "start",
        Some(Value::String(s)) if s == "SubagentStop" => "terminal",
        _ => return Err(INVALID),
    };
    let id = |k| {
        payload
            .get(k)
            .and_then(text)
            .filter(|s| subagent_id(s))
            .ok_or(INVALID)
    };
    let owner = id("session_id")?;
    let agent = id("agent_id")?;
    let kind = match payload.get("agent_type") {
        None => Value::string(""),
        Some(Value::String(s)) if s.len() <= 80 => Value::string(s),
        _ => return Err(INVALID),
    };
    let (wall, Some(zone)) = fromisoformat(observed_at).ok_or(INVALID)? else {
        return Err(INVALID);
    };
    let utc = wall - zone;
    let civil = from_unix_seconds(utc.div_euclid(MICROS));
    if !(1..=9999).contains(&civil.year) {
        return Err(("OVERFLOWERROR", "date value out of range"));
    }
    let mut instant = civil.iso();
    let fraction = utc.rem_euclid(MICROS);
    if fraction != 0 {
        instant.pop();
        instant.push_str(&format!(".{fraction:06}Z"));
    }
    Ok(Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("client", Value::string("claude-code")),
        ("event", Value::string(event)),
        ("observedAt", Value::string(instant)),
        ("ownerSessionId", Value::string(owner)),
        ("agentId", Value::string(agent)),
        ("agentType", kind),
    ]))
}

// client_models.py: def _subagent_unknown(reason: str, *, age: float | None = None, complete: bool = False, owner: str | None = None) -> dict[str, Any]
pub fn subagent_unknown(
    reason: &str,
    age: Option<f64>,
    complete: bool,
    owner: Option<&str>,
) -> Value {
    Value::object(vec![
        ("state", Value::string("unknown")),
        ("active", Value::Null),
        ("observedOpenCount", Value::Null),
        ("ownerSessionId", owner.map_or(Value::Null, Value::string)),
        ("sampledAt", Value::Null),
        ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ("source", Value::string("claude-code-hooks-v1")),
        ("complete", Value::Bool(complete)),
        ("reason", Value::string(reason)),
    ])
}

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn rounded_age(seconds: f64) -> f64 {
    format!("{seconds:.3}").parse().expect("rounded age")
}

// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
fn event_time(record: &Value) -> Option<f64> {
    let Value::Object(pairs) = record else {
        return None;
    };
    if pairs.len() != 7
        || !schema_one(record.get("schemaVersion"))
        || text(record.get("client")?)? != "claude-code"
        || !matches!(text(record.get("event")?)?, "start" | "terminal")
        || !subagent_id(text(record.get("ownerSessionId")?)?)
        || !subagent_id(text(record.get("agentId")?)?)
        || record.get("agentType")?.as_pystr()?.len() > 80
    {
        return None;
    }
    iso_timestamp(
        &record.get("observedAt")?.as_pystr()?.isoformat_text()?,
        true,
    )
    .filter(|t| (946684800.0..=4102444800.0).contains(t))
}

// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
pub fn summarize_subagents(now: f64, owner: &str, records: &[Value]) -> Value {
    let mut relevant = Vec::new();
    for record in records {
        let Some(when) = event_time(record) else {
            return subagent_unknown("malformed-event", None, false, Some(owner));
        };
        if record.get("ownerSessionId").and_then(text) == Some(owner) {
            relevant.push((when, record));
        }
    }
    relevant.sort_by(|a, b| a.0.total_cmp(&b.0));
    let Some((latest, _)) = relevant.last() else {
        return subagent_unknown("missing-events", None, true, Some(owner));
    };
    let age = rounded_age(now - latest);
    let unknown = |why| subagent_unknown(why, Some(age), true, Some(owner));
    if age < 0.0 {
        return unknown("clock-skew");
    }
    if age > SUBAGENT_AGE_MAX {
        return unknown("stale-source");
    }
    let mut open = HashSet::new();
    for (_, record) in relevant {
        let agent = record
            .get("agentId")
            .and_then(text)
            .expect("validated agent");
        let consistent = if record.get("event").and_then(text) == Some("start") {
            open.insert(agent)
        } else {
            open.remove(agent)
        };
        if !consistent {
            return unknown("inconsistent-events");
        }
    }
    let mut result = subagent_unknown(
        "unmatched-start-no-child-process-witness",
        Some(age),
        true,
        Some(owner),
    );
    result.set("observedOpenCount", Value::integer(open.len() as i128));
    result.set("sampledAt", Value::Float(now));
    if open.is_empty() {
        result.set("state", Value::string("known"));
        result.set("active", Value::integer(0));
        result.set("reason", Value::Null);
    }
    result
}

// client_models.py: def _is_windows_reparse_point(path: Path) -> bool
pub fn is_windows_reparse_point(path: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(path.symlink_metadata()?.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(false)
    }
}

// client_models.py: def _roots() -> dict[str, Path]
pub fn roots() -> Roots {
    let home = posix_path::expanduser("~", std::env::var("HOME").ok().as_deref());
    let base = |xdg, win, windows_dir, unix_dir| {
        std::env::var(xdg).unwrap_or_else(|_| {
            if cfg!(windows) {
                std::env::var(win).unwrap_or_else(|_| posix_path::posix_join(&home, windows_dir))
            } else {
                posix_path::posix_join(&home, unix_dir)
            }
        })
    };
    let data = base(
        "XDG_DATA_HOME",
        "LOCALAPPDATA",
        "AppData/Local",
        ".local/share",
    );
    let config = base("XDG_CONFIG_HOME", "APPDATA", "AppData/Roaming", ".config");
    let cursor = if cfg!(target_os = "macos") {
        posix_path::join(
            &home,
            "Library/Application Support/Cursor/User/globalStorage/state.vscdb",
        )
    } else {
        posix_path::join(&config, "Cursor/User/globalStorage/state.vscdb")
    };
    HashMap::from([
        ("claude".into(), posix_path::join(&home, ".claude/projects")),
        ("codex".into(), posix_path::join(&home, ".codex/sessions")),
        (
            "opencode".into(),
            posix_path::join(&data, "opencode/opencode.db"),
        ),
        ("cursor".into(), cursor),
    ])
}

// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
fn trusted(info: &Metadata) -> bool {
    !info.is_symlink() && info.uid() == getuid() && info.mode() & 0o022 == 0
}

// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
fn pathlib_path(path: &Path) -> &Path {
    match path.strip_prefix(".").unwrap_or(path) {
        p if p.as_os_str().is_empty() => Path::new("."),
        p => p,
    }
}

// client_models.py: def _safe(path: Path, root: Path, *, directory: bool = False) -> bool
pub fn safe(path: &Path, root: &Path, directory: bool) -> bool {
    let path = pathlib_path(path);
    let root = pathlib_path(root);
    let relative = if root == Path::new(".") && path.is_relative() {
        path
    } else if let Ok(relative) = path.strip_prefix(root) {
        relative
    } else {
        return false;
    };
    let mut current = root.to_path_buf();
    let acceptable = |p: &Path| {
        p.symlink_metadata().is_ok_and(|info| trusted(&info))
            && matches!(is_windows_reparse_point(p), Ok(false))
    };
    if !acceptable(&current) {
        return false;
    }
    for part in relative.components() {
        current.push(part);
        if !acceptable(&current) {
            return false;
        }
    }
    path.symlink_metadata().is_ok_and(|info| {
        if directory {
            info.is_dir()
        } else {
            info.is_file() && info.nlink() == 1
        }
    })
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn file_id(info: &Metadata) -> FileId {
    (info.dev(), info.ino())
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn identity(info: &Metadata) -> (FileId, u64, i64, i64) {
    (file_id(info), info.len(), info.mtime(), info.mtime_nsec())
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
fn open_private(path: &Path, feed: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | if feed { O_NONBLOCK } else { 0 })
        .open(path)
}

// client_models.py: def unique_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]
fn unique_pairs(line: &[u8]) -> Result<Value, &'static str> {
    match json_bytes::decode(line, json::LOADS_UNIQUE) {
        Err("OBJECT_PAIRS_HOOK") => Err("VALUEERROR"),
        decoded => decoded,
    }
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
pub fn parse_subagent_feed(raw: &[u8]) -> Result<Vec<Value>, &'static str> {
    if raw.len() > SUBAGENT_FEED_MAX {
        return Err("VALUEERROR");
    }
    let mut lines = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        if lines.len() == SUBAGENT_EVENTS_MAX {
            return Err("VALUEERROR");
        }
        let n = rest
            .iter()
            .position(|b| matches!(b, b'\n' | b'\r'))
            .unwrap_or(rest.len());
        lines.push(&rest[..n]);
        rest = &rest[n..];
        rest = rest.strip_prefix(b"\r").unwrap_or(rest);
        rest = rest.strip_prefix(b"\n").unwrap_or(rest);
    }
    let records = lines
        .into_iter()
        .map(unique_pairs)
        .collect::<Result<Vec<_>, _>>()?;
    if records.iter().any(|r| !matches!(r, Value::Object(_))) {
        return Err("VALUEERROR");
    }
    Ok(records)
}

// client_models.py: def _read_subagent_feed(path: Path) -> list[dict[str, Any]]
pub fn read_subagent_feed(path: &Path) -> Result<Vec<Value>, &'static str> {
    let code = |err| os_error_code(&err);
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("VALUEERROR");
    }
    let before = path.symlink_metadata().map_err(code)?;
    if !before.is_file()
        || before.nlink() != 1
        || before.len() > SUBAGENT_FEED_MAX as u64
        || before.mode() & 0o077 != 0
        || before.uid() != getuid()
        || is_windows_reparse_point(path).map_err(code)?
    {
        return Err("VALUEERROR");
    }
    let mut file = open_private(path, true).map_err(code)?;
    if file_id(&file.metadata().map_err(code)?) != file_id(&before) {
        return Err("VALUEERROR");
    }
    let mut raw = vec![0; SUBAGENT_FEED_MAX + 1];
    let bytes = file.read(&mut raw).map_err(code)?;
    if bytes > SUBAGENT_FEED_MAX
        || identity(&before) != identity(&file.metadata().map_err(code)?)
        || identity(&before) != identity(&path.symlink_metadata().map_err(code)?)
    {
        return Err("VALUEERROR");
    }
    parse_subagent_feed(&raw[..bytes])
}

// client_models.py: def collect_claude_subagents(now: float, *, feed_path: Path | None = None, owner_session_id: str | None = None, source_complete: bool = False) -> dict[str, Any]
pub fn collect_claude_subagents(
    now: f64,
    feed_path: Option<&Path>,
    owner_session_id: Option<&str>,
    source_complete: bool,
) -> Value {
    let (Some(path), Some(owner)) = (feed_path, owner_session_id) else {
        return subagent_unknown("unconfigured", None, false, None);
    };
    if !subagent_id(owner) {
        return subagent_unknown("invalid-owner", None, false, None);
    }
    if !source_complete {
        return subagent_unknown("partial-source", None, false, Some(owner));
    }
    match read_subagent_feed(path) {
        Ok(records) => summarize_subagents(now, owner, &records),
        Err(_) => subagent_unknown("unavailable-or-invalid-feed", None, false, Some(owner)),
    }
}

// client_models.py: def _recent_files(root: Path, *, codex: bool, deadline: float) -> list[Path]
pub fn recent_files(root: &Path, codex: bool, deadline: Instant) -> Vec<PathBuf> {
    if !safe(root, root, true) {
        return Vec::new();
    }
    let mut directories = Vec::new();
    if codex {
        let seconds = crate::remote_machines::wall_time().floor() as i64;
        let Some(offset) = agiw_posix_sys::utc_offset(seconds) else {
            return Vec::new();
        };
        let today = seconds.saturating_add(offset).div_euclid(86400);
        for i in 0..4 {
            let (y, m, d) = civil_from_days(today - i);
            directories.push(root.join(format!("{y:04}/{m:02}/{d:02}")));
        }
    } else {
        let Ok(entries) = root.read_dir() else {
            return Vec::new();
        };
        for entry in entries.take(128) {
            if Instant::now() >= deadline {
                break;
            }
            let Ok(entry) = entry else { return Vec::new() };
            let dir = entry.path();
            if safe(&dir, root, true) {
                directories.push(dir);
            }
        }
    }
    let mut candidates = Vec::new();
    for dir in directories {
        if Instant::now() >= deadline {
            break;
        }
        if !safe(&dir, root, true) {
            continue;
        }
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        for entry in entries.take(256) {
            if Instant::now() >= deadline {
                break;
            }
            let Ok(entry) = entry else { break };
            if !entry.file_name().as_encoded_bytes().ends_with(b".jsonl") {
                continue;
            }
            let path = entry.path();
            if safe(&path, root, false) {
                let Ok(info) = entry.metadata() else { break };
                candidates.push((info.mtime() as f64 + info.mtime_nsec() as f64 / 1e9, path));
            }
        }
    }
    newest_files(candidates)
}

// client_models.py: def _recent_files(root: Path, *, codex: bool, deadline: float) -> list[Path]
pub fn newest_files(mut candidates: Vec<(f64, PathBuf)>) -> Vec<PathBuf> {
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    candidates
        .into_iter()
        .take(MAX_FILES)
        .map(|(_, p)| p)
        .collect()
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
pub fn parse_tail(raw: &[u8], truncated: bool) -> io::Result<Vec<Value>> {
    raw.split(|&b| b == b'\n')
        .skip(usize::from(truncated))
        .filter(|line| !line.is_empty() && line.len() <= MAX_LINE)
        .filter_map(
            |line| match json_bytes::decode_with_message(line, json::LOADS) {
                Ok(row @ Value::Object(_)) => Some(Ok(row)),
                Err(("RECURSIONERROR", message)) => {
                    Some(Err(client_exception("RecursionError", message)))
                }
                _ => None,
            },
        )
        .collect()
}

// client_models.py: def _tail_records(path: Path, root: Path, limit: int = _MAX_TAIL) -> list[dict[str, Any]]
pub fn tail_records(path: &Path, root: &Path, limit: usize) -> io::Result<Vec<Value>> {
    if !safe(path, root, false) {
        return Ok(Vec::new());
    }
    let before = path.symlink_metadata()?;
    let mut file = open_private(path, false)?;
    let info = file.metadata()?;
    if file_id(&before) != file_id(&info) || !info.is_file() || info.nlink() != 1 || !trusted(&info)
    {
        return Ok(Vec::new());
    }
    let size = info.len();
    file.seek(SeekFrom::Start(size.saturating_sub(limit as u64)))?;
    let mut raw = Vec::new();
    file.take(limit as u64).read_to_end(&mut raw)?;
    parse_tail(&raw, size > limit as u64)
}

// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
pub fn record_observations(records: &[Value], client: &str) -> Vec<Observation> {
    let (kind, key, source) = if client == "codex" {
        ("turn_context", "payload", "codex-turn-context")
    } else {
        ("assistant", "message", "claude-assistant-record")
    };
    records
        .iter()
        .filter_map(|record| {
            if text(record.get("type")?)? != kind {
                return None;
            }
            Some(Observation {
                model: model(record.get(key)?.get("model")?)?.to_owned(),
                when: timestamp(record.get("timestamp")?)?,
                source: source.into(),
                state: None,
            })
        })
        .collect()
}

// client_models.py: def _codex_turn_contexts(records: list[dict[str, Any]]) -> list[tuple[str, float, str]]
pub fn codex_turn_contexts(records: &[Value]) -> Vec<Observation> {
    record_observations(records, "codex")
}

// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
pub fn session_observations(
    records: &[Value],
    client: &str,
    deep: impl FnOnce() -> io::Result<Option<Observation>>,
) -> io::Result<Vec<Observation>> {
    if client == "codex"
        && !records
            .iter()
            .any(|r| r.get("type").and_then(text) == Some("turn_context"))
    {
        Ok(deep()?.into_iter().collect())
    } else {
        Ok(record_observations(records, client))
    }
}

// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
fn deep_observation(
    path: &Path,
    root: &Path,
    deadline: Instant,
) -> io::Result<Option<Observation>> {
    let key = file_id(&path.symlink_metadata()?);
    if let Some(found) = CODEX_DEEP.lock().expect("deep scan cache").get(&key) {
        return Ok(found.clone());
    }
    if Instant::now() >= deadline {
        return Ok(None);
    }
    let deep = tail_records(path, root, MAX_CODEX_DEEP_TAIL)?;
    let last = codex_turn_contexts(&deep).pop();
    Ok(CODEX_DEEP
        .lock()
        .expect("deep scan cache")
        .entry(key)
        .or_insert(last)
        .clone())
}

// client_models.py: def _file_observations(root: Path, client: str, deadline: float) -> list[tuple[str, float, str]]
pub fn file_observations(
    root: &Path,
    client: &str,
    deadline: Instant,
) -> io::Result<Vec<Observation>> {
    let codex = client == "codex";
    let mut observations = Vec::new();
    for path in recent_files(root, codex, deadline) {
        if Instant::now() >= deadline {
            break;
        }
        let result = tail_records(&path, root, MAX_TAIL).and_then(|records| {
            session_observations(&records, client, || deep_observation(&path, root, deadline))
        });
        match result {
            Ok(found) => observations.extend(found),
            Err(error) if exception(&error).is_some() => return Err(error),
            Err(_) => continue,
        }
    }
    Ok(observations)
}

// client_models.py: def observed_message(raw: Any, created: Any) -> tuple[str, float, str, str] | None
pub fn observed_message(raw: &Value, created: &Value) -> Option<Observation> {
    let raw = text(raw).filter(|s| json::text::codepoints(s).count() <= MAX_LINE)?;
    let Parsed::Value(data) = json::loads_unicode(raw, json::LOADS) else {
        return None;
    };
    if text(data.get("role")?)? != "assistant" {
        return None;
    }
    let model = model(data.get("modelID")?)?;
    let when = data
        .get("time")
        .and_then(|t| t.get("created"))
        .and_then(timestamp)
        .or_else(|| timestamp(created))?;
    Some(Observation {
        model: model.into(),
        when,
        source: "opencode-assistant-record".into(),
        state: Some("observed".into()),
    })
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
pub fn session_choice(configured: &Value, updated: &Value) -> Option<Observation> {
    let raw = text(configured).filter(|s| json::text::codepoints(s).count() <= 4096)?;
    let Parsed::Value(choice) = json::loads_unicode(raw, json::LOADS) else {
        return None;
    };
    Some(Observation {
        model: model(choice.get("id")?)?.into(),
        when: timestamp(updated)?,
        source: "opencode-session-choice".into(),
        state: Some("configured".into()),
    })
}

// client_models.py: def same_file() -> bool
fn same_file(path: &Path, identity: FileId) -> bool {
    safe(path, path.parent().expect("database parent"), false)
        && path
            .symlink_metadata()
            .is_ok_and(|info| file_id(&info) == identity)
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
pub fn opencode_query() -> String {
    let pair = |data: &str, clock: &str, limit: usize| {
        format!(
        "json_array(CASE WHEN typeof({data})='text' AND length({data})<={limit} THEN {data} END, \
         CASE typeof({clock}) WHEN 'real' THEN printf('%!.17g',{clock}) WHEN 'blob' THEN NULL ELSE {clock} END, \
         typeof({clock})='real')"
    )
    };
    let message = pair("data", "time_created", MAX_LINE);
    let choice = pair("model", "time_updated", 4096);
    format!("SELECT {message} FROM message ORDER BY rowid DESC LIMIT 64;
        WITH recent AS (
          SELECT rowid AS seq, id, model, time_updated,
            CASE WHEN time_updated IS NULL OR time_updated COLLATE BINARY IN ('', X'')
                 THEN 0 ELSE time_updated END AS sort_key
          FROM session ORDER BY rowid DESC LIMIT 32
        ), key_types AS (
          SELECT seq,typeof(sort_key) AS current,lag(typeof(sort_key)) OVER (ORDER BY seq) AS previous
          FROM recent
        ), mismatch AS (
          SELECT current,previous FROM key_types WHERE current != previous
            AND NOT (current IN ('integer','real') AND previous IN ('integer','real'))
          ORDER BY seq LIMIT 1
        ), selected AS (SELECT * FROM recent ORDER BY sort_key DESC, seq DESC LIMIT 8)
        SELECT CASE WHEN EXISTS (SELECT 1 FROM mismatch)
          THEN (SELECT json_array('TYPEERROR',current,previous) FROM mismatch)
          ELSE json_array(json({choice}), json((SELECT json_group_array(json({message})) FROM
          (SELECT data,time_created FROM message WHERE session_id=selected.id ORDER BY time_created DESC LIMIT 12))))
        END FROM selected ORDER BY sort_key DESC, seq DESC;\n")
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
fn sqlite_pair(row: &Value) -> io::Result<(&Value, Value)> {
    let Value::Array(fields) = row else {
        return Err(io::Error::other("invalid SQLite row"));
    };
    let [raw, clock, real] = fields.as_slice() else {
        return Err(io::Error::other("invalid SQLite fields"));
    };
    let when = if real.truthy() {
        Value::Float(
            text(clock)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| io::Error::other("invalid SQLite time"))?,
        )
    } else {
        clock.clone()
    };
    Ok((raw, when))
}

#[derive(Debug)]
struct ClientException {
    class: &'static str,
    message: String,
}

// client_models.py: def collect_clients(now=None, **kwargs)
fn client_exception(class: &'static str, message: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        ClientException { class, message },
    )
}

// client_models.py: def collect_clients(now=None, **kwargs)
fn exception(error: &io::Error) -> Option<&ClientException> {
    error.get_ref()?.downcast_ref()
}

impl std::fmt::Display for ClientException {
    // client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.class, self.message)
    }
}

impl std::error::Error for ClientException {}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
pub fn parse_opencode_rows(rows: &str) -> io::Result<Vec<Observation>> {
    let mut found = Vec::new();
    for row in rows.lines() {
        let Parsed::Value(value) = json::loads(row, json::LOADS) else {
            return Err(io::Error::other("invalid SQLite result"));
        };
        let Value::Array(fields) = &value else {
            return Err(io::Error::other("invalid SQLite row"));
        };
        if let [Value::String(kind), left, right] = fields.as_slice() {
            if kind == "TYPEERROR" {
                let name = |v: &Value| match v.as_str() {
                    Some("integer") => "int",
                    Some("real") => "float",
                    Some("blob") => "bytes",
                    _ => "str",
                };
                return Err(client_exception(
                    "TypeError",
                    format!(
                        "'<' not supported between instances of '{}' and '{}'",
                        name(left),
                        name(right)
                    ),
                ));
            }
        }
        if let [configured, Value::Array(messages)] = fields.as_slice() {
            for message in messages {
                let (raw, created) = sqlite_pair(message)?;
                found.extend(observed_message(raw, &created));
            }
            let (raw, updated) = sqlite_pair(configured)?;
            found.extend(session_choice(raw, &updated));
        } else {
            let (raw, created) = sqlite_pair(&value)?;
            found.extend(observed_message(raw, &created));
        }
    }
    Ok(found)
}

// client_models.py: def _opencode_observations(path: Path, deadline: float) -> list[tuple[str, float, str, str]]
pub fn opencode_observations(path: &Path, deadline: Instant) -> io::Result<Vec<Observation>> {
    let Some(root) = path.parent() else {
        return Ok(Vec::new());
    };
    if !safe(root, root, true) || !safe(path, root, false) {
        return Ok(Vec::new());
    }
    let before = path.symlink_metadata()?;
    let identity = file_id(&before);
    if before.len() > 4 * 1024u64.pow(3) {
        return Ok(Vec::new());
    }
    if !path.is_absolute() {
        return Err(io::Error::other(
            "relative path can't be expressed as a file URI",
        ));
    }
    let mut child = BoundedChild::spawn(|| {
        Command::new("/usr/bin/sqlite3")
            .env_clear()
            .args([
                "-init",
                "/dev/null",
                "-batch",
                "-bail",
                "-safe",
                "-readonly",
            ])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    })?;
    let mut input = child.stdin.take().expect("sqlite stdin");
    let mut output = BufReader::new(child.stdout.take().expect("sqlite stdout"));
    let (tx, rx) = mpsc::channel();
    let database = path.to_owned();
    std::thread::Builder::new().spawn(move || {
        let read = move || -> io::Result<String> {
            input.write_all(
                b".timeout 100\nPRAGMA query_only=ON; PRAGMA trusted_schema=OFF; SELECT 1;\n",
            )?;
            let mut ready = String::new();
            output.read_line(&mut ready)?;
            if ready != "1\n" || !same_file(&database, identity) {
                return Err(io::Error::other("OpenCode database changed while opening"));
            }
            input.write_all(opencode_query().as_bytes())?;
            drop(input);
            let mut rows = String::new();
            output.read_to_string(&mut rows)?;
            Ok(rows)
        };
        drop(tx.send(read()));
    })?;
    let rows = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "OpenCode query deadline",
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(io::Error::other("sqlite reader stopped"))
        }
    };
    let rows = rows?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "OpenCode query deadline",
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    if !status.success() {
        return Err(io::Error::other("OpenCode query failed"));
    }
    if !same_file(path, identity) {
        return Err(io::Error::other("OpenCode database changed while reading"));
    }
    parse_opencode_rows(&rows)
}

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
pub fn project(
    client: &str,
    observations: &[Observation],
    now: f64,
) -> Result<(Value, Value), &'static str> {
    let label = match client {
        "codex" => "Codex",
        "claude" => "Claude",
        "opencode" => "OpenCode",
        "cursor" => "Cursor",
        "grok" => "Grok",
        _ => return Err("KEYERROR"),
    };
    let mut selected: Vec<_> = observations
        .iter()
        .filter(|item| item.when <= now)
        .collect();
    let observed = |item: &&Observation| matches!(item.state.as_deref(), None | Some("observed"));
    let has_observed = selected.iter().any(observed);
    if has_observed {
        selected.retain(observed);
    }
    selected.sort_by(|a, b| b.when.partial_cmp(&a.when).expect("eligible timestamps"));
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for item in selected {
        if !seen.insert(&item.model) {
            continue;
        }
        let age = now - item.when;
        models.push(Value::object(vec![
            ("id", Value::string(&item.model)),
            (
                "modelState",
                Value::string(if has_observed {
                    "observed"
                } else {
                    "configured"
                }),
            ),
            ("observedAt", Value::Float(item.when)),
            (
                "ageSeconds",
                if age > 0.0 {
                    Value::Float(rounded_age(age))
                } else {
                    Value::integer(0)
                },
            ),
            ("activity", Value::string("unknown")),
            ("source", Value::string(&item.source)),
        ]));
        if models.len() == 3 {
            break;
        }
    }
    let top = |key| {
        models
            .first()
            .and_then(|m| m.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let (state, detail) = if models.is_empty() {
        ("unknown", "No bounded model metadata available")
    } else if has_observed {
        (
            "observed",
            "Recorded model identity; current activity unknown",
        )
    } else {
        (
            "configured",
            "Saved session choice; current activity unknown",
        )
    };
    let source = Value::object(vec![
        ("id", Value::string(format!("{client}-metadata"))),
        ("label", Value::string(format!("{label} metadata"))),
        (
            "state",
            Value::string(if models.is_empty() {
                "unavailable"
            } else {
                "recorded"
            }),
        ),
        ("ageSeconds", top("ageSeconds")),
        ("detail", Value::string(detail)),
    ]);
    let row = Value::object(vec![
        ("id", Value::string(client)),
        ("label", Value::string(label)),
        ("model", top("id")),
        ("modelState", Value::string(state)),
        ("observedAt", top("observedAt")),
        ("ageSeconds", top("ageSeconds")),
        ("activity", Value::string("unknown")),
        ("source", top("source")),
        ("detail", Value::string(detail)),
        ("models", Value::Array(models)),
    ]);
    Ok((row, source))
}

// client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
pub fn refresh_cached(cached: &ClientRows, sampled: f64) -> Option<ClientRows> {
    let (mut clients, mut sources) = cached.clone();
    for (row, source) in clients.iter_mut().zip(&mut sources) {
        let Value::Array(models) = row.get("models").expect("cached models") else {
            panic!("cached models")
        };
        let mut models = models.clone();
        for item in &mut models {
            let Some(Value::Float(when)) = item.get("observedAt") else {
                panic!("cached timestamp")
            };
            if *when > sampled {
                return None;
            }
            item.set("ageSeconds", Value::Float(rounded_age(sampled - when)));
        }
        if let Some(top) = models.first() {
            let age = top.get("ageSeconds").expect("cached age").clone();
            row.set("ageSeconds", age.clone());
            source.set("ageSeconds", age);
            source.set("state", Value::string("recorded"));
        }
        row.set("models", Value::Array(models));
    }
    Some((clients, sources))
}

// client_models.py: def collect_clients(now=None, **kwargs)
pub fn project_source(
    client: &str,
    observations: io::Result<Vec<Observation>>,
    sampled: f64,
) -> Outcome<(Value, Value)> {
    if let Err(error) = &observations {
        if let Some(exc) = exception(error) {
            return Err(ProbeError {
                code: if exc.class == "TypeError" {
                    "TYPEERROR"
                } else {
                    "RECURSIONERROR"
                },
                message: exc.message.clone().into(),
            });
        }
    }
    let (row, mut source) = project(client, observations.as_deref().unwrap_or(&[]), sampled)
        .map_err(|code| ProbeError {
            code,
            message: client.into(),
        })?;
    if observations.is_err() {
        source.set("state", Value::string("error"));
        source.set(
            "detail",
            Value::string("Local metadata unavailable or invalid"),
        );
    }
    Ok((row, source))
}

// client_models.py: def collect_clients(now: float | None = None, *, roots: dict[str, Path] | None = None, subagent_feed_path: Path | None = None, subagent_owner_session_id: str | None = None, subagent_source_complete: bool = False) -> tuple[list[dict], list[dict]]
pub fn collect_clients(
    now: Option<f64>,
    paths: Option<&Roots>,
    subagent_feed_path: Option<&Path>,
    subagent_owner_session_id: Option<&str>,
    subagent_source_complete: bool,
) -> Outcome<ClientRows> {
    let sampled = now.unwrap_or_else(crate::remote_machines::wall_time);
    let use_cache = paths.is_none() && subagent_feed_path.is_none();
    if use_cache {
        if let Some((at, rows)) = &*CACHE.lock().expect("client cache") {
            if at.elapsed() < CACHE_SECONDS {
                if let Some(rows) = refresh_cached(rows, sampled) {
                    return Ok(rows);
                }
            }
        }
    }
    let defaults;
    let paths = if let Some(paths) = paths {
        paths
    } else {
        defaults = roots();
        &defaults
    };
    let deadline = Instant::now() + Duration::from_millis(350);
    let mut clients = Vec::new();
    let mut sources = Vec::new();
    for client in ["claude", "codex", "opencode", "cursor", "grok"] {
        let path = || {
            paths.get(client).ok_or_else(|| ProbeError {
                code: "KEYERROR",
                message: format!("'{client}'").into(),
            })
        };
        let observations = match client {
            "opencode" => opencode_observations(path()?, deadline),
            "cursor" | "grok" => Ok(Vec::new()),
            _ => file_observations(path()?, client, deadline),
        };
        let (mut row, mut source) = project_source(client, observations, sampled)?;
        if matches!(client, "cursor" | "grok") {
            let detail = if client == "grok" {
                "No supported bounded local Grok model metadata source; activity unknown"
            } else if paths.get(client).is_some_and(|p| {
                p.parent()
                    .is_some_and(|root| safe(root, root, true) && safe(p, root, false))
            }) {
                "Cursor local database found; no supported model identity field. Current activity unknown"
            } else {
                "No supported bounded Cursor model metadata available; activity unknown"
            };
            row.set("detail", Value::string(detail));
            source.set("detail", Value::string(detail));
        }
        let subagents = if client == "claude" {
            collect_claude_subagents(
                sampled,
                subagent_feed_path,
                subagent_owner_session_id,
                subagent_source_complete,
            )
        } else {
            subagent_unknown("unsupported-client", None, false, None)
        };
        row.set("subagents", subagents);
        clients.push(row);
        sources.push(source);
    }
    let result = (clients, sources);
    if use_cache {
        *CACHE.lock().expect("client cache") = Some((Instant::now(), result.clone()));
    }
    Ok(result)
}

// CPython 3.13, Modules/_datetimemodule.c: static int parse_isoformat_time(const char *dtstr, size_t dtlen, int *hour, int *minute, int *second, int *microsecond, int *tzoffset, int *tzmicrosecond)
fn clock_before_zone(clock: &str) -> Option<&str> {
    if clock.contains('Z') {
        return None;
    }
    if iso_clock(clock, false).is_some() {
        return Some(clock);
    }
    if let Some((_, fraction)) = iso_fraction(clock) {
        let leading = fraction
            .as_bytes()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if leading >= 6 {
            let shortened = clock.strip_suffix(&fraction[leading..])?;
            return iso_clock(shortened, false).map(|_| shortened);
        }
        return None;
    }
    let extra = clock.as_bytes().last().copied()?;
    if !extra.is_ascii() || extra == b'.' || extra == b',' || clock.contains('\0') {
        return None;
    }
    let shortened = &clock[..clock.len() - 1];
    iso_clock(shortened, false).map(|_| shortened)
}
