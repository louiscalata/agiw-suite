use crate::eci_fast_check::values::{get, num, s};
use crate::fleet_state::equal;
use crate::inference_stats::{required, type_name, StatsError};
use crate::json;
use crate::json::Value::{self, Array, Bool, Float, Null, Object};
use crate::mem_guard_common::{number, schema_one};
use crate::telemetry_records::{age, finite_number, integer, json_object, metadata_label, text};
use std::collections::{HashMap, HashSet};

const LANE_NAMES: [(&str, &str); 2] = [("amd", "fast"), ("bionic", "deep")];
const GPU_LIMITS: [(&str, f64, f64); 5] = [
    ("utilizationPercent", 0.0, 100.0),
    ("memoryUsedMiB", 0.0, 1_048_576.0),
    ("memoryTotalMiB", 1.0, 1_048_576.0),
    ("temperatureC", 0.0, 150.0),
    ("powerW", 0.0, 2000.0),
];
const EVIDENCE: [&str; 11] = [
    "client",
    "lane",
    "predictedPerSecond",
    "completionTokens",
    "promptPerSecond",
    "promptTokens",
    "draftN",
    "draftNAccepted",
    "draftAcceptanceRate",
    "fallbackReason",
    "flags",
];
const EVENTS: [&str; 6] = [
    "enqueued",
    "result",
    "unresolved",
    "publish-uncertain",
    "invalid-result",
    "cancel-requested",
];
const MAX_COUNT: i128 = i32::MAX as i128;
type Outcome<T> = Result<T, StatsError>;

// telemetry_windows_evidence.py: def _windows_lanes(value)
pub fn windows_lanes(value: &Value) -> Option<Value> {
    if !matches!(value, Object(pairs) if pairs.len() == LANE_NAMES.len()) {
        return None;
    }
    let mut lanes = Object(vec![]);
    for (worker_lane, name) in LANE_NAMES {
        let row = value.get(worker_lane)?;
        let model = metadata_label(row.get("alias"), 96)?;
        let Bool(up) = row.get("up")? else {
            return None;
        };
        let Value::String(kind) = row.get("kind")? else {
            return None;
        };
        if !matches!(kind.as_str(), Some("qwen") | Some("gpt-oss")) {
            return None;
        }
        let slots = get(row, "slots");
        if *slots != Null {
            let total = integer(slots.get("total"), 0, 64)?;
            integer(slots.get("busy"), 0, total)?;
        }
        lanes.set(
            name,
            Value::object(vec![
                ("up", Bool(*up)),
                ("model", Value::string(model)),
                ("kind", s(kind)),
                ("slotsBusy", get(slots, "busy").clone()),
                ("slotsTotal", get(slots, "total").clone()),
            ]),
        );
    }
    Some(lanes)
}

// telemetry_windows_evidence.py: def _windows_lane_detail(record)
pub fn windows_lane_detail(record: &Value) -> Option<Value> {
    if get(record, "lanesError") != &Null {
        return Some(Object(vec![]));
    }
    let lanes = get(record, "lanes");
    (*lanes != Null).then(|| windows_lanes(lanes).unwrap_or_else(|| Object(vec![])))
}

