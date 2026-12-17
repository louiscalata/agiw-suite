use crate::eci_fast_check::values::{get, int, num, pairs, s};
use crate::inference_stats::type_name;
use crate::json::{self, Parsed, Value};
use crate::py_int::PyInt;
use crate::python_datetime::fromisoformat;
use crate::python_str::{decimal_value, strip};
use crate::python_sum::integer_float;
use crate::telemetry_records;
pub use crate::telemetry_records::integer;
use agiw_posix_sys::{openat_read, peer_feed::stat_at, O_DIRECTORY, O_NOFOLLOW};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use Value::{Array, Bool, Float, Null, Object};

pub const SCHEMA: &str = "agiw.pair-status.v1";
pub const SETTINGS: &str = "settings.json";
pub const ADMISSION: &str = "cluster/admission.json";
pub const MEMBERS: &str = "cluster/members.json";
pub const WORKLOADS: &str = "workloads-history.json";
pub const LOG: &str = "logs/nvpair.jsonl";
pub const ALLOWED: [&str; 5] = [SETTINGS, ADMISSION, MEMBERS, WORKLOADS, LOG];
const FORBIDDEN_NAMES: [&str; 5] = [
    "node.key",
    "node.crt",
    "identity.json",
    "node-id.json",
    ".updaterId",
];
pub const MAX_SMALL: usize = 64 * 1024;
pub const MAX_WORKLOADS: usize = 2 * 1024 * 1024;
pub const TAIL_BYTES: usize = 64 * 1024;
pub const LOG_FRESH_SECONDS: f64 = 120.0;
pub const HISTORY_FRESH_SECONDS: f64 = 330.0;
pub const NODE_FRESH_SECONDS: f64 = 30.0;
pub const FUTURE_TOLERANCE: f64 = 5.0;
pub const MAX_MEMBERS: usize = 16;
pub const MAX_NODES: usize = 16;
pub const MAX_ENGINES: usize = 8;
pub const MAX_WORKLOAD_ROWS: usize = 10000;
pub const MAX_LOADED_NAMES: usize = 16;
pub const NOTE: &str = "PAIR's own engine flags and discovery claims; not verified, and seen to contradict LM Studio's own status on this Mac";
const EPOCH_MIN: f64 = 1577836800.0;
const EPOCH_MAX: f64 = 4102444800.0;
const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
pub enum Pattern {
    Text,
    Word,
    Model,
}

// pair_status.py: def _text(value, pattern=_TEXT)
fn label(candidate: &str, limit: usize, punctuation: &str) -> bool {
    let mut bytes = candidate.bytes();
    candidate.len() <= limit
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || punctuation.contains(char::from(b)))
}

// pair_status.py: def _text(value, pattern=_TEXT)
pub fn text(value: Option<&Value>, pattern: Pattern) -> Option<String> {
    let Some(Value::String(v)) = value else {
        return None;
    };
    match pattern {
        Pattern::Text => telemetry_records::text(value, 80),
        Pattern::Word => label(v, 32, "._:-").then(|| v.clone()),
        Pattern::Model => label(v, 160, "._:/@+-").then(|| v.clone()),
    }
}

// pair_status.py: def _bool(value)
pub fn boolean(value: Option<&Value>) -> Value {
    match value {
        Some(Bool(b)) => Bool(*b),
        _ => Null,
    }
}

// pair_status.py: def _epoch_seconds(value)
pub fn epoch_seconds(value: Option<&Value>) -> Result<Option<f64>> {
    let Some(Value::Integer(digits)) = value else {
        return Ok(None);
    };
    let v = integer_float(digits).map_err(|e| Error {
        code: e.code,
        message: e.message.to_owned(),
    })?;
    let seconds = if v > EPOCH_MAX { v / 1000.0 } else { v };
    Ok((EPOCH_MIN..=EPOCH_MAX)
        .contains(&seconds)
        .then_some(seconds))
}

