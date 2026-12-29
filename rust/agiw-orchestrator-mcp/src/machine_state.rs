use crate::civil_time::{civil_from_days, from_unix_seconds, weekday_from_days, Civil};
use crate::json::Value;
use crate::mem_guard_common::number;
use crate::py_int::PyInt;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

pub const CLOCK_SKEW_SECONDS: f64 = 1.0;
pub const FRESH_SECONDS: [(&str, f64); 3] = [("mac", 3.0), ("windows", 30.0), ("linux", 30.0)];
pub const PEER_FUTURE_SKEW: f64 = 2.0;
pub const TRUST_LEVELS: [&str; 4] = ["local", "authenticated", "share-reported", "unverified"];
pub const UNKNOWN_REASONS: [&str; 18] = [
    "not_observed",
    "unavailable",
    "timeout",
    "refused",
    "non_json",
    "oversize",
    "schema_invalid",
    "stale",
    "clock_skew",
    "host_key_mismatch",
    "share_unmounted",
    "asleep",
    "untrusted",
    "unverified",
    "not_connected",
    "identity_mismatch",
    "read_error",
    "not_configured",
];
pub const EXPECTED_PEER_PLATFORMS: [&str; 1] = ["windows"];

type Outcome<T> = Result<T, &'static str>;

// machine_state.py: def finite_number(value)
pub fn finite_number(value: &Value) -> bool {
    number(Some(value)).is_some_and(f64::is_finite)
}

// machine_state.py: def utc_iso(seconds)
fn timestamp_parts(seconds: &Value) -> Outcome<(i64, f64)> {
    match seconds {
        Value::Integer(text) => Ok((text.parse().map_err(|_| "OVERFLOWERROR")?, 0.0)),
        Value::Bool(b) => Ok((i64::from(*b), 0.0)),
        Value::Float(n) if n.is_nan() => Err("VALUEERROR"),
        Value::Float(n) if (i64::MIN as f64..-(i64::MIN as f64)).contains(n) => {
            Ok((*n as i64, n.fract()))
        }
        Value::Float(_) => Err("OVERFLOWERROR"),
        _ => Err("TYPEERROR"),
    }
}

// machine_state.py: def utc_iso(seconds)
fn gmtime(seconds: i64) -> Outcome<Civil> {
    let time = from_unix_seconds(seconds);
    i32::try_from(time.year - 1900).map_err(|_| "OSERROR")?;
    Ok(time)
}

// machine_state.py: def utc_iso(seconds)
pub(crate) fn utc_parts(seconds: &Value) -> Outcome<(Civil, i64)> {
    let (whole, fraction) = timestamp_parts(seconds)?;
    let micros = (fraction * 1_000_000.0).round_ties_even() as i64;
    let time = gmtime(whole + micros.div_euclid(1_000_000))?;
    Ok((time, micros.rem_euclid(1_000_000)))
}

// machine_state.py: def utc_iso(seconds)
pub fn utc_iso(seconds: &Value) -> Outcome<String> {
    let (time, micros) = utc_parts(seconds)?;
    if !(1..=9999).contains(&time.year) {
        return Err("VALUEERROR");
    }
    let mut stamp = time.iso();
    if micros != 0 {
        stamp.insert_str(stamp.len() - 1, &format!(".{micros:06}"));
    }
    Ok(stamp)
}

// machine_state.py: def utc_iso_milliseconds(ts: float) -> str
pub fn utc_iso_milliseconds(ts: &Value) -> Outcome<String> {
    let (whole, fraction) = timestamp_parts(ts)?;
    let time = gmtime(whole - i64::from(fraction < 0.0))?;
    let millis = (fraction.rem_euclid(1.0) * 1000.0) as u32;
    let year = i32::try_from(time.year).map_err(|_| "OVERFLOWERROR")?;
    let width = if cfg!(target_os = "linux") { 0 } else { 4 };
    Ok(format!(
        "{year:0width$}-{:02}-{:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        time.month, time.day, time.hour, time.minute, time.second
    ))
}