// telemetry_windows_evidence.py: def _windows_gpus(value)
pub fn windows_gpus(value: &Value) -> Option<Vec<Value>> {
    let Array(entries) = value else { return None };
    if !(1..=4).contains(&entries.len()) {
        return None;
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for row in entries {
        let index = integer(row.get("index"), 0, 63)?;
        let name = text(row.get("name"), 64)?;
        if !seen.insert(index) || name.trim() != name {
            return None;
        }
        let mut clean = Value::object(vec![
            ("index", Value::integer(index)),
            ("name", Value::string(name)),
        ]);
        for (key, low, high) in GPU_LIMITS {
            let field = row.get(key)?;
            finite_number(field, low, high)?;
            clean.set(key, field.clone());
        }
        if number(row.get("memoryUsedMiB"))? > number(row.get("memoryTotalMiB"))? {
            return None;
        }
        rows.push((index, clean));
    }
    rows.sort_by_key(|(index, _)| *index);
    Some(rows.into_iter().map(|(_, row)| row).collect())
}

// telemetry_windows_evidence.py: def _windows_hardware(record)
pub fn windows_hardware(record: &Value) -> Value {
    let version = text(record.get("worker_version"), 16).filter(|version| {
        version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    });
    Value::object(vec![
        ("workerVersion", version.map_or(Null, Value::string)),
        (
            "gpus",
            windows_gpus(get(record, "gpus")).map_or(Null, Array),
        ),
    ])
}

// telemetry_windows_evidence.py: def _windows_job_evidence(job)
pub fn windows_job_evidence(job: &Value) -> Outcome<Value> {
    let mut evidence = Object(vec![]);
    for name in EVIDENCE {
        let field = required(job, name)?;
        let value = if name == "flags" {
            match field {
                Array(_) => field.clone(),
                Object(items) => Array(items.iter().map(|(key, _)| s(key)).collect()),
                Value::String(text) => {
                    Array(json::text::characters(text).map(Value::String).collect())
                }
                _ => {
                    return Err(StatsError::TypeError(format!(
                        "'{}' object is not iterable",
                        type_name(field)
                    )))
                }
            }
        } else {
            field.clone()
        };
        evidence.set(name, value);
    }
    Ok(evidence)
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn new_job(id: &str) -> Value {
    let mut job = Value::object(vec![
        ("id", s(id)),
        ("state", Null),
        ("model", Null),
        ("enqueuedUnix", Null),
        ("settledUnix", Null),
        ("timeout", Null),
        ("elapsedSeconds", Null),
        ("pid", Null),
    ]);
    for key in EVIDENCE {
        job.set(key, if key == "flags" { Array(vec![]) } else { Null });
    }
    job.set("cancelRequested", Bool(false));
    job
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn valid_client(name: &json::PyStr) -> bool {
    let alnum = |c: char| c.is_ascii_alphanumeric() || matches!(c, 'İ' | 'ı' | 'ſ' | 'K');
    let mut chars = json::text::codepoints(name).map(char::from_u32);
    chars.next().flatten().is_some_and(alnum)
        && json::text::codepoints(name).count() <= 40
        && chars.all(|c| c.is_some_and(|c| alnum(c) || matches!(c, '.' | '_' | '-')))
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn update_identity(job: &mut Value, record: &Value, event: &str, named_lane: &mut bool) {
    let model = metadata_label(record.get("model"), 96);
    if let Some(label) = &model {
        job.set("model", s(label));
    }
    if let Some(Value::String(client)) = record.get("client") {
        if valid_client(client) {
            job.set("client", Value::String(client.to_lowercase()));
        }
    }
    let lane = LANE_NAMES
        .into_iter()
        .find(|(id, _)| matches!(record.get("lane"), Some(Value::String(text)) if text == id));
    if let Some((_, name)) = lane {
        job.set("lane", s(name));
        *named_lane = true;
    } else if !*named_lane && (event == "result" || get(job, "lane") == &Null) {
        match model.as_deref() {
            Some("gpt-oss-20b" | "openai/gpt-oss-20b") => job.set("lane", s("fast")),
            Some("Qwen3.8-27B Q4_K_M" | "qwen3.8-27b") => job.set("lane", s("deep")),
            _ => {}
        }
    }
}

// speculative_telemetry.py: def receipt_speculative_fields(*, timings=None, record=None, fallback_reason=None)
fn speculative(job: &mut Value, record: &Value) {
    let timings = get(record, "timings");
    let first = |keys: [&str; 3], projected| {
        keys.iter()
            .find_map(|key| integer(timings.get(key), 0, MAX_COUNT))
            .or_else(|| integer(record.get(projected), 0, MAX_COUNT))
    };
    let drafted = first(["draft_n", "n_draft", "n_drafted"], "draftN");
    let accepted = first(
        ["draft_n_accepted", "n_draft_accepted", "n_accepted"],
        "draftNAccepted",
    );
    let rate = match (drafted, accepted) {
        (Some(0), _) => None,
        (Some(n), Some(a)) => (a <= n).then_some(a as f64 / n as f64),
        _ => finite_number(get(record, "draftAcceptanceRate"), 0.0, 1.0),
    };
    job.set("draftN", drafted.map_or(Null, Value::integer));
    job.set("draftNAccepted", accepted.map_or(Null, Value::integer));
    job.set("draftAcceptanceRate", rate.map_or(Null, Float));
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn settle(job: &mut Value, record: &Value, status: &str, unix: f64) {
    let elapsed = finite_number(get(record, "elapsedSeconds"), 0.0, 86400.0);
    job.set("state", s(status));
    job.set("settledUnix", Float(unix));
    job.set("elapsedSeconds", elapsed.map_or(Null, Float));
    for key in &EVIDENCE[2..] {
        job.set(key, if *key == "flags" { Array(vec![]) } else { Null });
    }
    if status == "cancelled" {
        return;
    }
    let timed = status == "success" && elapsed.is_some_and(|seconds| seconds > 0.0);
    for (speed, size) in [
        ("predictedPerSecond", "completionTokens"),
        ("promptPerSecond", "promptTokens"),
    ] {
        let count = integer(record.get(size), 0, MAX_COUNT);
        job.set(size, count.map_or(Null, Value::integer));
        if timed && count != Some(0) {
            job.set(
                speed,
                finite_number(get(record, speed), 0.0, 1e6).map_or(Null, Float),
            );
        }
    }
    if status == "success" {
        speculative(job, record);
    }
    if let Some(Value::String(reason)) = record.get("fallbackReason") {
        if matches!(
            reason.as_str(),
            Some("disabled")
                | Some("missing_draft")
                | Some("vocab_mismatch")
                | Some("load_failure")
        ) {
            job.set("fallbackReason", s(reason));
        }
    }
    if let Some(Array(flags)) = record.get("flags") {
        let flag = s("hit-token-limit");
        if flags.iter().take(16).any(|entry| *entry == flag) {
            job.set("flags", Array(vec![flag]));
        }
    }
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn terminal(status: &Value) -> Option<&str> {
    status
        .as_str()
        .filter(|name| matches!(*name, "success" | "error" | "cancelled"))
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn fold_record(
    job: &mut Value,
    record: &Value,
    event: &str,
    unix: f64,
    named_lane: &mut bool,
) -> bool {
    let status = terminal(get(record, "status"));
    let settled = terminal(get(job, "state")).is_some();
    if event == "result" && settled && number(job.get("settledUnix")).is_some_and(|t| unix < t) {
        // An older line never undoes a newer result; an invalid one also marks the read.
        return status.is_some();
    }
    if event == "result" && status.is_none() {
        return false; // an invalid result never changes the model, client or lane
    }
    update_identity(job, record, event, named_lane);
    match event {
        "enqueued" => {
            job.set("enqueuedUnix", Float(unix));
            job.set(
                "timeout",
                Value::integer(integer(record.get("timeout"), 1, 600).unwrap_or(600)),
            );
            job.set(
                "pid",
                integer(record.get("pid"), 2, MAX_COUNT).map_or(Null, Value::integer),
            );
            if *get(job, "state") == Null {
                job.set("state", s("in-flight"));
            }
        }
        "result" => {
            let Some(status) = status else { return false };
            settle(job, record, status, unix);
        }
        "cancel-requested" => job.set("cancelRequested", Bool(true)),
        _ if !settled => {
            let state = match event {
                "publish-uncertain" => "uncertain",
                "invalid-result" => "invalid",
                _ => "unresolved",
            };
            job.set("state", s(state));
            job.set("settledUnix", Float(unix));
        }
        _ => {}
    }
    true
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn event_identity(record: &Value, now: f64) -> Outcome<Option<(&str, &str, f64)>> {
    if !schema_one(record.get("v")) {
        return Ok(None);
    }
    let event = match get(record, "event") {
        Value::String(event) => match event.as_str().filter(|s| EVENTS.contains(s)) {
            Some(s) => s,
            None => return Ok(None),
        },
        value @ (Array(_) | Object(_)) => {
            return Err(StatsError::TypeError(format!(
                "unhashable type: '{}'",
                type_name(value)
            )))
        }
        _ => return Ok(None),
    };
    let Some(unix) = finite_number(get(record, "unix"), 0.0, now) else {
        return Ok(None);
    };
    let Some(id) = record.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    if !id.strip_prefix("mac-").is_some_and(|tail| {
        (12..=80).contains(&tail.len())
            && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return Ok(None);
    }
    Ok(Some((id, event, unix)))
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
pub fn fold_windows_journal(
    lines: &[impl AsRef<[u8]>],
    now: f64,
) -> Outcome<(Value, Option<f64>, bool)> {
    let mut jobs: Vec<(json::PyStr, Value)> = Vec::new();
    let mut positions = HashMap::new();
    // Jobs whose lane a record named; the other lanes are inferred.
    let mut named_lanes = Vec::new();
    let mut latest = None;
    let mut read_complete = lines.len() <= 2000;
    for line in &lines[lines.len().saturating_sub(2000)..] {
        let raw = line.as_ref();
        if raw.iter().all(|b| matches!(b, b' ' | b'\t'..=b'\r')) {
            continue;
        }
        let Ok(record) = json_object(raw, 4096) else {
            read_complete = false;
            continue;
        };
        let Some((id, event, unix)) = event_identity(&record, now)? else {
            read_complete = false;
            continue;
        };
        if latest.is_none_or(|previous| unix > previous) {
            latest = Some(unix);
        }
        let index = positions.entry(id.to_owned()).or_insert_with(|| {
            jobs.push((id.into(), new_job(id)));
            named_lanes.push(false);
            jobs.len() - 1
        });
        read_complete &= fold_record(
            &mut jobs[*index].1,
            &record,
            event,
            unix,
            &mut named_lanes[*index],
        );
    }
    Ok((Object(jobs), latest, read_complete))
}

pub struct Classified {
    pub in_flight: Vec<Value>,
    pub recent: Vec<Value>,
    pub last_success: Value,
    pub unsettled: usize,
}

// telemetry_windows_evidence.py: def _windows_jobs_report(summary, source, read_complete, latest, now, classified)
fn by_age(rows: &mut [Value]) -> Outcome<()> {
    for row in rows.iter() {
        required(row, "ageSeconds")?;
    }
    let mut error = None;
    rows.sort_by(|left, right| {
        let a = get(left, "ageSeconds");
        let b = get(right, "ageSeconds");
        let numeric = |x: &Value| match x {
            Bool(value) => Some(f64::from(*value)),
            _ => number(Some(x)),
        };
        match (a, b) {
            (Value::String(l), Value::String(r)) => l.cmp(r),
            _ => match (numeric(a), numeric(b)) {
                (Some(l), Some(r)) => l.partial_cmp(&r).unwrap_or(std::cmp::Ordering::Equal),
                _ => {
                    error.get_or_insert_with(|| {
                        StatsError::TypeError(format!(
                            "'<' not supported between instances of '{}' and '{}'",
                            type_name(a),
                            type_name(b)
                        ))
                    });
                    std::cmp::Ordering::Equal
                }
            },
        }
    });
    error.map_or(Ok(()), Err)
}

// telemetry_windows_evidence.py: def _windows_jobs_report(summary, source, read_complete, latest, now, classified)
pub fn windows_jobs_report(
    mut summary: Value,
    mut source: Value,
    read_complete: bool,
    latest: Option<f64>,
    now: f64,
    classified: &mut Classified,
) -> Outcome<(Value, Value)> {
    let Classified {
        in_flight,
        recent,
        last_success,
        unsettled,
    } = classified;
    by_age(in_flight)?;
    by_age(recent)?;
    let unknown = s("unknown");
    let mut counts: Vec<(&Value, usize)> = Vec::new();
    for row in recent.iter().take(10) {
        let client = required(row, "client")?;
        let client = if client.truthy() { client } else { &unknown };
        if matches!(client, Array(_) | Object(_)) {
            return Err(StatsError::TypeError(format!(
                "unhashable type: '{}'",
                type_name(client)
            )));
        }
        if let Some((_, count)) = counts.iter_mut().find(|(key, _)| equal(key, client)) {
            *count += 1;
        } else {
            counts.push((client, 1));
        }
    }
    let mut clients = Object(vec![]);
    for (client, count) in counts {
        let name = match client {
            Value::String(value) => value.clone(),
            _ => json::dumps(client, json::DUMPS_COMPACT).into(),
        };
        clients.set(name, num(count));
    }
    let truncated = in_flight.len() > 8 || recent.len() > 10;
    let available = if read_complete {
        "available"
    } else {
        "unknown"
    };
    for (key, value) in [
        (
            "journal",
            s(if read_complete { "recorded" } else { "invalid" }),
        ),
        ("observationAgeSeconds", Float(0.0)),
        (
            "inFlight",
            Array(in_flight.iter().take(8).cloned().collect()),
        ),
        ("recent", Array(recent.iter().take(10).cloned().collect())),
        (
            "complete",
            Bool(read_complete && latest.is_none_or(|t| t <= now)),
        ),
        ("lastSuccess", last_success.clone()),
        (
            "unsettled",
            if read_complete { num(*unsettled) } else { Null },
        ),
        ("clientsRecent", clients),
        ("availability", Value::object(vec![("state", s(available))])),
        ("liveAvailable", Bool(read_complete)),
        ("projectionComplete", Bool(!truncated)),
        ("truncated", Bool(truncated)),
        ("inFlightTruncated", Bool(in_flight.len() > 8)),
        ("recentTruncated", Bool(recent.len() > 10)),
    ] {
        summary.set(key, value);
    }
    let (state, detail) = if !read_complete {
        (
            "error",
            "Journal read incomplete or contains invalid records".to_owned(),
        )
    } else if !in_flight.is_empty() {
        let suffix = if in_flight.len() == 1 { "" } else { "s" };
        (
            "live",
            format!("{} Windows job{suffix} in flight", in_flight.len()),
        )
    } else if *unsettled > 0 {
        (
            "recorded",
            "Unsettled Windows work recorded; current execution unknown".into(),
        )
    } else if *last_success != Null {
        (
            "recorded",
            "Last journaled Windows result validated; no job in flight".into(),
        )
    } else {
        (
            "recorded",
            "Windows jobs journaled; no validated result yet".into(),
        )
    };
    source.set("state", s(state));
    source.set(
        "ageSeconds",
        latest.and_then(|t| age(&Float(t), now)).map_or(Null, Float),
    );
    source.set("observationAgeSeconds", Float(0.0));
    source.set("observedAgeSeconds", Float(0.0));
    source.set("complete", Bool(read_complete));
    source.set("detail", Value::string(detail));
    Ok((summary, source))
}
