use crate::civil_time::from_unix_seconds;
use crate::client_models::fromisoformat;
use crate::eci_fast_check::values::{get, num, s};
use crate::inference_stats::type_name;
use crate::json::{self, Parsed, PyStr, Value};
use crate::mem_guard_common::{filename, number, os_error, py_str, py_unicode};
use crate::python_str::{float_from_str, fsdecode, fsencode, fsencode_with_message};
use crate::suite_lanes_local::{empty_metrics, empty_rate, redact};
use crate::{free_pool_lane, json_bytes, posix_path};
use std::cmp::Reverse;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use Value::{Array, Bool, Float, Null, Object, String as Text};

const TAIL: u64 = 256 * 1024;
const SECOND: i64 = 1_000_000;
const DAY: i64 = 86400 * SECOND;
type Collection = (Vec<Value>, Vec<Value>, Vec<Value>);
type Failure = (&'static str, String);

// suite_lanes_frontier.py: def _home(config)
pub fn home(config: &Value) -> PyStr {
    get(config, "home")
        .as_pystr()
        .filter(|name| !name.is_empty())
        .map_or_else(
            || fsdecode(std::env::home_dir().expect("home directory").as_os_str()),
            posix_path::pure_text,
        )
}

// suite_lanes_frontier.py: def _home(config)
fn path_type(value: &Value) -> Failure {
    let kind = type_name(value);
    ("TypeError",format!("argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{kind}'"))
}

// suite_lanes_frontier.py: def _path(config, key, default)
fn check_path(config: &Value, key: &str) -> Result<(), Failure> {
    let supplied = key.split('.').fold(config, get);
    if let Text(name) = supplied {
        if name.codepoints().any(|code| code == 0) && matches!(key, "codex_dir" | "claude_projects")
        {
            return Err((
                "ValueError",
                "scandir: embedded null character in path".to_owned(),
            ));
        }
        if name.starts_with("/") || name.starts_with("~") {
            return Ok(());
        }
    }
    let base = get(config, "home");
    if base.truthy() && !matches!(base, Text(_)) {
        return Err(path_type(base));
    }
    Ok(())
}

// suite_lanes_frontier.py: def _path(config, key, default)
pub fn path(config: &Value, key: &str, default: &str) -> PyStr {
    let supplied = key.split('.').fold(config, get);
    let mut value = supplied
        .as_pystr()
        .map_or_else(|| posix_path::pure(default).into(), posix_path::pure_text);
    if value.starts_with("~") {
        let first = value.split('/').next().expect("path component");
        if let Some(head) = first.as_str() {
            let expanded = posix_path::try_expanduser_with(head, None, |user| match user {
                None => std::env::home_dir().map(PathBuf::into_os_string),
                Some(_) => agiw_posix_sys::passwd_home(user),
            })
            .unwrap_or_else(|_| first.clone());
            value = posix_path::pure_text(&(expanded + &value.slice(first.len(), value.len())));
        }
    }
    if value.starts_with("/") {
        return value;
    }
    let mut base = home(config);
    if !base.ends_with("/") {
        base.push('/');
    }
    posix_path::pure_text(&(base + &value))
}

// suite_lanes_frontier.py: def _path(config, key, default)
fn existing(name: &PyStr) -> Option<PathBuf> {
    fsencode(name)
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.exists())
}

// suite_lanes_frontier.py: def _safe(value, limit=160)
pub fn safe(value: &Value, limit: usize) -> Value {
    let Text(raw) = value else {
        return Null;
    };
    let mut out = PyStr::new();
    let mut run = false;
    for code in json::text::codepoints(&redact(raw, true)) {
        if matches!(code, 9 | 10 | 13) {
            if !run {
                out.push(' ');
            }
            run = true;
        } else {
            out.push_codepoint(code);
            run = false;
        }
    }
    let text = json::text::take(&out.strip(), limit);
    if text.is_empty() {
        Null
    } else {
        Text(text)
    }
}

// suite_lanes_frontier.py: def _safe(value, limit=160)
fn label(value: &Value, fallback: &str) -> Value {
    match safe(value, 160) {
        Null => s(fallback),
        text => text,
    }
}

// suite_lanes_frontier.py: def _iso(value)
fn utc_micros(micros: i128) -> Result<i64, Failure> {
    if (-62135596800000000..253402300800000000).contains(&micros) {
        Ok(micros as i64)
    } else {
        Err(("OverflowError", "date value out of range".into()))
    }
}

// suite_lanes_frontier.py: def _iso(value)
fn checked_iso(value: &Value) -> Result<Option<i64>, Failure> {
    if let Text(text) = value {
        return text
            .isoformat_text()
            .and_then(|raw| fromisoformat(&raw.replace('Z', "+00:00")))
            .map(|(local, offset)| utc_micros(i128::from(local - offset.unwrap_or(0))))
            .transpose();
    }
    let Some(seconds) =
        number(Some(value)).filter(|n| (-62135596801.0..253402300800.0).contains(n))
    else {
        return Ok(None);
    };
    let micros =
        seconds as i64 * SECOND + (seconds.fract() * SECOND as f64).round_ties_even() as i64;
    Ok(utc_micros(micros.into()).ok())
}

// suite_lanes_frontier.py: def _iso(value)
fn row_time(row: &Value, fields: &[&str]) -> Result<Option<i64>, Failure> {
    let mut value = &Null;
    for field in fields {
        value = get(row, field);
        if value.truthy() {
            break;
        }
    }
    checked_iso(value)
}

// suite_lanes_frontier.py: def _iso(value)
pub fn iso(value: &Value) -> Option<i64> {
    checked_iso(value).ok().flatten()
}

// suite_lanes_frontier.py: def _stamp(value)
pub fn stamp(value: Option<i64>) -> Value {
    let Some(value) = value else {
        return Null;
    };
    let mut output = from_unix_seconds(value.div_euclid(SECOND)).iso();
    let fraction = value.rem_euclid(SECOND);
    if fraction != 0 {
        output.insert_str(output.len() - 1, &format!(".{fraction:06}"));
    }
    Value::string(output)
}