// machine_state.py: def find_jaryo_root(source_file: str | Path) -> Path
pub(crate) fn resolve(source_file: &Path) -> crate::posix_path::PathResult<PathBuf> {
    let mut resolved = if source_file.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().map_err(crate::posix_path::cwd_error)?
    };
    if source_file.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(("VALUEERROR", "embedded null byte".into()));
    }
    let mut pending = vec![(source_file.to_path_buf(), None)];
    let mut active = HashSet::new();
    while let Some((path, link)) = pending.pop() {
        if let Some(link) = link {
            active.remove(&link);
        }
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => continue,
                Component::RootDir => {
                    resolved = PathBuf::from("/");
                    continue;
                }
                Component::ParentDir => {
                    resolved.pop();
                    continue;
                }
                Component::Normal(name) => resolved.push(name),
                Component::Prefix(_) => unreachable!("Unix path"),
            }
            if let Ok(target) = resolved.read_link() {
                if active.insert(resolved.clone()) {
                    pending.push((parts.as_path().to_owned(), Some(resolved.clone())));
                    pending.push((target, None));
                    resolved.pop();
                    break;
                }
            }
        }
    }
    Ok(resolved)
}

// machine_state.py: def find_jaryo_root(source_file: str | Path) -> Path
pub fn jaryo_root_at(source: &Path, is_file: impl Fn(&Path) -> Outcome<bool>) -> Outcome<PathBuf> {
    let here = source.parent().unwrap_or(source);
    for parent in here.ancestors().take(3) {
        let candidate = parent.join("jaryo");
        if is_file(&candidate.join("tokens.json"))? {
            return Ok(candidate);
        }
    }
    Ok(here.join("jaryo"))
}

// machine_state.py: def find_jaryo_root(source_file: str | Path) -> Path
pub fn find_jaryo_root(source_file: &Path) -> Outcome<PathBuf> {
    const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
    const EBADF: i32 = 9;
    let source = resolve(source_file).map_err(|(code, _)| code)?;
    jaryo_root_at(&source, |path| match path.metadata() {
        Ok(info) => Ok(info.is_file()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
        Err(e) if matches!(e.raw_os_error(), Some(ELOOP | EBADF)) => Ok(false),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Err("PERMISSIONERROR"),
        Err(_) => Err("OSERROR"),
    })
}

// machine_state.py: def platform_name(value)
fn text(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => s.as_str(),
        _ => None,
    }
}

// machine_state.py: def platform_name(value)
pub fn platform_name(value: &Value) -> Option<&'static str> {
    let name = text(value)?;
    if name == "macos" {
        return Some("mac");
    }
    FRESH_SECONDS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|&(key, _)| key)
}

// machine_state.py: def observation_age(report, now)
fn digits(input: &mut &str, width: usize) -> Option<i64> {
    let (head, rest) = input.split_at_checked(width)?;
    if !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    *input = rest;
    head.parse().ok()
}

// machine_state.py: def observation_age(report, now)
fn year_start(year: i64) -> i64 {
    let prior = year - 1;
    prior * 365 + prior / 4 - prior / 100 + prior / 400 - 719_162
}

// machine_state.py: def observation_age(report, now)
fn week_one(year: i64) -> i64 {
    let jan4 = year_start(year) + 3;
    jan4 - i64::from((weekday_from_days(jan4) + 6) % 7)
}

// machine_state.py: def observation_age(report, now)
fn iso_date(input: &mut &str) -> Option<i64> {
    let year = digits(input, 4)?;
    if year == 0 {
        return None;
    }
    let extended = input.starts_with('-');
    if extended {
        *input = &input[1..];
    }
    if let Some(rest) = input.strip_prefix('W') {
        *input = rest;
        let week = digits(input, 2)?;
        let monday = week_one(year) + (week - 1) * 7;
        if week == 0 || monday >= week_one(year + 1) {
            return None;
        }
        let run = input.bytes().take_while(u8::is_ascii_digit).count();
        let day = if extended
            && input.starts_with('-')
            && !input.as_bytes().get(2).is_some_and(u8::is_ascii_digit)
        {
            *input = &input[1..];
            digits(input, 1)?
        } else if !extended && (run == 1 || (run > 0 && run % 2 == 0)) {
            digits(input, 1)?
        } else {
            1
        };
        let days = monday + day - 1;
        return ((1..=7).contains(&day) && days < year_start(10000)).then_some(days);
    }
    let month = digits(input, 2)?;
    if extended {
        *input = input.strip_prefix('-')?;
    }
    let day = digits(input, 2)?;
    let start = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334]
        .get((month as usize).checked_sub(1)?)?;
    let leap = year_start(year + 1) - year_start(year) == 366;
    let days = year_start(year) + start + i64::from(month > 2 && leap) + day - 1;
    (civil_from_days(days) == (year, month as u32, day as u32)).then_some(days)
}

