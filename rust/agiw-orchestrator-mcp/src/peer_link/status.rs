use super::{
    field, required, rounded, strict_json, text, Error, MAX_MODELS, MAX_STATUS_BYTES,
    STATUS_MAX_AGE,
};
use crate::json::{self, Value};
use crate::{machine_state, mem_guard_common, python_str};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

// peer_link.py: def _iso(ts)
pub fn iso(ts: f64) -> Result<String, Error> {
    machine_state::utc_iso_milliseconds(&Value::Float(ts)).map_err(|code| match code {
        "VALUEERROR" => Error::value("Invalid value NaN (not a number)"),
        "OSERROR" => {
            let errno = if cfg!(target_os = "macos") { 84 } else { 75 };
            Error::os_error(
                code,
                format!("[Errno {errno}] {}", agiw_posix_sys::strerror(errno)),
            )
        }
        _ => Error::new(code, "timestamp out of range for platform time_t"),
    })
}

// peer_link.py: def _parse_iso(text)
fn clock_parts(clock: &str) -> Option<[i64; 4]> {
    let (time, fraction) = match clock.split_once(['.', ',']) {
        Some((time, frac)) if !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) => {
            let n = frac.len().min(6);
            (
                time,
                frac[..n].parse::<i64>().ok()? * 10i64.pow(6 - n as u32),
            )
        }
        Some(_) => return None,
        None => (clock, 0),
    };
    let mut fields = [0, 0, 0, fraction];
    let width = if time.contains(':') { 3 } else { 2 };
    for (i, word) in time.as_bytes().chunks(width).enumerate() {
        if i >= 3
            || word.len() < 2
            || !word[..2].iter().all(u8::is_ascii_digit)
            || (word.len() == 3 && word[2] != b':')
        {
            return None;
        }
        fields[i] = i64::from(word[0] - b'0') * 10 + i64::from(word[1] - b'0');
    }
    (!time.is_empty() && !time.ends_with(':')).then_some(fields)
}

// peer_link.py: def _parse_iso(text)
fn iso_range_error(stamp: &str) -> Option<Error> {
    let end = if stamp.as_bytes().get(4) == Some(&b'-') {
        10
    } else {
        8
    };
    let (date, rest) = stamp.split_at_checked(end)?;
    let digits = date.replace('-', "");
    if digits.len() != 8
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (end == 10 && date.as_bytes()[7] != b'-')
    {
        return None;
    }
    let mut clock = [0; 4];
    if !rest.is_empty() {
        let (_, time) = json::text::split_first(rest)?;
        let split = time.find(['+', '-']).unwrap_or(time.len());
        clock = clock_parts(&time[..split])?;
        if split < time.len() {
            let [h, m, s, us] = clock_parts(&time[split + 1..])?;
            let sign = if time.as_bytes()[split] == b'-' {
                -1
            } else {
                1
            };
            let offset = sign * ((h * 3600 + m * 60 + s) * 1_000_000 + us);
            if offset.abs() >= 86_400_000_000 {
                let mut parts = vec![format!("days={}", offset.div_euclid(86_400_000_000))];
                let seconds = offset.div_euclid(1_000_000).rem_euclid(86_400);
                if seconds != 0 {
                    parts.push(format!("seconds={seconds}"));
                }
                if us != 0 {
                    parts.push(format!("microseconds={}", offset.rem_euclid(1_000_000)));
                }
                return Some(Error::value(format!("offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24), not datetime.timedelta({}).",parts.join(", "))));
            }
        }
    }
    Some(Error::value(if &digits[..4] == "0000" {
        "year 0 is out of range"
    } else if !("01"..="12").contains(&&digits[4..6]) {
        "month must be in 1..12"
    } else if machine_state::observed_timestamp(&format!("{date}T00:00Z")).is_none() {
        "day is out of range for month"
    } else if clock[0] > 23 {
        "hour must be in 0..23"
    } else if clock[1] > 59 {
        "minute must be in 0..59"
    } else if clock[2] > 59 {
        "second must be in 0..59"
    } else {
        return None;
    }))
}