// pair_status.py: def _iso_seconds(value)
pub fn iso_seconds(value: Option<&Value>) -> Option<f64> {
    let Value::String(raw) = value? else {
        return None;
    };
    let mut stamp = String::with_capacity(30);
    for (i, c) in raw.strip_suffix('Z')?.chars().enumerate() {
        if i >= 29 {
            return None;
        }
        if c.is_ascii() {
            stamp.push(c);
        } else {
            let allowed = match i {
                0..=3 | 15 | 18 | 20.. => true,
                9 => stamp.ends_with(['1', '2']),
                12 => stamp.ends_with(['0', '1']),
                _ => false,
            };
            if !allowed {
                return None;
            }
            stamp.push(char::from_digit(decimal_value(c)?, 10)?);
        }
    }
    let (whole, fraction) = stamp.split_at_checked(19)?;
    let seconds = fromisoformat(&format!("{whole}Z"))? / 1_000_000;
    let decimal = if fraction.is_empty() {
        0.0
    } else {
        let digits = fraction.strip_prefix('.')?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        fraction.parse::<f64>().ok()?
    };
    Some(seconds as f64 + decimal)
}

// pair_status.py: def _raw_age(seen, now)
pub fn raw_age(seen: Option<f64>, now: f64) -> Option<f64> {
    let at = seen?;
    if at - now > FUTURE_TOLERANCE {
        None
    } else {
        Some((now - at).max(0.0))
    }
}

// pair_status.py: def _age(seen, now)
pub fn age(seen: Option<f64>, now: f64) -> Value {
    raw_age(seen, now).map_or(Null, |v| {
        Float(format!("{v:.1}").parse().expect("rounded seconds"))
    })
}

// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub fn open_directory(path: &Path, parent: Option<&File>) -> Result<(Option<File>, &'static str)> {
    open_directory_with(path, parent, || {})
}

// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub fn open_directory_with(
    path: &Path,
    parent: Option<&File>,
    before_classify: impl FnOnce(),
) -> Result<(Option<File>, &'static str)> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error {
            code: "VALUEERROR",
            message: "open: embedded null character in path".into(),
        });
    }
    let opened = match parent {
        Some(fd) => openat_read(fd, path.as_os_str(), true),
        None => OpenOptions::new()
            .read(true)
            .custom_flags(O_DIRECTORY | O_NOFOLLOW)
            .open(path),
    };
    let reason = match opened {
        Ok(file) => return Ok((Some(file), "ok")),
        Err(e) if e.kind() == ErrorKind::NotFound => "missing",
        Err(e) if e.kind() == ErrorKind::NotADirectory || e.raw_os_error() == Some(ELOOP) => {
            before_classify();
            let link = match parent {
                Some(fd) => stat_at(fd, path.as_os_str()).is_ok_and(|info| info.symlink),
                None => path.is_symlink(),
            };
            if link {
                "symlink"
            } else {
                "not-regular"
            }
        }
        Err(_) => "unreadable",
    };
    Ok((None, reason))
}

#[derive(Debug)]
pub struct Reading {
    pub data: Option<Vec<u8>>,
    pub status: &'static str,
    pub mtime: Option<f64>,
    pub truncated: bool,
}

impl Reading {
    // pair_status.py: def _read(directory_fd, rel, limit, *, tail=False)
    fn absent(status: &'static str) -> Self {
        Self {
            data: None,
            status,
            mtime: None,
            truncated: false,
        }
    }
}

// pair_status.py: def _read(directory_fd, rel, limit, *, tail=False)
fn bounded_read(file: File, limit: usize, tail: bool) -> io::Result<Reading> {
    let info = file.metadata()?;
    if !info.is_file() {
        return Ok(Reading::absent("not-regular"));
    }
    let mtime = Some(info.mtime() as f64 + info.mtime_nsec() as f64 / 1_000_000_000.0);
    let too_large = || Reading {
        mtime,
        ..Reading::absent("too-large")
    };
    let (start, size) = if tail {
        (info.len().saturating_sub(limit as u64), limit)
    } else {
        if info.len() > limit as u64 {
            return Ok(too_large());
        }
        (0, limit + 1)
    };
    let mut data = vec![0; size];
    let n = file.read_at(&mut data, start)?;
    if n > limit {
        return Ok(too_large());
    }
    data.truncate(n);
    Ok(Reading {
        data: Some(data),
        status: "ok",
        mtime,
        truncated: start > 0,
    })
}