// machine_state.py: def observation_age(report, now)
fn iso_clock(mut input: &str, zone: bool) -> Option<i64> {
    let mut fields = [0; 3];
    let mut extended = false;
    let mut micros = 0;
    for (index, field) in fields.iter_mut().enumerate() {
        *field = digits(&mut input, 2)?;
        if input.is_empty() {
            break;
        }
        let decimal = input.starts_with(['.', ',']);
        if input.len() == 1 && !decimal {
            if zone && input != "\0" {
                return None;
            }
            break;
        }
        if index == 0 {
            extended = input.starts_with(':');
        }
        if decimal {
            input = &input[1..];
        } else if extended {
            input = input.strip_prefix(':')?;
        } else if input.starts_with(':') {
            return None;
        }
        if decimal || index == 2 {
            let width = input.len().min(6);
            if width == 0 {
                return None;
            }
            micros = digits(&mut input, width)? * 10_i64.pow(6 - width as u32);
            let tail = input.trim_start_matches(|c: char| c.is_ascii_digit());
            if zone && !tail.is_empty() && !tail.starts_with('\0') {
                return None;
            }
            break;
        }
    }
    let [hour, minute, second] = fields;
    if !zone && (minute >= 60 || second >= 60) {
        return None;
    }
    let seconds = hour * 3600 + minute * 60 + second;
    (seconds < 86400).then_some(seconds * 1_000_000 + micros)
}

// machine_state.py: def observation_age(report, now)
pub(crate) fn observed_timestamp(stamp: &str) -> Option<f64> {
    observed_time(stamp).map(|(seconds, _)| seconds)
}

// machine_state.py: def observation_age(report, now)
pub(crate) fn observed_time(stamp: &str) -> Option<(f64, i64)> {
    let replaced = stamp.replace('Z', "+00:00");
    let mut input = replaced.as_str();
    let days = iso_date(&mut input)?;
    let (_, rest) = crate::json::text::split_first(input)?;
    let (clock, offset) = rest.split_at(rest.find(['+', '-'])?);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let micros =
        days * 86_400_000_000 + iso_clock(clock, false)? - sign * iso_clock(&offset[1..], true)?;
    Some((format!("{micros}e-6").parse().ok()?, micros))
}

// machine_state.py: def observation_age(report, now)
fn field<'a>(row: &'a Value, key: &str) -> &'a Value {
    row.get(key).unwrap_or(const { &Value::Null })
}

// machine_state.py: def observation_age(report, now)
pub(crate) fn numeric(value: &Value) -> Outcome<f64> {
    match value {
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::Integer(_) if !finite_number(value) => Err("OVERFLOWERROR"),
        _ => number(Some(value)).ok_or("TYPEERROR"),
    }
}