// peer_link.py: def _parse_iso(text)
pub fn parse_iso(stamp: impl Into<json::PyStr>) -> Result<f64, Error> {
    let stamp = stamp.into();
    let invalid = || {
        let expanded = json::PyStr::join(&stamp.split('Z').collect::<Vec<_>>(), "+00:00");
        Error::value(format!(
            "Invalid isoformat string: {}",
            python_str::repr(&expanded)
        ))
    };
    let parsed = stamp.isoformat_text().ok_or_else(invalid)?;
    let stamp = parsed.as_ref();
    machine_state::observed_timestamp(stamp).ok_or_else(|| {
        let expanded = stamp.replace('Z', "+00:00");
        if machine_state::observed_timestamp(&format!("{expanded}+00:00")).is_some()
            || machine_state::observed_timestamp(&format!("{expanded}T00:00+00:00")).is_some()
        {
            Error::value("observedAt needs a timezone")
        } else if let Some(error) = iso_range_error(&expanded) {
            error
        } else {
            invalid()
        }
    })
}

// peer_link.py: def validate_status(doc, host, now=None)
pub fn validate_status<'a>(
    doc: &'a Value,
    host: &str,
    now: Option<f64>,
) -> Result<&'a Value, Error> {
    let kind = if text(doc, "kind") == Some("agiw-peer") {
        "platform"
    } else {
        "host"
    };
    let (Some(stamp), Value::Array(models)) =
        (field(doc, "observedAt").as_pystr(), field(doc, "models"))
    else {
        return Err(Error::value("status document invalid"));
    };
    if mem_guard_common::int_in(doc.get("schemaVersion"), 1, 1).is_none()
        || text(doc, kind) != Some(host)
        || models.len() > MAX_MODELS
    {
        return Err(Error::value("status document invalid"));
    }
    if let Some(now) = now {
        let observed =
            parse_iso(stamp).map_err(|_| Error::value("status observedAt is not a time"))?;
        if !observed.is_finite() || (now - observed).abs() > STATUS_MAX_AGE {
            return Err(Error::value("status is not fresh"));
        }
    }
    for model in models {
        if field(model, "id")
            .as_pystr()
            .is_none_or(json::PyStr::is_empty)
            || !matches!(
                text(model, "loadedState"),
                Some("loaded" | "inactive" | "unknown")
            )
        {
            return Err(Error::value("status model invalid"));
        }
    }
    Ok(doc)
}

// peer_link.py: def _scalar(value, kind, limit=128)
fn string(doc: &Value, key: &str, limit: usize) -> Option<Value> {
    let s = text(doc, key)?;
    python_str::text_isprintable(s).then(|| Value::string(json::text::take(s, limit)))
}

// peer_link.py: def hands_off_flag(value)
pub fn hands_off_flag(value: &Value) -> Option<bool> {
    if let Value::Bool(b) = value.get("active").unwrap_or(value) {
        Some(*b)
    } else {
        None
    }
}

// peer_link.py: def _scalar(value, kind, limit=128)
fn numeric(doc: &Value, out: &mut Value, keys: &[&str], low: f64) {
    for key in keys {
        if mem_guard_common::number_in(doc.get(key), low, f64::INFINITY).is_some() {
            out.set(*key, field(doc, key).clone());
        }
    }
}

// peer_link.py: def _project_models(doc, out)
pub(crate) fn slice_error(value: &Value, end: usize) -> Error {
    if matches!(value, Value::Object(_)) {
        Error::new("KEYERROR", format!("slice(None, {end}, None)"))
    } else {
        Error::new(
            "TYPEERROR",
            format!(
                "'{}' object is not subscriptable",
                crate::inference_stats::type_name(value)
            ),
        )
    }
}