// pair_status.py: def _read(directory_fd, rel, limit, *, tail=False)
pub fn read(directory: &File, rel: &str, limit: usize, tail: bool) -> Result<Reading> {
    let name = rel.rsplit('/').next().expect("basename");
    if !ALLOWED.contains(&rel) || FORBIDDEN_NAMES.contains(&name) {
        return Err(Error {
            code: "VALUEERROR",
            message: "PAIR file is not on the read allowlist".into(),
        });
    }
    Ok(match openat_read(directory, name.as_ref(), false) {
        Ok(fd) => bounded_read(fd, limit, tail).unwrap_or_else(|_| Reading::absent("unreadable")),
        Err(e) if e.kind() == ErrorKind::NotFound => Reading::absent("missing"),
        Err(e) if e.raw_os_error() == Some(ELOOP) => Reading::absent("symlink"),
        Err(_) => Reading::absent("unreadable"),
    })
}

// pair_status.py: def _json(data)
pub fn parse_json(data: Option<&[u8]>) -> Value {
    let Some(text) = data.and_then(|b| std::str::from_utf8(b).ok()) else {
        return Null;
    };
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        Parsed::Invalid | Parsed::TooDeep => Null,
    }
}

// pair_status.py: def _members(value)
fn uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

// pair_status.py: def _members(value)
pub fn members(value: &Value) -> (Value, Value, &'static str) {
    let invalid = || (Null, Object(vec![]), "invalid");
    let Array(rows) = value else { return invalid() };
    if rows.len() > MAX_MEMBERS {
        return (Null, Object(vec![]), "too-many-members");
    }
    let mut output = Vec::new();
    let mut names = Object(vec![]);
    for row in rows {
        let (Some(name), Some(state), Some(epoch), Some(Value::String(id))) = (
            text(row.get("name"), Pattern::Text),
            text(row.get("state"), Pattern::Word),
            integer(row.get("admissionEpoch"), 0, 1 << 31),
            row.get("nodeUuid"),
        ) else {
            return invalid();
        };
        if !uuid(id) {
            return invalid();
        }
        names.set(id, s(&name));
        output.push(Value::object(vec![
            ("name", Value::String(name)),
            ("state", Value::String(state)),
            ("admissionEpoch", Value::integer(epoch)),
        ]));
    }
    (Array(output), names, "ok")
}

// pair_status.py: def _engine_rows(value)
pub fn engine_rows(value: &Value) -> Value {
    let Array(rows) = value else { return Null };
    Array(
        rows.iter()
            .take(MAX_ENGINES)
            .filter_map(|row| {
                let engine = text(row.get("engine"), Pattern::Word)?;
                Some(Value::object(vec![
                    ("engine", Value::String(engine)),
                    ("installed", boolean(row.get("installed"))),
                    ("running", boolean(row.get("running"))),
                    ("healthy", boolean(row.get("healthy"))),
                    (
                        "port",
                        integer(row.get("port"), 1, 65535).map_or(Null, Value::integer),
                    ),
                ]))
            })
            .collect(),
    )
}

// pair_status.py: def _node(row, now)
fn model_lists(value: Option<&Value>) -> Option<Vec<&[Value]>> {
    let Object(entries) = value? else { return None };
    entries
        .iter()
        .map(|(_, v)| match v {
            Array(rows) => Some(rows.as_slice()),
            _ => None,
        })
        .collect()
}