// machine_state.py: def observation_age(report, now)
pub fn observation_age(report: &Value, now: &Value) -> Outcome<Option<Value>> {
    if !matches!(report, Value::Object(_)) {
        return Err("ATTRIBUTEERROR");
    }
    let age = match field(report, "observedAt") {
        Value::Null => report
            .get("ageSeconds")
            .filter(|v| finite_number(v))
            .cloned(),
        stamp => stamp
            .as_pystr()
            .and_then(|s| s.isoformat_text())
            .and_then(|s| observed_timestamp(&s))
            .and_then(|ts| Some(numeric(now).ok()? - ts))
            .filter(|age| age.is_finite())
            .map(Value::Float),
    };
    Ok(age)
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn freshness(platform: Option<&str>, own: &Value) -> Value {
    if finite_number(own) && number(Some(own)) > Some(0.0) {
        return own.clone();
    }
    FRESH_SECONDS
        .iter()
        .find(|(name, _)| Some(*name) == platform)
        .map_or(Value::Null, |&(_, seconds)| Value::Float(seconds))
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn older(age: &Value, limit: &Value) -> bool {
    let a = number(Some(age)).expect("finite age");
    let b = number(Some(limit)).expect("finite limit");
    if a != b || a < 9_007_199_254_740_992.0 {
        return a > b;
    }
    let integer = |v: &Value| match v {
        Value::Integer(digits) => digits.clone(),
        Value::Float(n) => PyInt::from_f64(*n).lexeme(),
        _ => unreachable!("positive number"),
    };
    let a = integer(age);
    let b = integer(limit);
    (a.len(), a) > (b.len(), b)
}

// machine_state.py: def expire_machines(rows, now)
fn expiry(age: Option<&Value>, limit: &Value) -> Option<&'static str> {
    match age {
        None => Some("schema_invalid"),
        _ if *limit == Value::Null => Some("schema_invalid"),
        Some(age) if number(Some(age)) < Some(-PEER_FUTURE_SKEW) => Some("clock_skew"),
        Some(age) if older(age, limit) => Some("stale"),
        _ => None,
    }
}

// machine_state.py: def expire_machines(rows, now)
fn displayed_age(age: Option<&Value>) -> Value {
    match age {
        None => Value::Null,
        Some(age) if number(Some(age)) > Some(0.0) => age.clone(),
        _ => Value::Float(0.0),
    }
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
pub(crate) fn slot_current(row: &Value, now: f64) -> bool {
    let Some(stamp) = row.get("slotObservedUnix") else {
        return true;
    };
    // Windows activity window plus one publication interval.
    number(Some(stamp))
        .is_some_and(|at| at >= 0. && at - PEER_FUTURE_SKEW <= now && now <= at + 15.)
}

fn model_counts(report: &Value, row: &mut Value, now: f64) {
    let Value::Array(models) = field(report, "models") else {
        return;
    };
    if field(report, "modelsComplete") != &Value::Bool(true) {
        return;
    }
    let mut loaded = 0;
    let mut busy = Some(0);
    let mut oldest = None;
    for model in models {
        match text(field(model, "loadedState")) {
            Some("inactive") => continue,
            Some("loaded") => loaded += 1,
            _ => return,
        }
        if !slot_current(model, now) {
            busy = None;
        } else if let Some(at) = model.get("slotObservedUnix") {
            if oldest.is_none() || number(Some(at)) < number(oldest) {
                oldest = Some(at);
            }
        }
        match text(field(model, "activity")) {
            Some("busy" | "generating") => busy = busy.map(|n| n + 1),
            Some("idle") => (),
            _ => busy = None,
        }
    }
    row.set("modelsComplete", Value::Bool(true));
    row.set("loadedCount", Value::integer(loaded));
    if let (Some(_), Some(at)) = (busy, oldest) {
        row.set("slotObservedUnix", at.clone());
    }
    row.set("busyCount", busy.map_or(Value::Null, Value::integer));
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
pub fn machine_summary(
    host: &Value,
    platform: &Value,
    report: &Value,
    now: &Value,
    trust: &Value,
    reason: &Value,
    fresh_seconds: &Value,
) -> Outcome<Value> {
    let platform = platform_name(platform);
    let trust = text(trust)
        .filter(|v| TRUST_LEVELS.contains(v))
        .unwrap_or("unverified");
    if matches!(reason, Value::Array(_) | Value::Object(_)) {
        return Err("TYPEERROR");
    }
    let known = text(reason).filter(|v| UNKNOWN_REASONS.contains(v));
    let limit = freshness(platform, fresh_seconds);
    let mut row = Value::object(vec![
        ("id", host.clone()),
        ("host", host.clone()),
        ("platform", platform.map_or(Value::Null, Value::string)),
        ("state", Value::string("unknown")),
        ("reasonCode", Value::string(known.unwrap_or("not_observed"))),
        ("trust", Value::string(trust)),
        ("observedAt", Value::Null),
        ("ageSeconds", Value::Null),
        ("freshForSeconds", limit.clone()),
        ("modelsComplete", Value::Bool(false)),
        ("loadedCount", Value::Null),
        ("busyCount", Value::Null),
        ("promptTokensPerSecond", Value::Null),
        ("generationTokensPerSecond", Value::Null),
        ("handsOff", Value::Null),
    ]);
    if !matches!(report, Value::Object(_)) {
        return Ok(row);
    }
    let age = observation_age(report, now)?;
    row.set("observedAt", field(report, "observedAt").clone());
    row.set("ageSeconds", displayed_age(age.as_ref()));
    let code = if *reason != Value::Null {
        known.unwrap_or("unavailable")
    } else if platform.is_none() || !finite_number(now) {
        "schema_invalid"
    } else if let Some(code) = expiry(age.as_ref(), &limit) {
        code
    } else if trust == "unverified" || (trust == "share-reported" && platform != Some("windows")) {
        "untrusted"
    } else {
        match text(field(report, "health")) {
            Some("ok") => "observed",
            Some("degraded") => "reported_degraded",
            Some("down") => "reported_down",
            Some("unknown") if platform == Some("windows") => "not_observed",
            _ => "schema_invalid",
        }
    };
    row.set("reasonCode", Value::string(code));
    match code {
        "observed" | "reported_degraded" => {
            row.set("state", Value::string("up"));
            for key in ["promptTokensPerSecond", "generationTokensPerSecond"] {
                let value = field(report, key);
                if finite_number(value) && number(Some(value)) >= Some(0.0) {
                    row.set(key, value.clone());
                }
            }
            model_counts(report, &mut row, numeric(now)?);
        }
        "reported_down" => row.set("state", Value::string("down")),
        _ => return Ok(row),
    }
    if let Some(Value::Bool(flag)) = report.get("handsOff") {
        row.set("handsOff", Value::Bool(*flag));
    }
    Ok(row)
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) enum Key<'a> {
    Null,
    Text(&'a crate::json::PyStr),
    Integer(String),
    Float(u64),
    NaN(*const f64),
}

// machine_state.py: def _local_model_counts(models, cli_live)
pub(crate) fn key(value: &Value) -> Outcome<Key<'_>> {
    Ok(match value {
        Value::Null => Key::Null,
        Value::Bool(b) => Key::Integer(u8::from(*b).to_string()),
        Value::Integer(s) => Key::Integer(s.clone()),
        Value::Float(n) if n.is_nan() => Key::NaN(n),
        Value::Float(n) if n.fract() == 0.0 => Key::Integer(PyInt::from_f64(*n).lexeme()),
        Value::Float(n) => Key::Float(n.to_bits()),
        Value::String(s) => Key::Text(s),
        _ => return Err("TYPEERROR"),
    })
}

// machine_state.py: def _local_model_counts(models, cli_live)
pub(crate) fn json_key(value: &Value) -> Outcome<Key<'_>> {
    static JSON_NAN: f64 = f64::NAN;
    Ok(match key(value)? {
        Key::NaN(_) => Key::NaN(&JSON_NAN),
        other => other,
    })
}

// machine_state.py: def _local_model_counts(models, cli_live)
fn records(value: &Value) -> Outcome<&[Value]> {
    match value {
        Value::Array(items) => Ok(items),
        Value::Object(_) | Value::String(_) if !value.truthy() => Ok(&[]),
        Value::Object(_) | Value::String(_) => Err("ATTRIBUTEERROR"),
        _ => Err("TYPEERROR"),
    }
}

// machine_state.py: def _local_model_counts(models, cli_live)
fn activity(loaded: &[&Value], cli_live: bool) -> Outcome<&'static str> {
    let cli: Vec<_> = loaded
        .iter()
        .copied()
        .filter(|row| cli_live && text(field(row, "source")) == Some("lms-ps"))
        .collect();
    if cli
        .iter()
        .any(|row| matches!(text(field(row, "state")), Some("busy" | "generating")))
    {
        return Ok("busy");
    }
    if cli.is_empty()
        || !cli
            .iter()
            .all(|row| text(field(row, "state")) == Some("idle"))
    {
        return Ok("unknown");
    }
    let mut instances = HashSet::new();
    for row in cli {
        let id = row
            .get("instanceId")
            .filter(|v| v.truthy())
            .unwrap_or_else(|| field(row, "id"));
        instances.insert(json_key(id)?);
    }
    for row in loaded {
        match field(row, "loadedInstanceIds") {
            Value::Null if text(field(row, "source")) == Some("lms-ps") => (),
            Value::Array(ids) if !ids.is_empty() => {
                let mut covered = true;
                for id in ids {
                    covered &= instances.contains(&json_key(id)?);
                }
                if !covered {
                    return Ok("unknown");
                }
            }
            _ => return Ok("unknown"),
        }
    }
    Ok("idle")
}