// peer_link.py: def _project_models(doc, out)
fn project_models(doc: &Value, out: &mut Value, published: bool) -> Result<(), Error> {
    let models: &[Value] = match required(doc, "models")? {
        Value::Array(items) => items,
        Value::String(s) if s.is_empty() => &[],
        Value::String(_) => {
            return Err(Error::new(
                "TYPEERROR",
                "string indices must be integers, not 'str'",
            ))
        }
        value @ Value::Object(_) => return Err(slice_error(value, MAX_MODELS)),
        value if field(doc, "loadedListComplete") == &Value::Bool(true) => {
            return Err(Error::new(
                "TYPEERROR",
                format!(
                    "object of type '{}' has no len()",
                    crate::inference_stats::type_name(value)
                ),
            ))
        }
        value => return Err(slice_error(value, MAX_MODELS)),
    };
    if let Some(total) = mem_guard_common::int_in(doc.get("modelsTotal"), 0, 1 << 16) {
        out.set("modelsTotal", Value::integer(total));
    }
    for key in ["modelsComplete", "loadedListComplete"] {
        if let Value::Bool(complete) = field(doc, key) {
            out.set(key, Value::Bool(*complete && models.len() <= MAX_MODELS));
        }
    }
    let mut rows = Vec::new();
    let mut ids = crate::peer_feed::PublicIds::default();
    for model in models.iter().take(MAX_MODELS) {
        let source = required(model, "id")?;
        let id = if published {
            ids.read(source)
        } else {
            ids.project(source)
        };
        if id.is_none() || ids.collision {
            if doc.contains_key("modelsComplete") || text(doc, "kind") == Some("agiw-peer") {
                out.set("modelsComplete", Value::Bool(false));
            }
            if doc.contains_key("loadedListComplete") {
                out.set("loadedListComplete", Value::Bool(false));
            }
        }
        let Some(id) = id else { continue };
        let mut row = Value::object(vec![
            ("id", Value::string(id)),
            ("loadedState", required(model, "loadedState")?.clone()),
        ]);
        for key in ["host", "activity", "lane"] {
            if let Some(v) = string(model, key, 64) {
                row.set(key, v)
            }
        }
        if let Some(served) = crate::peer_feed::served_model(field(model, "servedModel")) {
            row.set("servedModel", Value::string(json::text::take(&served, 64)));
        }
        numeric(
            model,
            &mut row,
            &["slotsBusy", "slotsTotal", "liveTokensPerSecond"],
            0.0,
        );
        if let Some(at) = model.get("slotObservedUnix") {
            row.set(
                "slotObservedUnix",
                if machine_state::finite_number(at) {
                    at.clone()
                } else {
                    Value::Null
                },
            );
        }
        rows.push(row);
    }
    out.set("models", Value::Array(rows));
    Ok(())
}

// peer_link.py: def _project_gpus(doc, out)
fn rows<'a>(doc: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    let items: &[Value] = match field(doc, key) {
        Value::Array(v) => v,
        _ => &[],
    };
    items
        .iter()
        .take(4)
        .filter(|v| matches!(v, Value::Object(_)))
}

// peer_link.py: def _project_gpus(doc, out)
fn project_gpus(doc: &Value, out: &mut Value) {
    let gpus = rows(doc, "gpus")
        .map(|g| {
            let mut row = Value::object(vec![]);
            if string(g, "name", 80).is_some() {
                row.set("name", field(g, "name").clone())
            }
            numeric(
                g,
                &mut row,
                &[
                    "utilizationPercent",
                    "memoryUsedMiB",
                    "memoryTotalMiB",
                    "temperatureC",
                ],
                f64::NEG_INFINITY,
            );
            row
        })
        .collect();
    out.set("gpus", Value::Array(gpus));
}

// peer_link.py: def _project_memory(doc, out)
fn project_memory(doc: &Value, out: &mut Value) {
    let memory = field(doc, "memory");
    let mut row = Value::object(vec![]);
    if string(memory, "level", 16).is_some() {
        row.set("level", field(memory, "level").clone())
    }
    numeric(memory, &mut row, &["availablePercent"], f64::NEG_INFINITY);
    out.set("memory", row);
}

// peer_link.py: def _project_components(doc, out)
fn detail(id: &str, state: &str) -> Option<&'static str> {
    Some(match (id, state) {
        ("nisi", "ready") => {
            "Nisi Inference route ready on this Mac (pins verified, edit pair loaded)"
        }
        ("nisi", "partial") => {
            "Nisi Inference pins verified; the Mac edit pair is not fully loaded"
        }
        ("nisi", "in-use") => "A Nisi call is in flight for a live route on this Mac",
        ("nisi", "unresolved") => "A Nisi pending marker on this Mac needs owner recovery",
        ("nisi", "needs-action") => {
            "Nisi Inference host binding drifted since activation on this Mac"
        }
        ("nisi", "unknown") => "Nisi Inference state not known on this Mac",
        ("jev", "configured") => "Jev opted in on this Mac (key never read or shared)",
        ("jev", "unavailable") => "No Jev opt-in on this Mac",
        ("jev", "unknown") => "Jev state not known on this Mac",
        _ => return None,
    })
}