// pair_status.py: def _node(row, now)
pub fn node(row: &Value, now: f64) -> Result<Value> {
    if !matches!(row, Object(_)) {
        return Err(Error {
            code: "ATTRIBUTEERROR",
            message: format!("'{}' object has no attribute 'get'", type_name(row)),
        });
    }
    let seen = epoch_seconds(row.get("lastSeen"))?;
    let reason = match seen {
        None => s("unknown-last-seen"),
        Some(t) if t - now > FUTURE_TOLERANCE => s("future-last-seen"),
        Some(t) if now - t > NODE_FRESH_SECONDS => s("stale-last-seen"),
        _ => Null,
    };
    let models = row.get("modelsByEngine");
    let engines = if let Some(Object(entries)) = models {
        let mut names: Vec<_> = entries
            .iter()
            .map(|(k, _)| k)
            .filter(|k| label(k, 32, "._:-"))
            .collect();
        names.sort_unstable();
        Array(names.into_iter().take(MAX_ENGINES).map(|k| s(k)).collect())
    } else {
        Null
    };
    let mut model_count = Null;
    let mut loaded_count = Null;
    let mut loaded_names = Null;
    if reason == Null {
        if let Some(lists) = model_lists(models) {
            model_count = num(lists.iter().map(|v| v.len()).sum());
        }
        if let Some(lists) = model_lists(row.get("loadedByEngine")) {
            let count = lists.iter().map(|v| v.len()).sum();
            loaded_count = num(count);
            if count <= MAX_LOADED_NAMES {
                let names: Option<Vec<_>> = lists
                    .into_iter()
                    .flatten()
                    .map(|n| text(Some(n), Pattern::Model).map(Value::String))
                    .collect();
                loaded_names = names.map_or(Null, Array);
            }
        }
    }
    Ok(Value::object(vec![
        (
            "name",
            text(row.get("name"), Pattern::Text).map_or(Null, Value::String),
        ),
        ("lastSeenAgeSeconds", age(seen, now)),
        ("residencyReason", reason),
        ("trusted", boolean(row.get("trusted"))),
        ("clustered", boolean(row.get("clustered"))),
        ("pairClaimEngines", engines),
        ("pairClaimModelCount", model_count),
        ("pairClaimLoadedCount", loaded_count),
        ("pairClaimLoadedModels", loaded_names),
    ]))
}

pub struct Tail {
    pub lines: usize,
    pub skipped: usize,
    pub newest: Option<f64>,
    pub discovery: Value,
    pub discovery_at: Option<f64>,
    pub polls: Value,
}

// pair_status.py: def _tail(data, truncated, now)
pub fn tail(data: Option<&[u8]>, truncated: bool, now: f64) -> Tail {
    let mut output = Tail {
        lines: 0,
        skipped: 0,
        newest: None,
        discovery: Null,
        discovery_at: None,
        polls: Object(vec![]),
    };
    let Some(data) = data else { return output };
    for line in data.split(|b| *b == b'\n').skip(usize::from(truncated)) {
        if line.iter().all(|b| matches!(b, b' ' | b'\t'..=b'\r')) {
            continue;
        }
        let entry = parse_json(Some(line));
        let Some(at) = iso_seconds(entry.get("time")) else {
            output.skipped += 1;
            continue;
        };
        let Some(Value::String(message)) = entry
            .get("message")
            .filter(|v| matches!(v,Value::String(t) if !strip(t).is_empty()))
        else {
            output.skipped += 1;
            continue;
        };
        output.lines += 1;
        if at - now <= FUTURE_TOLERANCE && output.newest.is_none_or(|t| at > t) {
            output.newest = Some(at);
        }
        if message == "discovery:nodes-changed" {
            if let Some(payload @ Array(_)) = entry.get("data") {
                output.discovery = payload.clone();
                output.discovery_at = Some(at);
            }
        } else if let Some(id) = message.strip_prefix("remote engine status polled for ") {
            if id.len() == 36
                && id
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
            {
                let engines = engine_rows(get(get(&entry, "data"), "engines"));
                if engines != Null {
                    output.polls.set(id, Array(vec![Float(at), engines]));
                }
            }
        }
    }
    output
}

#[derive(Default)]
struct Counts {
    positions: HashMap<String, usize>,
    entries: Vec<(String, usize)>,
}

impl Counts {
    // pair_status.py: def _workloads(value, names, now)
    fn add(&mut self, name: &str, amount: usize) {
        let i = self.positions.entry(name.to_owned()).or_insert_with(|| {
            self.entries.push((name.to_owned(), 0));
            self.entries.len() - 1
        });
        self.entries[*i].1 += amount;
    }

    // pair_status.py: def _workloads(value, names, now)
    fn into_value(self) -> Value {
        Object(self.entries.into_iter().map(|(k, n)| (k, num(n))).collect())
    }
}