// machine_state.py: def _local_model_counts(models, cli_live)
pub fn local_model_counts<'a>(
    models: impl IntoIterator<Item = &'a Value>,
    cli_live: bool,
) -> Outcome<Value> {
    let mut positions = HashMap::new();
    let mut groups: Vec<Vec<&Value>> = Vec::new();
    for (index, model) in models.into_iter().enumerate() {
        if !matches!(model, Value::Object(_)) {
            return Err("ATTRIBUTEERROR");
        }
        let id = model
            .get("modelKey")
            .filter(|v| v.truthy())
            .or_else(|| model.get("id").filter(|v| v.truthy()));
        let group = match id {
            Some(id) => json_key(id)?,
            None => Key::Integer(index.to_string()),
        };
        let slot = positions.entry(group).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[*slot].push(model);
    }
    let mut result = Vec::new();
    for rows in groups {
        let loaded: Vec<_> = rows
            .iter()
            .copied()
            .filter(|row| field(row, "loaded") == &Value::Bool(true))
            .collect();
        let state = if !loaded.is_empty() {
            "loaded"
        } else if rows
            .iter()
            .all(|row| field(row, "loaded") == &Value::Bool(false))
        {
            "inactive"
        } else {
            "unknown"
        };
        result.push(Value::object(vec![
            ("loadedState", Value::string(state)),
            ("activity", Value::string(activity(&loaded, cli_live)?)),
        ]));
    }
    Ok(Value::Array(result))
}