// peer_link.py: def _project_components(doc, out)
fn project_components(doc: &Value, out: &mut Value) {
    let mut components = Vec::new();
    for item in rows(doc, "components") {
        let Some(id @ ("nisi" | "jev")) = text(item, "id") else {
            continue;
        };
        if components.iter().any(|r| text(r, "id") == Some(id)) {
            continue;
        }
        let label = if id == "nisi" {
            "Nisi route adapter"
        } else {
            "Jev"
        };
        let mut row = Value::object(vec![
            ("id", Value::string(id)),
            ("label", Value::string(label)),
        ]);
        if let Some(state) = text(item, "state").filter(|s| {
            s.len() <= 24
                && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }) {
            row.set("state", Value::string(state));
            if let Some(expected) = detail(id, state).filter(|s| text(item, "detail") == Some(*s)) {
                row.set("detail", Value::string(expected))
            }
        }
        numeric(item, &mut row, &["lastJudgedAgeSeconds"], 0.0);
        components.push(row);
    }
    if !components.is_empty() {
        out.set("components", Value::Array(components))
    }
}

// peer_link.py: def project_status(doc)
pub fn project_status(doc: &Value) -> Result<Value, Error> {
    let mut out = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("observedAt", required(doc, "observedAt")?.clone()),
        ("models", Value::Array(vec![])),
    ]);
    for key in ["kind", "host", "platform", "edition", "health", "producer"] {
        if let Some(v) = string(doc, key, 64) {
            out.set(key, v)
        }
    }
    numeric(doc, &mut out, &["observedUnix"], f64::NEG_INFINITY);
    if let Some(flag) = hands_off_flag(field(doc, "handsOff")) {
        out.set("handsOff", Value::Bool(flag))
    }
    project_models(doc, &mut out, true)?;
    project_gpus(doc, &mut out);
    project_memory(doc, &mut out);
    if let Some(v) = string(doc, "version", 32) {
        out.set("version", v)
    }
    project_components(doc, &mut out);
    Ok(out)
}

// peer_link.py: def detect_host_kind(os_name=None, platform=None)
pub fn detect_host_kind(os_name: Option<&str>, platform: Option<&str>) -> &'static str {
    if os_name == Some("nt") {
        "windows"
    } else if platform
        .unwrap_or(std::env::consts::OS)
        .starts_with("linux")
    {
        "linux"
    } else {
        "mac"
    }
}

// peer_link.py: def linux_status_file()
pub fn linux_status_file(home: &Path, xdg: Option<&Path>) -> PathBuf {
    xdg.filter(|p| p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("agiw/linux-status.json")
}

// peer_link.py: def file_status(path, max_age=30.0)
pub fn file_status(path: &Path, max_age: f64, now: f64) -> Result<Value, Error> {
    let stamp = path
        .metadata()
        .and_then(|m| m.modified())
        .map_err(|e| Error::io(&e, path))?;
    let modified = stamp
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |t| t.as_secs_f64());
    if now - modified > max_age {
        return Err(Error::value("status file is stale"));
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_STATUS_BYTES as u64 + 1).read_to_end(&mut raw))
        .map_err(|e| Error::io(&e, path))?;
    if raw.len() > MAX_STATUS_BYTES {
        return Err(Error::value("status file too large"));
    }
    strict_json(&raw)
}

// peer_link.py: def minimal_status(host)
fn presence(
    host: &str,
    hostname: &str,
    now: f64,
    models: Option<Vec<Value>>,
) -> Result<Value, Error> {
    let (health, producer) = if models.is_some() {
        ("ok", "agiw-peer-link lmstudio")
    } else {
        ("unknown", "agiw-peer-link minimal")
    };
    let mut doc = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("agiw-peer")),
        (
            "host",
            Value::String(
                hostname
                    .split('.')
                    .next()
                    .expect("hostname")
                    .to_lowercase()
                    .chars()
                    .take(63)
                    .collect(),
            ),
        ),
        ("platform", Value::string(host)),
        ("edition", Value::string("peer-link")),
        ("observedAt", Value::string(iso(now)?)),
        ("observedUnix", rounded(now)),
        ("health", Value::string(health)),
        ("producer", Value::string(producer)),
        ("models", Value::Array(models.unwrap_or_default())),
    ]);
    if health == "unknown" {
        doc.set("loadedListComplete", Value::Bool(false))
    }
    Ok(doc)
}

// peer_link.py: def minimal_status(host)
pub fn minimal_status(host: &str, hostname: &str, now: f64) -> Result<Value, Error> {
    presence(host, hostname, now, None)
}

