mod cli;
pub use cli::{main, main_with, Runtime};

use crate::eci_fast_check::values::{array, get, int, num, s};
use crate::fleet_state::{equal, text};
use crate::inference_stats::{record, type_name, StatsError};
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{number, py_unicode};
use crate::py_int::PyInt;
use crate::python_str::{fsencode_with_message, isspace, repr};
use crate::remote_machines::wall_time;
use crate::suite_lanes_frontier as frontier;
use crate::suite_lanes_local::{self, clean, collect_local_lanes_for, ProbeContext};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use Value::{Array, Bool, Float, Integer, Null, Object, String as Text};

pub const DEFAULT_ORDER: [&[&str]; 4] = [
    &["agiw-suite", "nisi", "jev"],
    &[
        "linux-5080",
        "mini-ollama",
        "mbp-muse",
        "winpc-gptoss",
        "macpro-router",
    ],
    &["codex-cli", "codex-free-pool", "gemini-neon"],
    &["mythos", "astra"],
];
pub const DEFAULT_TIERS: [&str; 4] = [
    "AGIW suite + Nisi + Jev",
    "Machine LLMs",
    "Codex / free pool / Gemini Neon",
    "Mythos / Astra (only if needed)",
];
const MAX_ROUTE_BYTES: u64 = 64 * 1024;
const MODULE_FRAMES: usize = 1;
const MAIN_FRAMES: usize = MODULE_FRAMES + 1;
const TIMEOUT: Duration = Duration::from_millis(2500);
const TOOL_TIMEOUT_LANES: &[(&str, &str, usize, &str)] = &[
    ("nisi", "tool", 0, "Nisi"),
    ("jev", "tool", 0, "Jev"),
    ("claude-code", "agent", 2, "Claude Code"),
    ("agiw-suite", "tool", 0, "AGIW Suite"),
];
const FRONTIER_TIMEOUT_LANES: &[(&str, &str, usize, &str)] = &[
    ("codex-cli", "frontier", 2, "Codex CLI"),
    ("codex-free-pool", "frontier", 2, "Codex Free Pool"),
    ("gemini-neon", "frontier", 2, "Gemini Neon"),
    ("mythos", "frontier", 3, "Mythos"),
    ("astra", "frontier", 3, "Astra"),
];