// machine_state.py: def local_summary(snapshot)
pub(crate) fn observed_at(now: &Value, age: &Value) -> Outcome<Value> {
    let seconds = match (now, age) {
        (Value::Integer(_) | Value::Bool(_), Value::Integer(age)) => {
            let now = match now {
                Value::Integer(s) => {
                    PyInt::from_digits(s.starts_with('-'), s.trim_start_matches('-'))
                }
                Value::Bool(b) => PyInt::from_i128(i128::from(*b)),
                _ => unreachable!("integer time"),
            };
            let age = PyInt::from_digits(age.starts_with('-'), age.trim_start_matches('-'));
            Value::Integer(now.sub(&age).lexeme())
        }
        _ => Value::Float(numeric(now)? - numeric(age)?),
    };
    Ok(Value::string(utc_iso(&seconds)?.replace('Z', "+00:00")))
}

// machine_state.py: def local_summary(snapshot)
pub fn local_summary(snapshot: &Value) -> Outcome<Value> {
    if !matches!(snapshot, Value::Object(_)) {
        return Err("TYPEERROR");
    }
    let now = snapshot.get("sampledAt").ok_or("KEYERROR")?;
    let empty = Value::Array(Vec::new());
    let mut sources = HashMap::new();
    for source in records(snapshot.get("sources").unwrap_or(&empty))? {
        if !matches!(source, Value::Object(_)) {
            return Err("ATTRIBUTEERROR");
        }
        sources.insert(json_key(field(source, "id"))?, source);
    }
    let api = sources.get(&Key::Text(&"lmstudio-api".into())).copied();
    let cli = sources.get(&Key::Text(&"lms-ps".into())).copied();
    let live = |s: &Value| text(field(s, "state")) == Some("live");
    let mac = Value::string("mac");
    let summary = |report: &Value, reason: &Value| {
        machine_summary(
            &mac,
            &mac,
            report,
            now,
            &Value::string("local"),
            reason,
            &Value::Null,
        )
    };
    if !api.is_some_and(live) && !cli.is_some_and(live) {
        let reason = api.and_then(|s| s.get("reasonCode"));
        return summary(
            &Value::Null,
            reason.unwrap_or(&Value::string("unavailable")),
        );
    }
    let mut models = Vec::new();
    for name in ["models", "localInstanceObservations"] {
        for model in records(snapshot.get(name).unwrap_or(&empty))? {
            if !matches!(model, Value::Object(_)) {
                return Err("ATTRIBUTEERROR");
            }
            if field(model, "host") == &mac {
                models.push(model);
            }
        }
    }
    let sources = [api, cli].into_iter().flatten();
    let mut complete = sources.clone().all(|source| {
        source
            .get("modelsComplete")
            .is_none_or(|v| *v == Value::Bool(true))
    });
    for model in &models {
        let metadata = field(model, "metadata");
        if let Some(Value::Array(instances)) = metadata.get("loadedInstances") {
            complete &= numeric(field(metadata, "loadedInstanceCount")).ok()
                == Some(instances.len() as f64);
        }
    }
    let default_age = Value::Float(0.0);
    let ages = sources
        .filter(|s| live(s))
        .map(|s| s.get("ageSeconds").unwrap_or(&default_age))
        .chain(models.iter().map(|m| field(m, "ageSeconds")));
    let mut oldest = None;
    for age in ages {
        if !finite_number(age) || number(Some(age)) < Some(0.0) {
            oldest = None;
            break;
        }
        if oldest.is_none_or(|prior| older(age, prior)) {
            oldest = Some(age);
        }
    }
    let mut report = Value::object(vec![
        ("health", Value::string("ok")),
        ("ageSeconds", oldest.cloned().unwrap_or(Value::Null)),
        ("modelsComplete", Value::Bool(complete)),
        ("models", local_model_counts(models, cli.is_some_and(live))?),
    ]);
    if let Some(age) = oldest {
        report.set("observedAt", observed_at(now, age)?);
    }
    summary(&report, &Value::Null)
}