// suite_lanes_frontier.py: def _lane(lane_id, kind, tier, label, state="unknown", reason=None, observed=None, metrics=None, rate=None, usage=None, recent=None, machine="hosted")
pub fn lane(
    id: &str,
    kind: &str,
    tier: usize,
    label: &str,
    state: &str,
    reason: Option<&PyStr>,
) -> Value {
    Value::object(vec![
        ("id", s(id)),
        ("kind", s(kind)),
        ("tier", num(tier)),
        ("label", s(label)),
        ("machine", s("hosted")),
        ("model", Null),
        ("state", s(state)),
        (
            "reason",
            reason.map_or(Null, |text| safe(&Text(text.clone()), 160)),
        ),
        ("observed_at", Null),
        ("age_s", Null),
        ("metrics", empty_metrics()),
        ("rate_limit", empty_rate()),
        ("usage", Null),
        ("recent", Array(vec![])),
    ])
}

// suite_lanes_frontier.py: def _files(path, pattern="*")
fn modified(metadata: &fs::Metadata) -> f64 {
    metadata.mtime() as f64 + metadata.mtime_nsec() as f64 * 1e-9
}

// suite_lanes_frontier.py: def _files(path, pattern="*")
pub fn files(path: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut pending = vec![path.to_owned()];
    let mut entries = Vec::new();
    let recursive = pattern.starts_with("**/");
    let suffix = pattern
        .strip_prefix("**/")
        .unwrap_or(pattern)
        .trim_start_matches('*');
    while let Some(directory) = pending.pop() {
        let Ok(children) = fs::read_dir(directory) else {
            continue;
        };
        let mut directories = Vec::new();
        for child in children.flatten() {
            if recursive && child.file_type().is_ok_and(|kind| kind.is_dir()) {
                directories.push(child.path());
            }
            if child
                .file_name()
                .as_encoded_bytes()
                .ends_with(suffix.as_bytes())
            {
                let Ok(metadata) = child.path().metadata() else {
                    return vec![];
                };
                entries.push((modified(&metadata), child.path()));
            }
        }
        pending.extend(directories.into_iter().rev());
    }
    entries.sort_by(|a, b| b.0.total_cmp(&a.0));
    entries.into_iter().map(|(_, p)| p).collect()
}

// suite_lanes_frontier.py: def _read_tail(path)
pub fn read_tail(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let size = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
    let mut result = Vec::new();
    file.take(TAIL).read_to_end(&mut result)?;
    Ok(result)
}

// suite_lanes_frontier.py: def _records(path)
fn rows(
    path: &Path,
    mut errors: Option<&mut Vec<Value>>,
    ledger: bool,
) -> Result<Vec<Value>, Failure> {
    let Ok(bytes) = read_tail(path) else {
        return Ok(vec![]);
    };
    let mut rest = bytes.as_slice();
    let mut result = Vec::new();
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&b| matches!(b, b'\r' | b'\n'))
            .unwrap_or(rest.len());
        let (line, tail) = rest.split_at(end);
        rest = tail
            .strip_prefix(b"\r\n")
            .or_else(|| tail.get(1..))
            .unwrap_or_default();
        if let Parsed::Value(row @ Object(_)) = json_bytes::loads(line, json::LOADS) {
            if !ledger || checked_iso(get(&row, "at"))?.is_some() {
                result.push(row);
                continue;
            }
        }
        if let Some(list) = errors.as_deref_mut() {
            list.push(Value::object(vec![
                ("lane", s("ledger")),
                ("error", s("ValueError: invalid ledger row")),
            ]));
        }
    }
    Ok(result)
}

// suite_lanes_frontier.py: def _records(path)
pub fn records(path: &Path) -> Vec<Value> {
    rows(path, None, false).unwrap_or_default()
}

// suite_lanes_frontier.py: def _event_type(obj)
fn first<'a>(obj: &'a Value, fields: &[&str]) -> &'a Value {
    fields
        .iter()
        .map(|name| get(obj, name))
        .find(|v| v.truthy())
        .unwrap_or(&Null)
}