// peer_link.py: def linux_status(path=None)
pub fn linux_status(path: &Path, hostname: &str, now: f64) -> Result<Value, Error> {
    linux_status_with(path, || Ok(hostname.to_owned()), || now)
}

// peer_link.py: def linux_status(path=None)
pub(super) fn linux_status_with(
    path: &Path,
    hostname: impl FnOnce() -> Result<String, Error>,
    now: impl Fn() -> f64,
) -> Result<Value, Error> {
    match file_status(path, 30.0, now()) {
        Err(e) if e.code == "FILENOTFOUNDERROR" => {
            let stamp = now();
            minimal_status("linux", &hostname()?, stamp)
        }
        result => result,
    }
}

// peer_link.py: def clean_id(item)
fn clean_id(item: &Value) -> bool {
    text(item, "id")
        .is_some_and(|s| !python_str::strip(s).is_empty() && python_str::text_isprintable(s))
}

// peer_link.py: def model_list(payload)
fn model_list(payload: Value) -> Option<Vec<Value>> {
    if payload.contains_key("error") {
        return None;
    }
    match payload.get("data")? {
        Value::Array(data) => Some(data.clone()),
        _ => None,
    }
}

// peer_link.py: def lmstudio_status(base, host)
pub fn lmstudio_status(
    host: &str,
    hostname: &str,
    now: impl FnOnce() -> f64,
    fetch: impl FnMut(&str) -> Result<Vec<u8>, Error>,
) -> Result<Value, Error> {
    lmstudio_status_with(host, || Ok(hostname.to_owned()), now, fetch)
}

// peer_link.py: def lmstudio_status(base, host)
pub(super) fn lmstudio_status_with(
    host: &str,
    hostname: impl FnOnce() -> Result<String, Error>,
    now: impl FnOnce() -> f64,
    mut fetch: impl FnMut(&str) -> Result<Vec<u8>, Error>,
) -> Result<Value, Error> {
    let mut read = |path: &str| {
        let raw = fetch(path)?;
        if raw.len() > MAX_STATUS_BYTES {
            return Err(Error::value(format!("{path} reply too large")));
        }
        strict_json(&raw).map(model_list)
    };
    let data = match read("/api/v0/models") {
        Err(e) if e.os_error => None,
        result => result?,
    };
    let lm = data.is_some();
    let items = match data {
        Some(data) if !data.iter().all(clean_id) => {
            return Err(Error::value("LM Studio inventory invalid"))
        }
        Some(mut data) => {
            data.retain(|item| {
                matches!(field(item, "type"), Value::Null)
                    || matches!(text(item, "type"), Some("llm" | "vlm"))
            });
            data
        }
        None => read("/v1/models")?.ok_or_else(|| Error::value("/v1/models has no model list"))?,
    };
    let mut models = Vec::new();
    for item in items.iter().take(MAX_MODELS) {
        let (value, inactive) = if lm {
            (field(item, "state"), "not-loaded")
        } else {
            if !clean_id(item) {
                continue;
            }
            (
                if let Some(status) = item.get("status") {
                    field(status, "value")
                } else {
                    &Value::string("loaded")
                },
                "unloaded",
            )
        };
        let state = match value {
            Value::String(s) if s == "loaded" => "loaded",
            Value::String(s) if s == inactive => "inactive",
            Value::Object(_) if lm => {
                return Err(Error::new("TYPEERROR", "unhashable type: 'dict'"))
            }
            Value::Array(_) if lm => {
                return Err(Error::new("TYPEERROR", "unhashable type: 'list'"))
            }
            _ => "unknown",
        };
        models.push(Value::object(vec![
            ("id", field(item, "id").clone()),
            ("host", Value::string(host)),
            ("loadedState", Value::string(state)),
        ]));
    }
    // Publishable entries past the MAX_MODELS cut, so a capped list is never read as whole.
    let omitted = items
        .iter()
        .skip(MAX_MODELS)
        .filter(|item| lm || clean_id(item))
        .count();
    let total = models.len() + omitted;
    let complete = lm
        && omitted == 0
        && models
            .iter()
            .all(|m| text(m, "loadedState") != Some("unknown"));
    let stamp = now();
    let mut doc = presence(host, &hostname()?, stamp, Some(models))?;
    if omitted > 0 || complete {
        doc.set("modelsTotal", Value::integer(total as i128));
        doc.set("loadedListComplete", Value::Bool(complete));
    }
    let mut published = doc.clone();
    project_models(&doc, &mut published, false)?;
    Ok(published)
}