// machine_state.py: def machines_summary(snapshot, peers)
pub fn machines_summary(snapshot: &Value, peers: &Value) -> Outcome<Value> {
    let mut rows = vec![local_summary(snapshot)?];
    let now = snapshot
        .get("sampledAt")
        .expect("local summary required sampledAt");
    let mac = "mac".into();
    let mut seen = HashSet::from([("mac", Key::Text(&mac))]);
    for entry in records(peers)? {
        if !matches!(entry, Value::Object(_)) {
            return Err("ATTRIBUTEERROR");
        }
        let Some(source) = entry.get("source") else {
            continue;
        };
        if !matches!(source, Value::Object(_)) {
            return Err("ATTRIBUTEERROR");
        }
        let Some(platform) = platform_name(field(source, "platform")) else {
            continue;
        };
        let host = field(source, "host");
        if !matches!(host, Value::String(s) if !s.is_empty()) {
            continue;
        }
        let identity = source.get("node").filter(|v| v.truthy()).unwrap_or(host);
        if !seen.insert((platform, json_key(identity)?)) {
            continue;
        }
        let reason = match text(field(source, "state")) {
            Some("live" | "recorded") => &Value::Null,
            _ => field(source, "reasonCode"),
        };
        let fallback;
        let report = match field(entry, "feed") {
            Value::Null => {
                fallback = Value::object(vec![
                    ("ageSeconds", field(source, "ageSeconds").clone()),
                    ("observedAt", field(source, "observedAt").clone()),
                ]);
                &fallback
            }
            feed => feed,
        };
        let mut row = machine_summary(
            host,
            &Value::string(platform),
            report,
            now,
            field(source, "trust"),
            reason,
            &Value::Float(crate::peer_feed::FRESH_SECONDS),
        )?;
        row.set("id", identity.clone());
        for name in [
            "label",
            "reportedHost",
            "diagnostics",
            "diagnosticsTruncated",
        ] {
            if let Some(value) = source.get(name) {
                row.set(name, value.clone());
            }
        }
        rows.push(row);
    }
    for platform in EXPECTED_PEER_PLATFORMS {
        if !rows
            .iter()
            .any(|row| text(field(row, "platform")) == Some(platform))
        {
            let platform = Value::string(platform);
            rows.push(machine_summary(
                &platform,
                &platform,
                &Value::Null,
                now,
                &Value::Null,
                &Value::Null,
                &Value::Null,
            )?);
        }
    }
    Ok(Value::Array(rows))
}

// machine_state.py: def expire_machines(rows, now)
pub fn expire_machines<'a>(rows: &'a mut Value, now: &Value) -> Outcome<&'a mut Value> {
    if let Value::Array(items) = rows {
        for row in items {
            let age = observation_age(row, now)?;
            let limit = freshness(
                platform_name(field(row, "platform")),
                field(row, "freshForSeconds"),
            );
            if let Some(reason) = expiry(age.as_ref(), &limit) {
                if text(field(row, "state")) != Some("unknown") {
                    row.set("state", Value::string("unknown"));
                    row.set("reasonCode", Value::string(reason));
                    row.set("modelsComplete", Value::Bool(false));
                    for name in [
                        "loadedCount",
                        "busyCount",
                        "promptTokensPerSecond",
                        "generationTokensPerSecond",
                        "handsOff",
                    ] {
                        row.set(name, Value::Null);
                    }
                }
            }
            if !slot_current(row, number(Some(now)).unwrap_or(f64::NAN)) {
                row.set("busyCount", Value::Null);
            }
            row.set("ageSeconds", displayed_age(age.as_ref()));
        }
    } else {
        records(rows)?;
    }
    Ok(rows)
}