// suite_monitor.py: def suite_request_deadline_seconds()
pub(crate) fn suite_request_deadline() -> Duration {
    Duration::from_secs_f64(suite_lanes_local::TIMEOUT)
        + suite_lanes_local::PROBE_WAIT
        + TIMEOUT
        + Duration::from_secs(1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub class: &'static str,
    pub message: String,
}

impl Exception {
    // suite_monitor.py: def _collector_errors(lane_id, exc)
    pub fn code(&self) -> String {
        self.class.to_ascii_uppercase()
    }
}

pub type Outcome<T> = Result<T, Exception>;
pub type Collection = (Vec<Value>, Vec<Value>, Vec<Value>);
pub type Collector = Arc<dyn Fn(f64, &Value) -> Outcome<Collection> + Send + Sync>;

// suite_monitor.py: def _missing(now, config)
pub fn missing(_now: f64, _config: &Value) -> Outcome<Collection> {
    Ok((
        vec![],
        vec![],
        vec![error_row("frontier", "collector missing")],
    ))
}

// suite_monitor.py: def load_config()
fn config_path(home: &Path) -> PathBuf {
    std::env::var_os("AGIW_SUITE_CONFIG").map_or_else(
        || home.join(".config/agiw/suite-monitor.json"),
        PathBuf::from,
    )
}

// suite_monitor.py: def load_config()
pub fn load_config_at(path: &Path) -> Outcome<Value> {
    read_config(path, ProbeContext::DIRECT)
}

// suite_monitor.py: def load_config()
fn read_config(path: &Path, context: ProbeContext) -> Outcome<Value> {
    if let Ok(raw) = fs::read_to_string(path) {
        match json::decode_with_hooks(&raw, json::LOADS, context.json_frames()) {
            Ok(data @ Object(_)) => return Ok(data),
            Err(("RECURSIONERROR", message)) => {
                return Err(Exception {
                    class: "RecursionError",
                    message,
                })
            }
            _ => {}
        }
    }
    Ok(Object(Vec::new()))
}

// suite_monitor.py: def load_config()
fn home_dir() -> Outcome<PathBuf> {
    std::env::home_dir().ok_or_else(|| Exception {
        class: "RuntimeError",
        message: "Could not determine home directory.".into(),
    })
}

// suite_monitor.py: def load_config()
pub fn load_config() -> Outcome<Value> {
    load_config_at(&config_path(&home_dir()?))
}

// suite_monitor.py: def _iso(now)
fn invalid_offset(input: &str) -> Option<String> {
    const SECOND: i64 = 1_000_000;
    const DAY: i64 = 86400 * SECOND;
    let sign = input.rfind(['+', '-'])?;
    let hours = input.get(sign..sign + 3)?.parse::<i64>().ok()?;
    if hours.abs() < 23 {
        return None;
    }
    let mut without_hours = input.to_owned();
    without_hours.replace_range(sign + 1..sign + 3, "00");
    let (_, remainder) = crate::client_models::fromisoformat(&without_hours)?;
    let micros = hours * 3600 * SECOND + remainder?;
    if micros.abs() < DAY {
        return None;
    }
    let mut fields = format!("days={}", micros.div_euclid(DAY));
    let seconds = micros.rem_euclid(DAY) / SECOND;
    if seconds != 0 {
        fields += &format!(", seconds={seconds}");
    }
    let fraction = micros.rem_euclid(SECOND);
    if fraction != 0 {
        fields += &format!(", microseconds={fraction}");
    }
    Some(format!("offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24), not datetime.timedelta({fields})."))
}

// suite_monitor.py: def _iso(now)
fn invalid_stamp(input: &str) -> Exception {
    let reason = || -> Option<&str> {
        let extended = input.as_bytes().get(4) == Some(&b'-');
        let end = if extended { 10 } else { 8 };
        let date = input.get(..end)?;
        let stamp = date.replace('-', "");
        if stamp.len() != 8 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let time = &input[end..];
        if !time.is_empty() {
            let (_, clock) = json::text::split_first(time)?;
            let fields = clock.split(['+', '-', '.', ',']).next()?.replace(':', "");
            if !matches!(fields.len(), 2 | 4 | 6) || !fields.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            for (pair, (limit, message)) in fields.as_bytes().as_chunks::<2>().0.iter().zip([
                (24, "hour must be in 0..23"),
                (60, "minute must be in 0..59"),
                (60, "second must be in 0..59"),
            ]) {
                if (pair[0] - b'0') * 10 + (pair[1] - b'0') >= limit {
                    return Some(message);
                }
            }
        }
        if &stamp[..4] == "0000" {
            return Some("year 0 is out of range");
        }
        if !("01"..="12").contains(&&stamp[4..6]) {
            return Some("month must be in 1..12");
        }
        crate::client_models::fromisoformat(date)
            .is_none()
            .then_some("day is out of range for month")
    };
    Exception {
        class: "ValueError",
        message: invalid_offset(input)
            .or_else(|| reason().map(String::from))
            .unwrap_or_else(|| format!("Invalid isoformat string: {}", repr(input))),
    }
}

// suite_monitor.py: def _iso(now)
pub fn iso(now: &Value) -> Outcome<String> {
    let utc = match now {
        Text(value) => {
            let input = value
                .isoformat_text()
                .ok_or_else(|| Exception {
                    class: "ValueError",
                    message: format!("Invalid isoformat string: {}", repr(value)),
                })?
                .replace('Z', "+00:00");
            let (local, offset) =
                crate::client_models::fromisoformat(&input).ok_or_else(|| invalid_stamp(&input))?;
            let stamp = crate::civil_time::from_unix_seconds(
                (local - offset.unwrap_or(0)).div_euclid(1_000_000),
            );
            if !(1..=9999).contains(&stamp.year) {
                return Err(Exception {
                    class: "OverflowError",
                    message: "date value out of range".into(),
                });
            }
            stamp
        }
        _ => {
            let n = match now {
                Bool(b) => f64::from(*b),
                Integer(digits) => {
                    crate::python_sum::integer_float(digits).map_err(|e| Exception {
                        class: "OverflowError",
                        message: e.message.into(),
                    })?
                }
                Float(n) => *n,
                _ => {
                    return Err(Exception {
                        class: "TypeError",
                        message: format!(
                            "float() argument must be a string or a real number, not '{}'",
                            crate::inference_stats::type_name(now)
                        ),
                    })
                }
            };
            let (stamp, _) =
                crate::machine_state::utc_parts(&Float(n)).map_err(|code| match code {
                    "VALUEERROR" => Exception {
                        class: "ValueError",
                        message: "Invalid value NaN (not a number)".into(),
                    },
                    "OSERROR" => Exception {
                        class: "OSError",
                        message: {
                            let code = if cfg!(target_os = "macos") { 84 } else { 75 };
                            format!("[Errno {code}] {}", agiw_posix_sys::strerror(code))
                        },
                    },
                    _ => Exception {
                        class: "OverflowError",
                        message: "timestamp out of range for platform time_t".into(),
                    },
                })?;
            if !(1..=9999).contains(&stamp.year) {
                return Err(Exception {
                    class: "ValueError",
                    message: format!("year {} is out of range", stamp.year),
                });
            }
            stamp
        }
    };
    Ok(utc.iso())
}

// suite_monitor.py: def _redact(value)
pub fn redact(value: &Value) -> Outcome<Value> {
    redact_in(value.clone(), MODULE_FRAMES)
}

// suite_monitor.py: def _redact(value)
fn check_frames(frames: usize) -> Outcome<()> {
    if frames > 1000 {
        return Err(Exception {
            class: "RecursionError",
            message: "maximum recursion depth exceeded".into(),
        });
    }
    Ok(())
}

// suite_monitor.py: def _redact(value)
fn redact_in(mut value: Value, callers: usize) -> Outcome<Value> {
    let mut pending = vec![(&mut value, callers + 1)];
    while let Some((item, frames)) = pending.pop() {
        check_frames(frames)?;
        match item {
            Text(text) => {
                check_frames(frames + 1)?;
                *text = clean(text);
            }
            Array(items) => pending.extend(items.iter_mut().rev().map(|v| (v, frames + 1))),
            Object(pairs) => pending.extend(pairs.iter_mut().rev().map(|(_, v)| (v, frames + 1))),
            _ => {}
        }
    }
    Ok(value)
}

// suite_monitor.py: def _collector_errors(lane_id, exc)
fn error_row(id: &str, message: &str) -> Value {
    Value::object(vec![("lane", s(id)), ("error", s(message))])
}

// suite_monitor.py: def _collector_errors(lane_id, exc)
fn clean_message(message: &str, home: &Path) -> String {
    let redacted = home
        .to_str()
        .map_or_else(|| message.to_owned(), |prefix| message.replace(prefix, "~"));
    clean(&redacted).into_string().expect("UTF-8 message")
}

// suite_monitor.py: def _collector_errors(lane_id, exc)
pub fn collector_errors(id: &str, exception: &Exception, home: &Path) -> Value {
    let message = clean_message(&exception.message, home);
    error_row(id, &format!("{}: {message}", exception.class))
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn tier(id: &str) -> Option<usize> {
    if id == "claude-code" {
        Some(2)
    } else {
        DEFAULT_ORDER.iter().position(|group| group.contains(&id))
    }
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn tier_order(a: &Value, b: &Value) -> Ordering {
    if equal(a, b) {
        return Ordering::Equal;
    }
    match (a, b) {
        (Text(x), Text(y)) => x.cmp(y),
        (Array(x), Array(y)) => x
            .iter()
            .zip(y)
            .find(|(left, right)| !equal(left, right))
            .map_or_else(
                || x.len().cmp(&y.len()),
                |(left, right)| tier_order(left, right),
            ),
        (Integer(_), Integer(_)) => int(a).cmp(&int(b)),
        (Integer(_), Float(y)) if y.fract() == 0.0 => int(a).cmp(&PyInt::from_f64(*y)),
        (Float(x), Integer(_)) if x.fract() == 0.0 => PyInt::from_f64(*x).cmp(&int(b)),
        (Bool(_) | Integer(_) | Float(_), Bool(_) | Integer(_) | Float(_)) => {
            let numeric = |value: &Value| match value {
                Bool(flag) => f64::from(*flag),
                _ => number(Some(value)).expect("numeric tier"),
            };
            numeric(a)
                .partial_cmp(&numeric(b))
                .unwrap_or(Ordering::Equal)
        }
        _ => panic!(
            "TypeError: '<' not supported between instances of '{}' and '{}'",
            type_name(a),
            type_name(b)
        ),
    }
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn pipeline_order(pipeline: &Value) -> Vec<Value> {
    if let Array(order) = get(pipeline, "order") {
        if order
            .iter()
            .all(|group| matches!(group,Array(rows) if rows.iter().all(|id|matches!(id,Text(_)))))
        {
            return order.clone();
        }
    }
    DEFAULT_ORDER
        .iter()
        .map(|group| Array(group.iter().map(s).collect()))
        .collect()
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn tier_labels(pipeline: &Value) -> Value {
    let mut labels = match get(pipeline, "tier_labels") {
        Array(items) => items.clone(),
        _ => DEFAULT_TIERS.iter().map(s).collect(),
    };
    if let Some(Text(label)) = labels.get_mut(3) {
        let phrase = "(only if needed)";
        let mut output = Vec::new();
        {
            let mut rest = label.codepoints().peekable();
            let space = |&c: &u32| char::from_u32(c).is_some_and(isspace);
            while let Some(code) = rest.next() {
                if code == u32::from('(')
                    && rest
                        .clone()
                        .take(phrase.len() - 1)
                        .map(|code| match char::from_u32(code) {
                            Some('ı' | 'İ') => 'i',
                            Some(ch) => ch.to_ascii_lowercase(),
                            None => char::REPLACEMENT_CHARACTER,
                        })
                        .eq(phrase.chars().skip(1))
                {
                    while output.last().is_some_and(space) {
                        output.pop();
                    }
                    rest.nth(phrase.len() - 2);
                    while rest.next_if(space).is_some() {}
                } else {
                    output.push(code);
                }
            }
        }
        *label = output.into_iter().collect::<json::PyStr>().strip();
    }
    Array(labels)
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn path_value(value: &Value) -> Outcome<PathBuf> {
    let path = value.as_pystr().ok_or_else(||Exception{class:"TypeError",message:format!("argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",crate::inference_stats::type_name(value))})?;
    fsencode_with_message(path)
        .map(PathBuf::from)
        .map_err(|(_, message)| Exception {
            class: "UnicodeEncodeError",
            message,
        })
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn expanded(value: &Path, home: &Path) -> Outcome<PathBuf> {
    crate::eci_tuning::expand(value, Some(home)).map_err(|e| Exception {
        class: e.class,
        message: e.to_string(),
    })
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn route_path(config: &Value, home: &Path) -> Outcome<PathBuf> {
    let value = config
        .get("routes_ledger")
        .map(path_value)
        .transpose()?
        .unwrap_or_else(|| PathBuf::from("~/.local/state/agiw/lanes/routes.jsonl"));
    let path = expanded(&value, home)?;
    if path.is_absolute() {
        return Ok(path);
    }
    let base = config
        .get("home")
        .filter(|v| v.truthy())
        .map(path_value)
        .transpose()?
        .unwrap_or_else(|| home.to_owned());
    Ok(crate::bundle_nisi::pure_path(&base.join(path)))
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn route(raw: &[u8]) -> Option<Value> {
    let json::Parsed::Value(row) = json::loads(std::str::from_utf8(raw).ok()?, json::LOADS) else {
        return None;
    };
    let lane = text(get(&row, "lane"))?;
    let from = get(&row, "escalated_from");
    if !matches!(from, Null | Text(_)) {
        return None;
    }
    Some(Value::object(vec![
        ("at", s(get(&row, "at").as_pystr()?)),
        ("task", s(get(&row, "task").as_pystr()?)),
        ("lane", s(lane)),
        ("tier", num(tier(lane)?)),
        ("outcome", s(get(&row, "outcome").as_pystr()?)),
        ("escalated_from", from.clone()),
    ]))
}

type Receiver = mpsc::Receiver<Outcome<Collection>>;
struct CollectSlot {
    key: (PathBuf, usize),
    cancel: Arc<AtomicBool>,
}
static COLLECTING: Mutex<Vec<CollectSlot>> = Mutex::new(Vec::new());

struct Collecting((PathBuf, usize));

impl Drop for Collecting {
    // suite_monitor.py: def run_collector(index, collector)
    fn drop(&mut self) {
        COLLECTING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|slot| slot.key != self.0);
    }
}

fn cancel_collector(home: &Path, index: usize) {
    if let Some(slot) = COLLECTING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|slot| slot.key.0 == home && slot.key.1 == index)
    {
        slot.cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

// suite_monitor.py: def run_collector(index, collector)
fn run_collector(
    home: &Path,
    index: usize,
    collector: Collector,
    now: f64,
    config: Arc<Value>,
) -> Outcome<Option<Receiver>> {
    let key = (home.to_owned(), index);
    let mut active = COLLECTING.lock().unwrap_or_else(|e| e.into_inner());
    if active.iter().any(|slot| slot.key == key) {
        return Ok(None);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    active.push(CollectSlot {
        key: key.clone(),
        cancel: cancel.clone(),
    });
    drop(active);
    let slot = Collecting(key);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("suite-lane-{index}"))
        .spawn(move || {
            frontier::install_collect_cancel(cancel);
            let result = collector(now, &config);
            frontier::clear_collect_cancel();
            drop(slot);
            let _ = tx.send(result);
        })
        .map_err(|_| Exception {
            class: "RuntimeError",
            message: "can't start new thread".into(),
        })?;
    Ok(Some(rx))
}

// suite_monitor.py: def collect_suite(now=None, config=None)
pub fn collect_suite_with(
    now: f64,
    config: &Value,
    home: &Path,
    local: impl FnOnce(&str, &Value) -> Result<Vec<Value>, crate::inference_collect::ProbeError>,
    collectors: [Collector; 2],
    timeout: Duration,
) -> Outcome<Value> {
    collect_with_frames(now, config, home, local, collectors, timeout, MODULE_FRAMES)
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn collect_with_frames(
    now: f64,
    config: &Value,
    home: &Path,
    local: impl FnOnce(&str, &Value) -> Result<Vec<Value>, crate::inference_collect::ProbeError>,
    collectors: [Collector; 2],
    timeout: Duration,
    callers: usize,
) -> Outcome<Value> {
    let generated = iso(&Float(now))?;
    let empty = Object(vec![]);
    let local_config = if matches!(config, Object(_)) {
        config
    } else {
        &empty
    };
    let mut lanes = local(&generated, local_config).map_err(|e| Exception {
        class: match e.code {
            "TYPEERROR" => "TypeError",
            "INVALIDURL" => "InvalidURL",
            "BADSTATUSLINE" => "BadStatusLine",
            "UNKNOWNPROTOCOL" => "UnknownProtocol",
            "INCOMPLETEREAD" => "IncompleteRead",
            "LINETOOLONG" => "LineTooLong",
            "OVERFLOWERROR" => "OverflowError",
            "RUNTIMEERROR" => "RuntimeError",
            "RECURSIONERROR" => "RecursionError",
            other => other,
        },
        message: e
            .message
            .into_string()
            .expect("local probe messages are UTF-8"),
    })?;
    let shared = Arc::new(local_config.clone());
    let receivers: Vec<_> = collectors
        .into_iter()
        .enumerate()
        .map(|(i, collector)| run_collector(home, i, collector, now, shared.clone()))
        .collect::<Outcome<_>>()?;
    let deadline = Instant::now() + timeout;
    let mut errors = Vec::new();
    let mut routes = Vec::new();
    let groups = [
        ("claude-code", TOOL_TIMEOUT_LANES),
        ("frontier", FRONTIER_TIMEOUT_LANES),
    ];
    for ((id, group), rx) in groups.into_iter().zip(receivers) {
        let result = match rx {
            Some(rx) => rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            // A previous collection still holds this group's worker slot.
            None => Err(mpsc::RecvTimeoutError::Timeout),
        };
        match result {
            Ok(Ok((extra, paths, failures))) => {
                lanes.extend(extra);
                routes.extend(paths);
                errors.extend(failures);
            }
            Ok(Err(e)) => errors.push(collector_errors(id, &e, home)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancel_collector(home, if id == "claude-code" { 0 } else { 1 });
                const REASON: &str = "collector timed out";
                errors.push(error_row(id, REASON));
                let reason = PyStr::from(REASON);
                for &(lane, kind, tier, label) in group {
                    lanes.push(frontier::lane(
                        lane,
                        kind,
                        tier,
                        label,
                        "unknown",
                        Some(&reason),
                    ));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Exception {
                    class: "RuntimeError",
                    message: "collector failed".into(),
                });
            }
        }
    }
    if !matches!(config, Object(_)) {
        return Err(Exception {
            class: "AttributeError",
            message: format!(
                "'{}' object has no attribute 'get'",
                crate::inference_stats::type_name(config)
            ),
        });
    }
    let config_pipeline = get(config, "pipeline");
    let order = pipeline_order(config_pipeline);
    let positions: HashMap<_, _> = order
        .iter()
        .flat_map(array)
        .filter_map(Value::as_pystr)
        .enumerate()
        .map(|(i, id)| (id, i))
        .collect();
    for lane in &mut lanes {
        let value = text(get(lane, "id"))
            .and_then(tier)
            .map(num)
            .or_else(|| lane.get("tier").cloned())
            .unwrap_or_else(|| num(99));
        lane.set("tier", value);
    }
    lanes.sort_by(|a, b| {
        let pos = |lane: &Value| {
            get(lane, "id")
                .as_pystr()
                .and_then(|id| positions.get(id))
                .copied()
                .unwrap_or(999)
        };
        tier_order(get(a, "tier"), get(b, "tier")).then_with(|| pos(a).cmp(&pos(b)))
    });
    let ledger = match route_path(config, home) {
        Ok(path) => File::open(path).ok(),
        Err(e) if e.class == "UnicodeEncodeError" => {
            errors.push(error_row(
                "routes",
                "UnicodeEncodeError: cannot encode route ledger path",
            ));
            None
        }
        Err(e) => return Err(e),
    };
    let empty = json::PyStr::new();
    routes.sort_by(|a, b| {
        get(b, "at")
            .as_pystr()
            .unwrap_or(&empty)
            .cmp(get(a, "at").as_pystr().unwrap_or(&empty))
    });
    routes.truncate(50);
    if let Some(file) = ledger {
        let mut stream = BufReader::new(file);
        let mut raw = Vec::new();
        let mut invalid = 0;
        loop {
            raw.clear();
            let mut line = stream.by_ref().take(MAX_ROUTE_BYTES + 1);
            let Ok(1..) = line.read_until(b'\n', &mut raw) else {
                break;
            };
            if raw.len() as u64 > MAX_ROUTE_BYTES && !raw.ends_with(b"\n") {
                invalid += 1;
                if stream.skip_until(b'\n').is_err() {
                    break;
                }
                continue;
            }
            let Some(row) = route(&raw) else {
                invalid += 1;
                continue;
            };
            // Insert after ties to preserve ledger order.
            let at = get(&row, "at").as_pystr().unwrap_or(&empty);
            let index = routes.partition_point(|r| get(r, "at").as_pystr().unwrap_or(&empty) >= at);
            if index < 50 {
                routes.insert(index, row);
                routes.truncate(50);
            }
        }
        if invalid > 0 {
            let mut error = error_row("routes", "ValueError: invalid route row");
            if invalid > 1 {
                error.set("count", num(invalid));
            }
            errors.push(error);
        }
    }
    let pipeline = Value::object(vec![
        ("order", Array(order)),
        ("tier_labels", tier_labels(config_pipeline)),
        ("routes", Array(routes)),
    ]);
    let data = Value::object(vec![
        ("schema", s("agiw-suite-monitor/1")),
        ("generated_at", Value::string(generated)),
        ("lanes", Array(lanes)),
        ("pipeline", pipeline),
        ("errors", Array(errors)),
    ]);
    redact_in(data, callers + 1)
}

// suite_monitor.py: def collect_suite(now=None, config=None)
pub fn collect_suite(root: &Path, now: Option<f64>, config: Option<&Value>) -> Outcome<Value> {
    collect_suite_in(root, now, config, ProbeContext::DIRECT, MODULE_FRAMES)
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn collect_suite_in(
    root: &Path,
    now: Option<f64>,
    config: Option<&Value>,
    router: ProbeContext,
    callers: usize,
) -> Outcome<Value> {
    let home = home_dir()?;
    let root = root.to_path_buf();
    let loaded;
    let config = match config {
        Some(value) => value,
        None => {
            loaded = read_config(&config_path(&home), router)?;
            &loaded
        }
    };
    collect_with_frames(
        now.unwrap_or_else(wall_time),
        config,
        &home,
        |now, config| collect_local_lanes_for(now, config, router),
        [
            Arc::new(move |now, cfg| Ok(frontier::collect_tool_lanes(&root, now, cfg))),
            Arc::new(|now, cfg| {
                frontier::collect_frontier_lanes(now, cfg).map_err(|(class, message)| Exception {
                    class: match class {
                        "TYPEERROR" => "TypeError",
                        other => other,
                    },
                    message,
                })
            }),
        ],
        TIMEOUT,
        callers,
    )
}

#[derive(Default)]
pub struct Cache(Arc<Mutex<CacheState>>);

#[derive(Default)]
struct CacheState {
    cached: Option<(PathBuf, Instant, Arc<Value>)>,
    collecting: HashMap<PathBuf, Arc<Flight>>,
}

// Waiters keep their own collection's result even if a retry has already begun.
#[derive(Default)]
struct Flight {
    ready: Condvar,
    result: OnceLock<Outcome<Arc<Value>>>,
}

struct CacheWorker {
    cache: Arc<Mutex<CacheState>>,
    root: PathBuf,
    result: Option<Outcome<(Instant, Value)>>,
}

fn collector_failed() -> Exception {
    Exception {
        class: "OSError",
        message: "collector failed".into(),
    }
}

impl Drop for CacheWorker {
    // Publish on normal return, spawn failure and unwinding. Only this worker
    // can clear its flight, even after the last HTTP waiter times out.
    fn drop(&mut self) {
        let mut state = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let flight = state
            .collecting
            .remove(&self.root)
            .expect("active collection");
        let result = self
            .result
            .take()
            .unwrap_or_else(|| Err(collector_failed()));
        let _ = flight.result.set(result.map(|(at, value)| {
            let value = Arc::new(value);
            state.cached = Some((self.root.clone(), at, value.clone()));
            value
        }));
        flight.ready.notify_all();
    }
}

impl Cache {
    // suite_monitor.py: def cached_suite()
    pub fn cached_suite(
        &self,
        root: &Path,
        clock: impl FnMut() -> Instant + Send + 'static,
        collect: impl FnOnce() -> Outcome<Value> + Send + 'static,
    ) -> Outcome<Value> {
        self.cached_suite_with_wait_clock(root, clock, collect, Instant::now)
    }

    // The caller's wait clock is independent of the worker's cache timestamps.
    pub fn cached_suite_with_wait_clock(
        &self,
        root: &Path,
        clock: impl FnMut() -> Instant + Send + 'static,
        collect: impl FnOnce() -> Outcome<Value> + Send + 'static,
        wait_clock: impl FnMut() -> Instant,
    ) -> Outcome<Value> {
        self.cached_with_frames(root, clock, collect, MODULE_FRAMES + 1, wait_clock)
    }

    // suite_monitor.py: def cached_suite()
    fn cached_with_frames(
        &self,
        root: &Path,
        mut clock: impl FnMut() -> Instant + Send + 'static,
        collect: impl FnOnce() -> Outcome<Value> + Send + 'static,
        frames: usize,
        mut wait_clock: impl FnMut() -> Instant,
    ) -> Outcome<Value> {
        // Reserve half a second for the HTTP reply, independently for each caller.
        let deadline = wait_clock() + suite_request_deadline() - Duration::from_millis(500);
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = clock();
        if let Some((cached_root, at, value)) = &state.cached {
            if cached_root == root && now.duration_since(*at) < Duration::from_secs(2) {
                let value = value.clone();
                drop(state);
                return copy_cached(&value, frames, deadline, wait_clock);
            }
        }
        let flight = if let Some(active) = state.collecting.get(root) {
            active.clone()
        } else {
            let flight = Arc::new(Flight::default());
            state.collecting.insert(root.to_owned(), flight.clone());
            drop(state);
            let worker = CacheWorker {
                cache: self.0.clone(),
                root: root.to_owned(),
                result: None,
            };
            std::thread::Builder::new()
                .name("suite-cache".into())
                .spawn(move || {
                    let mut worker = worker;
                    worker.result = Some(collect().map(|value| (clock(), value)));
                })
                .map_err(|_| collector_failed())?;
            state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            flight
        };
        let (state, _) = flight
            .ready
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(wait_clock()),
                |_| flight.result.get().is_none(),
            )
            .unwrap_or_else(PoisonError::into_inner);
        // The worker may have published while the waiter reacquired the lock.
        if wait_clock() >= deadline {
            return Err(collector_failed());
        }
        let result = flight.result.get().ok_or_else(collector_failed)?;
        drop(state);
        let value = result.as_ref().map_err(Clone::clone)?;
        copy_cached(value, frames, deadline, wait_clock)
    }
}

// suite_monitor.py: def cached_suite() using copy.deepcopy
fn copy_cached(
    value: &Value,
    callers: usize,
    deadline: Instant,
    mut wait_clock: impl FnMut() -> Instant,
) -> Outcome<Value> {
    const DEEPCOPY_FRAMES: usize = 2;
    let mut pending = vec![(value, callers)];
    while let Some((item, frames)) = pending.pop() {
        let frames = frames + DEEPCOPY_FRAMES;
        check_frames(frames)?;
        match item {
            Array(items) => pending.extend(items.iter().map(|v| (v, frames))),
            Object(pairs) => pending.extend(pairs.iter().map(|(_, v)| (v, frames))),
            _ => {}
        }
    }
    let result = value.clone();
    if wait_clock() >= deadline {
        return Err(collector_failed());
    }
    Ok(result)
}

// suite_monitor.py: def cached_suite()
pub fn cached_suite(root: &Path) -> Outcome<Value> {
    cached_suite_for(root, ProbeContext::DIRECT, ProbeContext::DIRECT)
}

// suite_monitor.py: def cached_suite()
pub fn cached_suite_in(root: &Path, router: ProbeContext) -> Outcome<Value> {
    cached_suite_for(root, router, ProbeContext::suite_handler())
}

// Only the deepcopy runs on the caller's stack. Collection runs under
// Thread._bootstrap, _bootstrap_inner, run and _collect_cached in Python.
fn cached_suite_for(root: &Path, router: ProbeContext, caller: ProbeContext) -> Outcome<Value> {
    static CACHE: LazyLock<Cache> = LazyLock::new(Cache::default);
    const WORKER_FRAMES: usize = 4;
    const HANDLER_FRAMES: usize = 11;
    let callers = if caller == ProbeContext::DIRECT {
        MODULE_FRAMES
    } else {
        HANDLER_FRAMES
    };
    let frames = callers + 1;
    let owned_root = root.to_owned();
    CACHE.cached_with_frames(
        root,
        Instant::now,
        move || collect_suite_in(&owned_root, None, None, router, WORKER_FRAMES),
        frames,
        Instant::now,
    )
}

// suite_monitor.py: def _human_duration(seconds)
pub fn human_duration(seconds: i128) -> String {
    exact_duration(PyInt::from_i128(seconds))
}

// suite_monitor.py: def _human_duration(seconds)
fn exact_duration(seconds: PyInt) -> String {
    if seconds < PyInt::from_i128(60) {
        return format!("{}s", seconds.lexeme());
    }
    let (days, remainder) = seconds.divmod(&PyInt::from_i128(86400));
    let rem = remainder.lexeme().parse::<u32>().expect("seconds in a day");
    if !days.is_zero() {
        format!("{}d {}h", days.lexeme(), rem / 3600)
    } else if rem < 3600 {
        format!("{}m", rem / 60)
    } else {
        format!("{}h {}m", rem / 3600, rem % 3600 / 60)
    }
}

// suite_monitor.py: def _format_retry(rate)
pub fn format_retry(rate: &Value, now: f64) -> Outcome<String> {
    if let Err(StatsError::AttributeError(message)) = record(rate) {
        panic!("AttributeError: {message}");
    }
    if get(rate, "limited") == &Bool(true) {
        let retry = get(rate, "retry_after_s");
        let seconds = match retry {
            Integer(_) => Some(int(retry)),
            Bool(b) => Some(PyInt::from_i128(i128::from(*b))),
            Float(n) if n.is_finite() => Some(PyInt::from_f64(*n)),
            Float(n) => {
                return Err(if n.is_nan() {
                    Exception {
                        class: "ValueError",
                        message: "cannot convert float NaN to integer".into(),
                    }
                } else {
                    Exception {
                        class: "OverflowError",
                        message: "cannot convert float infinity to integer".into(),
                    }
                });
            }
            _ => None,
        };
        if let Some(seconds) = seconds {
            let duration = exact_duration(seconds.max(PyInt::from_i128(0)));
            return Ok(format!("429 retry {duration}"));
        }
        return Ok("429".into());
    }
    let percent = get(rate, "used_percent");
    let used = match percent {
        Bool(b) => f64::from(*b),
        Float(_) => number(Some(percent)).expect("numeric percentage"),
        Integer(digits) => crate::python_sum::integer_float(digits).map_err(|e| Exception {
            class: "OverflowError",
            message: e.message.into(),
        })?,
        _ => return Ok("?".into()),
    };
    let mut label = format!("ok {}%", crate::agiw_status::general(used));
    let reset = get(rate, "resets_at");
    if reset.truthy() {
        let reset =
            crate::python_datetime::fromisoformat(&iso(reset)?).expect("UTC stamp") / 1_000_000;
        let hours = ((reset as f64 - now).max(0.0) as u64) / 3600;
        if hours >= 24 {
            label += &format!(" (resets {}d {}h)", hours / 24, hours % 24);
        } else {
            label += &format!(" (resets {hours}h)");
        }
    }
    Ok(label)
}

// suite_monitor.py: def _table(data)
pub fn table(data: &Value, now: f64) -> Outcome<PyStr> {
    let mut out=PyStr::from("TIER  LANE             STATE         MODEL                  TOK/S  SLOTS  RATE LIMIT  REASON\n");
    for lane in array(get(data, "lanes")) {
        let metrics = get(lane, "metrics");
        let slots = match (get(metrics, "slots_busy"), get(metrics, "slots_total")) {
            (Null, _) | (_, Null) => "?".into(),
            (busy, total) => py_unicode(Some(busy)) + "/" + &py_unicode(Some(total)),
        };
        let mut rate = lane
            .get("rate_limit")
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or_else(|| Object(vec![]));
        rate.set(
            "used_percent",
            get(get(lane, "usage"), "used_percent").clone(),
        );
        let tok_s = match get(metrics, "tok_s") {
            Null => "?".into(),
            n => py_unicode(Some(n)),
        };
        let field = |name, default: &str| {
            lane.get(name)
                .map_or_else(|| default.into(), |v| py_unicode(Some(v)))
        };
        let label = |name| {
            lane.get(name)
                .filter(|v| v.truthy())
                .map_or_else(|| "?".into(), |v| py_unicode(Some(v)))
        };
        for (value, width) in [
            (field("tier", "?"), 5usize),
            (field("id", "?"), 16),
            (field("state", "unknown"), 13),
            (label("model"), 22),
            (tok_s, 6),
            (slots, 6),
            (format_retry(&rate, now)?.into(), 11),
        ] {
            out.append(&value);
            out.push_str(&" ".repeat(width.saturating_sub(value.len()) + 1));
        }
        out.append(&label("reason"));
        out.push('\n');
    }
    Ok(out)
}