// pair_status.py: def _workloads(value, names, now)
pub fn workloads(value: &Value, names: &Value, now: f64) -> Result<Value> {
    let Array(rows) = value else { return Ok(Null) };
    if rows.len() > MAX_WORKLOAD_ROWS {
        return Ok(Null);
    }
    let mut states = Counts::default();
    let mut engines = Counts::default();
    let mut nodes = Counts::default();
    for (_, name) in pairs(names) {
        let Value::String(name) = name else {
            panic!("invalid member name")
        };
        nodes.add(name, 0);
    }
    let mut newest: Option<f64> = None;
    for row in rows {
        let (Some(state), Some(engine)) = (
            text(row.get("state"), Pattern::Word),
            text(row.get("engine"), Pattern::Word),
        ) else {
            return Ok(Null);
        };
        let Some(created) = epoch_seconds(row.get("createdAt"))? else {
            return Ok(Null);
        };
        states.add(&state, 1);
        engines.add(&engine, 1);
        let scheduled = match row.get("scheduledOn") {
            Some(Value::String(id)) => names.get(id),
            _ => None,
        };
        nodes.add(
            match scheduled {
                Some(Value::String(name)) if !name.is_empty() => name,
                _ => "unidentified node",
            },
            1,
        );
        for field in ["completedAt", "startedAt", "createdAt"] {
            let at = if field == "createdAt" {
                Some(created)
            } else {
                epoch_seconds(row.get(field))?
            };
            if let Some(t) = at.filter(|t| t - now <= FUTURE_TOLERANCE) {
                newest = Some(newest.map_or(t, |v| v.max(t)));
                break;
            }
        }
    }
    Ok(Value::object(vec![
        ("total", num(rows.len())),
        ("byState", states.into_value()),
        ("byEngine", engines.into_value()),
        ("byNode", nodes.into_value()),
        ("newestAgeSeconds", age(newest, now)),
    ]))
}

#[derive(Debug)]
pub struct Readings {
    pub status: &'static str,
    pub files: BTreeMap<&'static str, Reading>,
}

// pair_status.py: def read_pair_files(root=None)
pub fn read_pair_files(root: Option<&Path>) -> Result<Readings> {
    let root = match root {
        None => std::env::home_dir()
            .expect("Path.home")
            .join("Library/Application Support/Nvidia Corporation/Personal AI Router"),
        Some(path) if path.as_os_str().is_empty() => PathBuf::from("."),
        Some(path) => path.components().collect(),
    };
    let (directory, status) = open_directory(&root, None)?;
    let mut files = BTreeMap::new();
    let Some(directory) = directory else {
        return Ok(Readings { status, files });
    };
    let cluster = open_directory(Path::new("cluster"), Some(&directory))?;
    let logs = open_directory(Path::new("logs"), Some(&directory))?;
    for rel in ALLOWED {
        let reading = match rel {
            SETTINGS => read(&directory, rel, MAX_SMALL, false)?,
            WORKLOADS => read(&directory, rel, MAX_WORKLOADS, false)?,
            _ => {
                let (parent, reason) = if rel == LOG { &logs } else { &cluster };
                if let Some(fd) = parent {
                    read(
                        fd,
                        rel,
                        if rel == LOG { TAIL_BYTES } else { MAX_SMALL },
                        rel == LOG,
                    )?
                } else {
                    Reading::absent(reason)
                }
            }
        };
        files.insert(rel, reading);
    }
    Ok(Readings { status, files })
}

// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
fn initial_status() -> Value {
    Value::object(vec![
        ("schema", s(SCHEMA)),
        ("state", s("unknown")),
        ("reason", Null),
        ("detail", Null),
        ("installed", Null),
        (
            "evidence",
            Value::object(vec![("logAgeSeconds", Null), ("historyAgeSeconds", Null)]),
        ),
        (
            "cluster",
            Value::object(vec![
                ("name", Null),
                ("epoch", Null),
                ("memberCount", Null),
                ("members", Null),
            ]),
        ),
        ("nodes", Null),
        ("discoveryAgeSeconds", Null),
        ("workloads", Null),
        (
            "pairSays",
            Value::object(vec![("note", s(NOTE)), ("engines", Array(vec![]))]),
        ),
        ("files", Object(vec![])),
        (
            "tail",
            Value::object(vec![
                ("bytes", num(0)),
                ("lines", num(0)),
                ("skipped", num(0)),
            ]),
        ),
    ])
}

// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
fn unavailable(mut doc: Value, status: &str) -> Value {
    let (reason, detail) = match status {
        "missing" => {
            doc.set("installed", Bool(false));
            (
                "not-found",
                "NVIDIA PAIR's data folder was not found on this Mac; its state is unknown",
            )
        }
        "unreadable" => (
            "unreadable",
            "NVIDIA PAIR's data folder could not be inspected",
        ),
        "reader-failed" => (
            "reader-failed",
            "NVIDIA PAIR status reader failed; state unknown",
        ),
        _ => (
            "not-a-directory",
            "NVIDIA PAIR's data path is not a plain folder; not read",
        ),
    };
    doc.set("reason", s(reason));
    doc.set("detail", s(detail));
    doc
}

// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
fn engine_reports(polls: &Value, names: &Value, now: f64) -> Value {
    let mut reports = Vec::new();
    for (id, poll) in pairs(polls) {
        let name = match names.get(id) {
            Some(Value::String(name)) => Some(name.as_str()),
            _ => None,
        };
        let Array(items) = poll else { unreachable!() };
        let [Float(at), engines] = &items[..] else {
            unreachable!()
        };
        reports.push((
            name.unwrap_or("~"),
            Value::object(vec![
                ("node", s(name.unwrap_or("unidentified peer"))),
                ("reportedAgeSeconds", age(Some(*at), now)),
                ("engines", engines.clone()),
            ]),
        ));
    }
    reports.sort_by_key(|(name, _)| *name);
    Array(reports.into_iter().map(|(_, row)| row).collect())
}

// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
fn freshness(doc: &mut Value, log_age: Option<f64>, history_age: Option<f64>) {
    if let Some(n) = log_age.filter(|n| *n <= LOG_FRESH_SECONDS) {
        doc.set("state", s("up"));
        doc.set(
            "detail",
            Value::String(format!("PAIR wrote its log {} s ago", n as i64)),
        );
    } else if let Some(n) = history_age.filter(|n| *n <= HISTORY_FRESH_SECONDS) {
        doc.set("state", s("up"));
        doc.set(
            "detail",
            Value::String(format!(
                "PAIR rewrote its workload history {} s ago",
                n as i64
            )),
        );
    } else if let Some(n) = log_age.into_iter().chain(history_age).reduce(f64::min) {
        doc.set("reason", s("stale"));
        doc.set(
            "detail",
            Value::String(format!(
                "PAIR's newest write is {:.0} s old; state unknown, not down",
                n.trunc()
            )),
        );
    } else {
        doc.set("reason", s("no-evidence"));
        doc.set(
            "detail",
            s("No readable PAIR log entry or workload history; state unknown"),
        );
    }
}

// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
pub fn read_pair_status(
    root: Option<&Path>,
    now: Option<f64>,
    readings: Option<&Readings>,
) -> Result<Value> {
    let now = now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_secs_f64()
    });
    let owned;
    let readings = match readings {
        Some(r) => r,
        None => {
            owned = read_pair_files(root)?;
            &owned
        }
    };
    let mut doc = initial_status();
    if readings.status != "ok" {
        return Ok(unavailable(doc, readings.status));
    }
    doc.set("installed", Bool(true));
    let raw = &readings.files;
    let mut files = Object(vec![]);
    for rel in ALLOWED {
        let f = raw.get(rel).ok_or_else(|| Error {
            code: "KEYERROR",
            message: format!("'{rel}'"),
        })?;
        files.set(rel, s(f.status));
    }
    let mut parse = |rel: &str| {
        let result = parse_json(raw[rel].data.as_deref());
        if raw[rel].status == "ok" && result == Null {
            files.set(rel, s("invalid"))
        }
        result
    };
    let settings = parse(SETTINGS);
    let admission = parse(ADMISSION);
    let (members, mut names, members_status) = members(&parse(MEMBERS));
    let workload = workloads(&parse(WORKLOADS), &names, now)?;
    let count = if let Array(rows) = &members {
        num(rows.len())
    } else {
        if raw[MEMBERS].status == "ok" {
            files.set(MEMBERS, s(members_status))
        }
        Null
    };
    doc.set(
        "cluster",
        Value::object(vec![
            (
                "name",
                text(settings.get("cluster_friendly_name"), Pattern::Text)
                    .map_or(Null, Value::String),
            ),
            (
                "epoch",
                integer(admission.get("epoch"), 0, 1 << 31).map_or(Null, Value::integer),
            ),
            ("memberCount", count),
            ("members", members),
        ]),
    );
    let history_mtime = if workload == Null {
        if raw[WORKLOADS].status == "ok" {
            files.set(WORKLOADS, s("invalid"))
        }
        None
    } else {
        raw[WORKLOADS].mtime
    };
    doc.set("workloads", workload);
    doc.set("files", files);
    let log = &raw[LOG];
    let tail = tail(log.data.as_deref(), log.truncated, now);
    doc.set(
        "tail",
        Value::object(vec![
            ("bytes", num(log.data.as_ref().map_or(0, Vec::len))),
            ("lines", num(tail.lines)),
            ("skipped", num(tail.skipped)),
        ]),
    );
    doc.set(
        "evidence",
        Value::object(vec![
            ("logAgeSeconds", age(tail.newest, now)),
            ("historyAgeSeconds", age(history_mtime, now)),
        ]),
    );
    if let Array(rows) = tail.discovery {
        let mut nodes = Vec::new();
        for row in rows
            .iter()
            .take(MAX_NODES)
            .filter(|r| matches!(r, Object(_)))
        {
            nodes.push(node(row, now)?);
            if let (Some(Value::String(id)), Some(name)) =
                (row.get("hostUuid"), text(row.get("name"), Pattern::Text))
            {
                if !names.contains_key(id) {
                    names.set(id, Value::String(name))
                }
            }
        }
        doc.set("nodes", Array(nodes));
        doc.set("discoveryAgeSeconds", age(tail.discovery_at, now));
    }
    doc.set(
        "pairSays",
        Value::object(vec![
            ("note", s(NOTE)),
            ("engines", engine_reports(&tail.polls, &names, now)),
        ]),
    );
    freshness(
        &mut doc,
        raw_age(tail.newest, now),
        raw_age(history_mtime, now),
    );
    Ok(doc)
}

// pair_status.py: def source_row(status)
fn age_less(a: &Value, b: &Value) -> bool {
    let whole = |v: &Value| match v {
        Bool(value) => PyInt::from_i128(i128::from(*value)),
        _ => int(v),
    };
    match (a, b) {
        (Float(x), Float(y)) => x < y,
        (Float(x), _) if !x.is_finite() => *x == f64::NEG_INFINITY,
        (_, Float(y)) if !y.is_finite() => *y == f64::INFINITY,
        (Float(x), _) => PyInt::from_f64(x.floor()) < whole(b),
        (_, Float(y)) => whole(a) < PyInt::from_f64(y.ceil()),
        _ => whole(a) < whole(b),
    }
}

// pair_status.py: def source_row(status)
pub fn source_row(status: &Value) -> Result<Value> {
    let invalid = |value: &Value, attribute: &str| Error {
        code: "ATTRIBUTEERROR",
        message: format!(
            "'{}' object has no attribute '{attribute}'",
            type_name(value)
        ),
    };
    if !matches!(status, Object(_)) {
        return Err(invalid(status, "get"));
    }
    let up = get(status, "state") == &s("up");
    let mut minimum = None;
    if let Some(evidence) = status.get("evidence").filter(|v| v.truthy()) {
        let Object(items) = evidence else {
            return Err(invalid(evidence, "values"));
        };
        for (_, v) in items {
            if matches!(v, Bool(_) | Value::Integer(_) | Float(_))
                && minimum.is_none_or(|old| age_less(v, old))
            {
                minimum = Some(v);
            }
        }
    }
    Ok(Value::object(vec![
        ("id", s("nvidia-pair")),
        ("label", s("NVIDIA PAIR (read from its files)")),
        ("state", s(if up { "live" } else { "unavailable" })),
        ("ageSeconds", minimum.cloned().unwrap_or(Null)),
        (
            "detail",
            status
                .get("detail")
                .filter(|v| v.truthy())
                .cloned()
                .unwrap_or_else(|| s("NVIDIA PAIR state unknown")),
        ),
    ]))
}