// suite_lanes_frontier.py: def _event_type(obj)
pub fn event_type(obj: &Value) -> PyStr {
    let name = first(obj, &["type", "event", "kind"]);
    if name == &Null {
        PyStr::new()
    } else {
        py_unicode(Some(name)).to_lowercase()
    }
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn recent(at: Value, task: Value, outcome: Value, duration: Value) -> Value {
    Value::object(vec![
        ("at", at),
        ("task", task),
        ("outcome", outcome),
        ("duration_s", duration),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn route(at: Value, task: Value, lane: Value, tier: usize, outcome: Value) -> Value {
    Value::object(vec![
        ("at", at),
        ("task", task),
        ("lane", lane),
        ("tier", num(tier)),
        ("outcome", outcome),
        ("escalated_from", Null),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn sort_recent(rows: &mut Vec<Value>, size: usize) {
    rows.sort_by_cached_key(|row| Reverse(py_str(row.get("at"))));
    rows.truncate(size);
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn is_429(value: &Value) -> bool {
    number(Some(value)) == Some(429.)
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Bool(flag) => Some(u8::from(*flag) as f64),
        _ => number(Some(value)),
    }
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn error(lane: &str, class: &str, message: &str) -> Value {
    let class = if class == "UNICODEENCODEERROR" {
        "UnicodeEncodeError"
    } else {
        class
    };
    let message = std::env::home_dir()
        .as_deref()
        .and_then(Path::to_str)
        .map_or_else(|| message.to_string(), |p| message.replace(p, "~"));
    Value::object(vec![
        ("lane", s(lane)),
        (
            "error",
            label(&Value::string(format!("{class}: {message}")), class),
        ),
    ])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn reset_at(at: i64, seconds: i64) -> Result<i64, Failure> {
    let days = seconds / 86_400;
    if days > i64::from(i32::MAX) {
        return Err((
            "OverflowError",
            "Python int too large to convert to C int".into(),
        ));
    }
    if days > 999_999_999 {
        return Err((
            "OverflowError",
            format!("days={days}; must have magnitude <= 999999999"),
        ));
    }
    utc_micros(i128::from(at) + i128::from(seconds) * i128::from(SECOND))
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn usage_rate(latest: Option<(i64, Value)>, usage: &mut Value, now: i64) -> Result<Value, Failure> {
    let mut used = Null;
    let mut limited = Null;
    let mut retry = Null;
    let mut reset = None;
    let mut source = Null;
    if let Some((at, rl)) = latest {
        source = s("Codex session metadata");
        let primary = if matches!(get(&rl, "primary"), Object(_)) {
            get(&rl, "primary")
        } else {
            &rl
        };
        let secondary = get(&rl, "secondary");
        let mut seconds: Option<f64> = None;
        for (key, item) in [
            ("primary_used_percent", primary),
            ("secondary_used_percent", secondary),
        ] {
            let percent = get(item, "used_percent");
            if let Some(n) = numeric(percent) {
                usage.set(key, percent.clone());
                if numeric(&used).is_none_or(|last| n > last) {
                    used = percent.clone();
                }
            }
            if let Some(t) = checked_iso(get(item, "resets_at"))? {
                reset = Some(reset.map_or(t, |old: i64| old.min(t)));
            }
            let delay = get(item, "resets_in_seconds");
            if let Some(mut n) = numeric(delay) {
                if matches!(delay, Value::Integer(_)) {
                    n = n.clamp(f64::MIN, f64::MAX);
                }
                if seconds.is_none_or(|old| n < old) {
                    seconds = Some(n);
                }
            }
        }
        if let Some(t) = reset {
            retry = Value::integer(((t - now) / SECOND).max(0) as i128);
        } else if let Some(n) = seconds {
            if n.is_nan() {
                return Err(("ValueError", "cannot convert float NaN to integer".into()));
            }
            if n.is_infinite() {
                return Err((
                    "OverflowError",
                    "cannot convert float infinity to integer".into(),
                ));
            }
            let delay = n.max(0.) as i64;
            retry = Value::integer(delay as i128);
            reset = Some(reset_at(at, delay)?);
        }
        if let Some(n) = numeric(&used) {
            limited = Bool(n >= 100. && reset.is_some_and(|t| t > now));
            usage.set("used_percent", used.clone());
        }
    }
    Ok(Value::object(vec![
        ("limited", limited),
        ("retry_after_s", retry),
        ("resets_at", stamp(reset)),
        ("used_percent", used),
        ("source", source),
    ]))
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
pub fn codex(
    config: &Value,
    now: i64,
    errors: &mut Vec<Value>,
) -> Result<(Value, Vec<Value>), Failure> {
    let root = PathBuf::from(fsencode_with_message(&path(config, "codex_dir", ".codex"))?);
    let show = get(config, "codex_show_project_names") == &Bool(true);
    let mut sources = files(&root.join("sessions"), "**/*.jsonl");
    if sources.is_empty() {
        sources = files(&root.join("logs"), "**/*");
    }
    let mut runs = 0;
    let mut latest: Option<(i64, Value)> = None;
    let mut routes = Vec::new();
    let mut activity = Vec::new();
    let cutoff = now - DAY;
    'files: for source in sources.iter().take(500) {
        let mut start = None;
        let mut session_start = None;
        let mut task_starts = 0;
        let mut last = None;
        let mut outcome = "unknown";
        let mut outcome_at = None;
        let mut cwd = Null;
        for obj in records(source) {
            let timestamp = match row_time(&obj, &["timestamp", "time", "created_at"]) {
                Ok(timestamp) => timestamp,
                Err((class, message)) => {
                    errors.push(error("codex-cli", class, &message));
                    continue 'files;
                }
            };
            let kind = event_type(&obj);
            let payload = get(&obj, "payload");
            if show && !cwd.truthy() {
                cwd = [
                    get(&obj, "cwd"),
                    get(payload, "cwd"),
                    get(&obj, "working_directory"),
                ]
                .into_iter()
                .find(|v| v.truthy())
                .unwrap_or(&Null)
                .clone();
            }
            let Some(t) = timestamp else {
                continue;
            };
            start.get_or_insert(t);
            last = Some(t);
            if kind == "session_meta" {
                session_start.get_or_insert(t);
            }
            let event = py_unicode(payload.get("type")).to_lowercase();
            if kind == "event_msg" && event == "task_started" && t >= cutoff {
                task_starts += 1;
            }
            let mut rl = obj
                .get("rate_limits")
                .filter(|v| v.truthy())
                .unwrap_or_else(|| get(payload, "rate_limits"));
            if let Some(info) = get(payload, "info").get("rate_limits") {
                if matches!(rl, Object(_)) || matches!(info, Object(_)) {
                    rl = info;
                }
            }
            if matches!(rl, Object(_)) && latest.as_ref().is_none_or(|(old, _)| t > *old) {
                latest = Some((t, rl.clone()));
            }
            let status = is_429(get(&obj, "status")) || is_429(get(payload, "status"));
            let result = if status {
                "429"
            } else if kind.contains("error")
                || is_429(get(payload, "status_code"))
                || event.contains("fail")
                || event.contains("error")
            {
                "error"
            } else if kind.contains("completed") || kind.ends_with("success") {
                "ok"
            } else {
                continue;
            };
            if outcome_at.is_none_or(|at| t >= at) {
                outcome = result;
                outcome_at = Some(t);
            }
        }
        let Some(start) = start else {
            continue;
        };
        runs += if task_starts > 0 {
            task_starts
        } else {
            usize::from(session_start.is_some_and(|t| t >= cutoff))
        };
        let project = cwd
            .as_pystr()
            .and_then(|dir| posix_path::pure_text(dir).split('/').next_back())
            .filter(|name| name != ".")
            .map_or(Null, s);
        let task = label(&project, "Codex run");
        let last = last.expect("start has a timestamp");
        let duration = if last <= start {
            num(0)
        } else {
            let seconds = (last - start) as f64 / SECOND as f64;
            Float(format!("{seconds:.1}").parse().unwrap())
        };
        activity.push(recent(
            stamp(Some(start)),
            task.clone(),
            s(outcome),
            duration,
        ));
        let at = outcome_at.unwrap_or(last);
        if at >= cutoff {
            routes.push(route(stamp(Some(at)), task, s("codex-cli"), 2, s(outcome)));
        }
    }
    sort_recent(&mut activity, 10);
    let observed = stamp(latest.as_ref().map(|(t, _)| *t));
    let mut usage = Value::object(vec![("runs_started_24h", num(runs))]);
    let rate = usage_rate(latest, &mut usage, now)?;
    let (state, reason) = if get(&rate, "limited") == &Bool(true) {
        ("rate_limited", "Rate limit observed")
    } else if activity
        .iter()
        .any(|r| iso(get(r, "at")).is_some_and(|t| t >= cutoff))
    {
        ("up", "Session activity observed")
    } else if !sources.is_empty() {
        ("idle", "No recent session activity")
    } else {
        ("unknown", "no session ledger found")
    };
    let mut result = lane(
        "codex-cli",
        "frontier",
        2,
        "Codex CLI",
        state,
        Some(&PyStr::from(reason)),
    );
    result.set("observed_at", observed);
    result.set("rate_limit", rate);
    result.set("usage", usage);
    result.set("recent", Array(activity));
    Ok((result, routes))
}

// suite_lanes_frontier.py: def _ledger_rows(path, errors=None)
pub fn ledger_rows(path: &Path, errors: Option<&mut Vec<Value>>) -> Result<Vec<Value>, Failure> {
    rows(path, errors, true)
}

// suite_lanes_frontier.py: def _rate_fields(row, now)
pub fn rate_fields(row: &Value, _now: i64) -> Result<(bool, Option<i64>, Option<i64>), Failure> {
    let limited = is_429(first(row, &["status", "http_status", "status_code"]))
        || get(row, "outcome") == &s("429");
    let delay = row
        .get("retry_after_s")
        .filter(|v| v.truthy())
        .unwrap_or_else(|| get(row, "retry_after"));
    let seconds = match delay {
        Text(text) => text.as_str().and_then(float_from_str),
        other => numeric(other),
    }
    .filter(|n| n.is_finite())
    .map(|n| n.max(0.) as i64)
    .filter(|&n| n <= 31_536_000);
    let at = row_time(row, &["at", "timestamp"])?;
    let reset = at.zip(seconds).map(|(t, n)| reset_at(t, n)).transpose()?;
    Ok((limited, seconds, reset))
}

// suite_lanes_frontier.py: def _lane_ledger(config, lane_id)
pub fn lane_ledger(config: &Value, lane_id: &str) -> PyStr {
    path(
        config,
        &format!("ledgers.{lane_id}"),
        &format!(".local/state/agiw/lanes/{lane_id}.jsonl"),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerState<'a> {
    pub state: &'static str,
    pub latest: &'a Value,
    pub retry: Option<i64>,
    pub reset: Option<i64>,
}

// suite_lanes_frontier.py: def _shared_ledger_state(rows, now)
pub fn shared_ledger_state(rows: &[Value], now: i64) -> Result<Option<LedgerState<'_>>, Failure> {
    let mut ordered = Vec::new();
    for row in rows {
        if let Some(t) = checked_iso(get(row, "at"))? {
            ordered.push((t, row));
        }
    }
    ordered.sort_by_key(|entry| entry.0);
    let Some(&(_, mut latest)) = ordered.last() else {
        return Ok(None);
    };
    if let Some(&(at, row)) = ordered
        .iter()
        .rev()
        .find(|(_, row)| get(row, "outcome") == &s("429") || is_429(get(row, "http_status")))
    {
        let (_, retry, reset) = rate_fields(row, now)?;
        let success = ordered.iter().rev().find(|(time, record)| {
            get(record, "outcome") == &s("ok") && *time >= reset.unwrap_or(at)
        });
        if let Some((_, recovered)) = success.filter(|_| reset.is_none_or(|t| t <= now)) {
            latest = recovered;
        } else {
            return Ok(Some(LedgerState {
                state: "rate_limited",
                latest,
                retry,
                reset,
            }));
        }
    }
    let state = if get(latest, "outcome") == &s("ok") {
        "up"
    } else {
        "idle"
    };
    Ok(Some(LedgerState {
        state,
        latest,
        retry: None,
        reset: None,
    }))
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn ledger_outcome(row: &Value, default: &str, pool: bool) -> Value {
    let outcome = get(row, "outcome");
    if outcome.truthy() {
        return safe(outcome, 160);
    }
    let status = get(row, "status");
    if !status.truthy() {
        return s(default);
    }
    if pool && !matches!(status, Text(_)) {
        safe(&Value::string(py_str(Some(status))), 160)
    } else {
        safe(status, 160)
    }
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn ledger_recent(rows: &[Value]) -> Result<Value, Failure> {
    for pair in rows.windows(2).rev() {
        let first = get(&pair[1], "at");
        let second = get(&pair[0], "at");
        if matches!(first, Text(_)) != matches!(second, Text(_)) {
            return Err((
                "TYPEERROR",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    type_name(second),
                    type_name(first)
                ),
            ));
        }
    }
    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_by(|left, right| match (get(right, "at"), get(left, "at")) {
        (Text(a), Text(b)) => a.cmp(b),
        (a, b) => numeric(a)
            .unwrap()
            .partial_cmp(&numeric(b).unwrap())
            .unwrap(),
    });
    Ok(Array(
        ordered
            .into_iter()
            .take(10)
            .map(|row| {
                recent(
                    stamp(iso(get(row, "at"))),
                    label(get(row, "task"), "run"),
                    ledger_outcome(row, "unknown", false),
                    Null,
                )
            })
            .collect(),
    ))
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
pub fn collect_frontier_lanes(now: f64, config: &Value) -> Result<Collection, Failure> {
    let now = iso(&Float(now)).expect("valid UTC time");
    let mut errors = Vec::new();
    let (cli, mut routes) =
        match check_path(config, "codex_dir").and_then(|()| codex(config, now, &mut errors)) {
            Ok(result) => result,
            Err((class, message)) => {
                errors.push(error("codex-cli", class, &message));
                (
                    lane("codex-cli", "frontier", 2, "Codex CLI", "unknown", None),
                    Vec::new(),
                )
            }
        };
    let mut lanes = vec![cli];
    for (id, name, tier) in [
        ("codex-free-pool", "Codex Free Pool", 2),
        ("gemini-neon", "Gemini Neon", 2),
        ("mythos", "Mythos", 3),
        ("astra", "Astra", 3),
    ] {
        let pool = id == "codex-free-pool";
        check_path(config, &format!("ledgers.{id}"))
            .map_err(|(_, message)| ("TYPEERROR", message))?;
        let ledger = existing(&lane_ledger(config, id));
        let exists = ledger.is_some();
        let rows = ledger
            .map(|file| ledger_rows(&file, Some(&mut errors)))
            .transpose()?
            .unwrap_or_default();
        let Some(state) = shared_ledger_state(&rows, now)? else {
            let (state, reason) = if exists {
                ("unknown", "no valid ledger rows")
            } else if pool && !get(config, "free_pool_caller").truthy() {
                ("unavailable", "no caller on this machine")
            } else if tier == 3 {
                ("unknown","no wrapper or ledger on this machine; reached via Claude Code/Codex model selection")
            } else {
                ("unknown", "no ledger found")
            };
            lanes.push(lane(
                id,
                "frontier",
                tier,
                name,
                state,
                Some(&PyStr::from(reason)),
            ));
            continue;
        };
        let mut calls = 0;
        for row in &rows {
            let at = row_time(row, &["at", "timestamp"])?;
            let active = if pool {
                at.is_some_and(|t| t >= now - DAY) && first(row, &["status", "outcome"]).truthy()
            } else {
                iso(get(row, "at")).is_some_and(|t| t >= now - DAY)
            };
            if active {
                calls += 1;
            }
            let task = label(
                get(row, "task"),
                if pool { "Free pool route" } else { name },
            );
            routes.push(route(
                stamp(at),
                task,
                s(id),
                tier,
                ledger_outcome(row, "observed", pool),
            ));
        }
        let limited = state.state == "rate_limited";
        let reason = if pool && limited {
            "429 observed"
        } else {
            "ledger metadata observed"
        };
        let mut row = lane(
            id,
            "frontier",
            tier,
            name,
            state.state,
            Some(&PyStr::from(reason)),
        );
        row.set("observed_at", stamp(iso(get(state.latest, "at"))));
        row.set(
            "rate_limit",
            Value::object(vec![
                ("limited", Bool(limited)),
                (
                    "retry_after_s",
                    state.retry.map_or(Null, |n| Value::integer(n as i128)),
                ),
                ("resets_at", stamp(state.reset)),
                (
                    "source",
                    s(if pool {
                        "free-pool ledger"
                    } else {
                        "configured ledger"
                    }),
                ),
            ]),
        );
        row.set("usage", Value::object(vec![("calls_24h", num(calls))]));
        if !pool {
            row.set("recent", ledger_recent(&rows)?);
        }
        lanes.push(row);
    }
    Ok((lanes, routes, errors))
}

// suite_lanes_frontier.py: def _claude(config, now, errors)
pub fn claude(config: &Value, now: i64, errors: &mut Vec<Value>) -> Result<Value, Failure> {
    let base = PathBuf::from(fsencode_with_message(&path(
        config,
        "claude_projects",
        ".claude/projects",
    ))?);
    let sources = files(&base, "**/*.jsonl");
    let mut starts = Vec::new();
    let mut active = 0;
    for path in sources.iter().take(1000) {
        let meta = match path.metadata() {
            Ok(meta) => meta,
            Err(e) => {
                let (class, message) = file_error(path, e);
                errors.push(error("claude-code", class, &message));
                continue;
            }
        };
        if iso(&Float(modified(&meta))).is_some_and(|t| t >= now - 600 * SECOND) {
            active += 1;
        }
        if let Some(row) = records(path).first() {
            match row_time(row, &["timestamp", "created_at"]) {
                Ok(Some(t)) => starts.push(t),
                Ok(None) => {}
                Err((class, message)) => errors.push(error("claude-code", class, &message)),
            }
        }
    }
    let (state, reason) = if sources.is_empty() {
        ("unknown", "no session ledger found")
    } else {
        ("up", "active session files observed")
    };
    let mut result = lane(
        "claude-code",
        "agent",
        2,
        "Claude Code",
        state,
        Some(&PyStr::from(reason)),
    );
    starts.sort_by_key(|&t| Reverse(t));
    result.set("observed_at", stamp(starts.first().copied()));
    result.set(
        "usage",
        Value::object(vec![("active_sessions", num(active))]),
    );
    result.set(
        "recent",
        Array(
            starts
                .into_iter()
                .take(8)
                .map(|t| recent(stamp(Some(t)), s("Claude session"), s("unknown"), Null))
                .collect(),
        ),
    );
    Ok(result)
}

// suite_lanes_frontier.py: def _jev(config, now, errors)
pub fn jev(
    config: &Value,
    _now: i64,
    _errors: &mut Vec<Value>,
) -> Result<(Value, Vec<Value>), Failure> {
    let source = path(config, "jev_ledger", ".local/state/agiw/lanes/jev.jsonl");
    let rows = existing(&source)
        .map(|file| ledger_rows(&file, None))
        .transpose()?
        .unwrap_or_default();
    check_path(config, "jev_executable")?;
    let exists = existing(&path(config, "jev_executable", "bin/agiw-jev")).is_some();
    let mut activity = Vec::new();
    let mut routes = Vec::new();
    let mut tasks = Vec::new();
    for row in &rows {
        let at = stamp(row_time(row, &["at", "timestamp", "created_at"])?);
        let raw = py_unicode(Some(first(row, &["kind", "event", "phase", "verb"]))).to_lowercase();
        let kind = ["triage", "pre", "post"]
            .into_iter()
            .find(|name| raw.contains(*name))
            .unwrap_or("record");
        let result = first(row, &["outcome", "result"]);
        let outcome = match result {
            Text(v)
                if matches!(
                    v.as_str(),
                    Some("ok" | "error" | "429" | "timeout" | "success" | "failed")
                ) =>
            {
                result.clone()
            }
            _ if get(row, "error").truthy() => s("error"),
            _ => s("unknown"),
        };
        if at != Null {
            activity.push(recent(
                at.clone(),
                Value::string(format!("Jev {kind}")),
                outcome.clone(),
                Null,
            ));
        }
        let target = safe(first(row, &["lane", "route"]), 160);
        if target.truthy() && kind == "triage" {
            routes.push(route(at.clone(), s("Jev routing"), target, 0, outcome));
        }
        if at != Null && (raw.contains("pre") || raw.contains("post")) {
            let outcome = if let (Some(flagged), Some(ok)) =
                (number(row.get("flagged")), number(row.get("ok")))
            {
                s(if flagged > 0. {
                    "error"
                } else if ok > 0. {
                    "ok"
                } else {
                    "observed"
                })
            } else if result.truthy() {
                safe(result, 160)
            } else {
                s("observed")
            };
            tasks.push(route(
                at,
                label(get(row, "id"), "Jev task"),
                s("jev"),
                0,
                outcome,
            ));
        }
    }
    routes.extend(tasks);
    sort_recent(&mut activity, 8);
    let (state, reason) = if rows.is_empty() {
        ("unknown", "no ledger found")
    } else {
        ("up", "ledger observed")
    };
    let mut result = lane("jev", "tool", 0, "Jev", state, Some(&PyStr::from(reason)));
    result.set(
        "observed_at",
        activity.first().map_or(Null, |row| get(row, "at").clone()),
    );
    result.set(
        "usage",
        Value::object(vec![
            ("records", num(rows.len())),
            ("executable_present", Bool(exists)),
        ]),
    );
    result.set("recent", Array(activity));
    Ok((result, routes))
}

// suite_lanes_frontier.py: def _nisi(config, now, errors)
fn nisi_version(executable: &PyStr) -> Option<Value> {
    let resolved = fs::canonicalize(PathBuf::from(fsencode(executable).ok()?)).ok()?;
    let pkg = resolved.parent()?.parent()?.join("package.json");
    let bytes = fs::read(pkg).ok()?;
    let Parsed::Value(data @ Object(_)) = json_bytes::loads(&bytes, json::LOADS) else {
        return None;
    };
    let Text(raw) = get(&data, "version") else {
        return None;
    };
    let mut parts = 0;
    let mut digits = 0;
    for code in raw.codepoints() {
        if code == 46 {
            if digits == 0 || digits > 3 {
                return None;
            }
            parts += 1;
            digits = 0;
        } else if (48..=57).contains(&code) {
            digits += 1;
        } else {
            return None;
        }
    }
    if parts == 2 && (1..=3).contains(&digits) {
        Some(s(raw.as_str().expect("version")))
    } else {
        None
    }
}

// suite_lanes_frontier.py: def _nisi(config, now, errors)
pub fn nisi(config: &Value, _now: i64, errors: &mut Vec<Value>) -> Value {
    let search = match get(config, "path") {
        Text(p) => p.clone(),
        Null => std::env::var_os("PATH")
            .map_or_else(|| free_pool_lane::CS_PATH.into(), |p| fsdecode(&p)),
        _ => PyStr::new(),
    };
    let found = free_pool_lane::which_text("nisi", &search);
    let executable = found.is_some();
    let version = found.as_ref().and_then(nisi_version);
    let reports = path(config, "nisi_reports", ".local/state/nisi/reports");
    let mut activity = Vec::new();
    for report in existing(&reports)
        .into_iter()
        .flat_map(|dir| files(&dir, "**/*"))
        .take(100)
        .filter(|p| p.is_file())
    {
        if let Some(row) = records(&report).first() {
            match row_time(row, &["at", "timestamp", "created_at"]) {
                Ok(Some(at)) => activity.push(recent(
                    stamp(Some(at)),
                    s("Nisi run"),
                    ledger_outcome(row, "unknown", false),
                    Null,
                )),
                Ok(None) => {}
                Err((class, message)) => errors.push(error("nisi", class, &message)),
            }
        }
    }
    let reason = if !activity.is_empty() {
        "report metadata observed"
    } else if executable {
        "executable found; no recent reports"
    } else {
        "nisi executable not found"
    };
    let mut result = lane(
        "nisi",
        "tool",
        0,
        "Nisi",
        "unknown",
        Some(&PyStr::from(reason)),
    );
    result.set(
        "observed_at",
        activity.first().map_or(Null, |row| get(row, "at").clone()),
    );
    result.set(
        "usage",
        Value::object(vec![
            ("recent_runs", num(activity.len())),
            ("version", version.unwrap_or(Null)),
        ]),
    );
    activity.truncate(8);
    result.set("recent", Array(activity));
    result
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn file_error(path: &Path, err: io::Error) -> Failure {
    let class = match err.kind() {
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::IsADirectory => "IsADirectoryError",
        io::ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    (class, os_error(&err, Some(filename(path)), None).text())
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn toml_error(text: &str, offset: usize, message: &str) -> Failure {
    let location = if offset == text.len() {
        "end of document".to_string()
    } else {
        let prefix = &text[..offset];
        let line = prefix.matches('\n').count() + 1;
        let column = prefix.rsplit('\n').next().unwrap().chars().count() + 1;
        format!("line {line}, column {column}")
    };
    ("TOMLDecodeError", format!("{message} (at {location})"))
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn statement_end(text: &str, end: usize, inline: bool) -> Result<(), Failure> {
    let mut tail = text[end..].trim_start_matches([' ', '\t']);
    if inline {
        if tail.starts_with(',') {
            return Ok(());
        }
        let Some(rest) = tail.strip_prefix('}') else {
            return Err(toml_error(
                text,
                text.len() - tail.len(),
                "Unclosed inline table",
            ));
        };
        tail = rest.trim_start_matches([' ', '\t']);
    }
    let offset = text.len() - tail.len();
    if tail.starts_with('#') {
        for (i, c) in tail.char_indices().take_while(|(_, c)| *c != '\n') {
            if c.is_ascii_control() && c != '\t' {
                let invalid = crate::python_str::repr(&c.to_string());
                return Err(toml_error(
                    text,
                    offset + i,
                    &format!("Found invalid character {invalid}"),
                ));
            }
        }
    } else if !tail.is_empty() && !tail.starts_with('\n') {
        return Err(toml_error(
            text,
            offset,
            "Expected newline or end of document after a statement",
        ));
    }
    Ok(())
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn inline_field<'a>(entries: &'a str, field: &str) -> Option<&'a str> {
    let mut start = 0;
    for entry in entries.split_inclusive(',') {
        if let Some((key, _)) = entry.split_once('=') {
            if key.trim() == field {
                return Some(entries[start + key.len() + 1..].trim_start());
            }
        }
        start += entry.len();
    }
    None
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn scalar_digits(value: &str, radix: u32) -> usize {
    let mut end = 0;
    for (index, c) in value.char_indices() {
        if c.is_digit(radix) {
            end = index + 1;
        } else if c != '_' || index == 0 || index != end {
            break;
        }
    }
    end
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn scalar_len(value: &str) -> Option<usize> {
    for literal in [
        "true", "false", "inf", "nan", "+inf", "-inf", "+nan", "-nan",
    ] {
        if value.starts_with(literal) {
            return Some(literal.len());
        }
    }
    for (prefix, base) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = value.strip_prefix(prefix) {
            let digits = scalar_digits(rest, base);
            return Some(if digits == 0 { 1 } else { 2 + digits });
        }
    }
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let whole = scalar_digits(unsigned, 10);
    if whole == 0 {
        return None;
    }
    let bytes = value.as_bytes();
    if (whole == 4 && bytes.get(4) == Some(&b'-') && bytes.get(7) == Some(&b'-'))
        || (whole == 2 && bytes.get(2) == Some(&b':') && bytes.get(5) == Some(&b':'))
    {
        return Some(
            value
                .bytes()
                .enumerate()
                .take_while(|&(i, b)| {
                    b.is_ascii_digit()
                        || matches!(b, b'-' | b':' | b'.' | b'+' | b'T' | b't' | b'Z' | b'z')
                        || (i == 10 && b == b' ' && bytes.get(13) == Some(&b':'))
                })
                .count(),
        );
    }
    let mut end = value.len() - unsigned.len() + if unsigned.starts_with('0') { 1 } else { whole };
    if let Some(fraction) = value[end..].strip_prefix('.') {
        let digits = scalar_digits(fraction, 10);
        if digits > 0 {
            end += 1 + digits;
        }
    }
    if let Some(exponent) = value[end..].strip_prefix(['e', 'E']) {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        let digits = scalar_digits(exponent, 10);
        if digits > 0 {
            end = value.len() - exponent.len() + digits;
        }
    }
    Some(end)
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub(crate) fn project_field(text: &str, field: &str) -> Result<Value, Failure> {
    let mut section = String::new();
    let mut found = None;
    let mut open_array = false;
    let mut multiline = None;
    let mut offset = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches('\n');
        let start = offset;
        offset += raw.len();
        let malformed = |message: &str, column: usize| toml_error(text, start + column, message);
        let trimmed = line.trim_start();
        if let Some(end) = multiline {
            if trimmed.contains(end) {
                multiline = None;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if open_array {
            open_array = !trimmed.split('#').next().unwrap().trim_end().ends_with(']');
            continue;
        }
        if trimmed.starts_with('[') {
            let Some((header, tail)) = trimmed.split_once(']') else {
                return Err(malformed(
                    "Expected ']' at the end of a table declaration",
                    line.len(),
                ));
            };
            section = header[1..].trim().trim_matches(['\'', '"']).to_string();
            if section == "project" {
                statement_end(text, start + line.len() - tail.len(), false)?;
            }
            if section.is_empty() {
                return Err(malformed(
                    "Invalid initial character for a key part",
                    line.len() - trimmed.len() + 1,
                ));
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            let key = trimmed
                .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
            if key.len() == trimmed.len() {
                return Err(malformed("Invalid statement", line.len() - key.len()));
            }
            return Err(malformed(
                "Expected '=' after a key in a key/value pair",
                line.len() - key.trim_start().len(),
            ));
        };
        let dotted = section.is_empty() && key.trim().strip_prefix("project.") == Some(field);
        let key = key.trim().trim_matches(['\'', '"']);
        let value = value.trim_start();
        if value.starts_with('[') {
            open_array = !value.split('#').next().unwrap().trim_end().ends_with(']');
        }
        for delimiter in ["\"\"\"", "'''"] {
            if value
                .strip_prefix(delimiter)
                .is_some_and(|v| !v.contains(delimiter))
            {
                multiline = Some(delimiter);
            }
        }
        let project = section.is_empty() && key == "project";
        let value = if project && value.starts_with('{') {
            let Some(v) = inline_field(&value[1..], field) else {
                continue;
            };
            v
        } else if section == "project" && key == field || dotted {
            value
        } else if project {
            let ty = match value.chars().next() {
                Some('[') => "list",
                Some('\'' | '"') => "str",
                Some('t' | 'f') => "bool",
                _ => "int",
            };
            return Err((
                "AttributeError",
                format!("'{ty}' object has no attribute 'get'"),
            ));
        } else {
            continue;
        };
        if found.is_some() {
            return Err(malformed("Cannot overwrite a value", line.len()));
        }
        let column = line.len() - value.len();
        let value_start = start + column;
        let parsed = if value.starts_with("\"\"\"") || value.starts_with("'''") {
            let delimiter = &value[..3];
            let all = &text[value_start + 3..];
            let Some((content, rest)) = all.split_once(delimiter) else {
                return Err((
                    "TOMLDecodeError",
                    "Unterminated string (at end of document)".to_owned(),
                ));
            };
            let extra = rest
                .bytes()
                .take(2)
                .take_while(|b| *b == delimiter.as_bytes()[0])
                .count();
            let content = content.strip_prefix('\n').unwrap_or(content);
            let mut parsed = if delimiter == "'''" {
                PyStr::from(content)
            } else {
                let encoded = format!("\"{}\"", content.replace('\n', "\\n"));
                match json::loads(&encoded, json::LOADS) {
                    Parsed::Value(Text(text)) => text,
                    _ => return Err(malformed("Invalid value", column)),
                }
            };
            parsed.push_str(&rest[..extra]);
            statement_end(text, text.len() - rest.len() + extra, project)?;
            Text(parsed)
        } else if let Some(raw) = value.strip_prefix('\'') {
            let Some((content, _)) = raw.split_once('\'') else {
                return Err((
                    "TOMLDecodeError",
                    "Expected \"'\" (at end of document)".into(),
                ));
            };
            statement_end(text, value_start + content.len() + 2, project)?;
            s(content)
        } else if let Some(raw) = value.strip_prefix('"') {
            let mut escaped = false;
            let end = raw.char_indices().find_map(|(i, c)| {
                let stop = c == '"' && !escaped;
                escaped = !escaped && c == '\\';
                stop.then_some(i)
            });
            let Some(end) = end else {
                return Err(malformed(
                    if offset == text.len() && !text.ends_with('\n') {
                        "Unterminated string"
                    } else {
                        "Illegal character '\\n'"
                    },
                    line.len(),
                ));
            };
            let Parsed::Value(parsed) = json::loads(&value[..end + 2], json::LOADS) else {
                return Err(malformed("Invalid value", column));
            };
            statement_end(text, value_start + end + 2, project)?;
            parsed
        } else if value.starts_with(['[', '{']) {
            Null
        } else if let Some(len) = scalar_len(value) {
            statement_end(text, value_start + len, project)?;
            Null
        } else {
            return Err(malformed("Invalid value", column));
        };
        found = Some(parsed);
    }
    if open_array {
        return Err((
            "TOMLDecodeError",
            "Unclosed array (at end of document)".into(),
        ));
    }
    Ok(found.unwrap_or(Null))
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn suite_version(root: &Path, config: &Value) -> Result<Value, Failure> {
    let source = match get(config, "repo_dir") {
        Text(value) if !value.is_empty() => {
            let path =
                fsencode_with_message(value).map_err(|(_, msg)| ("UnicodeEncodeError", msg))?;
            crate::eci_tuning::expand(Path::new(&path), std::env::home_dir().as_deref())
                .map_err(|e| (e.class, e.to_string()))?
                .join("pyproject.toml")
        }
        value if value.truthy() => return Err(path_type(value)),
        _ => root.join("pyproject.toml"),
    };
    if source.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(("ValueError", "embedded null byte".into()));
    }
    let bytes = fs::read(&source).map_err(|e| file_error(&source, e))?;
    let text = crate::python_str::utf8_decode(&bytes).map_err(|msg| ("UnicodeDecodeError", msg))?;
    match project_field(&crate::python_str::universal_newlines(&text), "version")? {
        Null => Ok(s("1.1.0")),
        version => Ok(version),
    }
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub fn collect_tool_lanes(root: &Path, now: f64, config: &Value) -> Collection {
    let now = iso(&Float(now)).expect("valid UTC time");
    let mut errors = Vec::new();
    let search = get(config, "path");
    let nisi_result = if !matches!(search, Text(_)) && search.truthy() {
        Err((
            "TypeError",
            format!(
                "expected str, bytes or os.PathLike object, not {}",
                type_name(search)
            ),
        ))
    } else {
        check_path(config, "nisi_reports")
    };
    let nisi = match nisi_result {
        Ok(()) => nisi(config, now, &mut errors),
        Err((class, message)) => {
            errors.push(error("nisi", class, &message));
            lane("nisi", "tool", 0, "Nisi", "unknown", None)
        }
    };
    let (jev, routes) =
        match check_path(config, "jev_ledger").and_then(|_| jev(config, now, &mut errors)) {
            Ok(result) => result,
            Err((class, message)) => {
                errors.push(error("jev", class, &message));
                (lane("jev", "tool", 0, "Jev", "unknown", None), Vec::new())
            }
        };
    let claude = match check_path(config, "claude_projects")
        .and_then(|()| claude(config, now, &mut errors))
    {
        Ok(result) => result,
        Err((class, message)) => {
            errors.push(error("claude-code", class, &message));
            lane("claude-code", "agent", 2, "Claude Code", "unknown", None)
        }
    };
    let suite = match suite_version(root, config) {
        Ok(version) => {
            let mut row = lane(
                "agiw-suite",
                "tool",
                0,
                "AGIW Suite",
                "up",
                Some(&PyStr::from("observer source version")),
            );
            row.set("usage", Value::object(vec![("version", version)]));
            row
        }
        Err((class, message)) => {
            errors.push(error("agiw-suite", class, &message));
            lane("agiw-suite", "tool", 0, "AGIW Suite", "unknown", None)
        }
    };
    (vec![nisi, jev, claude, suite], routes, errors)
}
