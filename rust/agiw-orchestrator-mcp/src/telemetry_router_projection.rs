use crate::eci_fast_check::values::{get, s};
use crate::inference_stats::{record, records, required, type_name, StatsError};
use crate::json::Value::{self, Array, Bool, Float, Null, Object};
use crate::mem_guard_common::py_str;
use crate::py_int::PyInt;
use crate::python_str::repr;
use crate::python_sum::integer_float;
use crate::telemetry_records::{age, finite_number};
use std::collections::HashSet;

pub const ROUTER_PROJECTED: usize = 8;
const LANES: [(&str, &str, i128); 4] = [
    ("mac-pair", "mac-pair", 1),
    ("pc-route", "pc-route", 1),
    ("pc-lane-deep", "pc-deep", 1),
    ("pc-lane-fast", "pc-fast", 2),
];
const MAC_STAGES: [&str; 5] = [
    "intake_intent",
    "intake_response",
    "mac_return_intent",
    "mac_return_response",
    "final_validation_intent",
];
const STEPS: [(&str, &str); 9] = [
    ("intake", "Intake"),
    ("preflight", "Preflight"),
    ("backend_draft", "Author"),
    ("backend_answer", "Author"),
    ("backend_review", "Review"),
    ("validation", "Validation"),
    ("checks", "Checks"),
    ("mac_return", "Return"),
    ("final_validation", "Final validation"),
];

#[derive(Debug, PartialEq, Eq)]
pub struct ProjectionError {
    pub code: &'static str,
    pub message: String,
}

impl From<StatsError> for ProjectionError {
    // telemetry_router_projection.py: def _pipeline_rows(observation, now)
    fn from(err: StatsError) -> Self {
        let code = err.code();
        let message = match err {
            StatsError::KeyError(key) => repr(key),
            StatsError::UnexpectedKeyword(msg) => {
                msg.into_string().expect("fixed projection fields")
            }
            StatsError::TypeError(msg)
            | StatsError::ValueError(msg)
            | StatsError::AttributeError(msg) => msg,
            StatsError::OverflowError => "int too large to convert to float".to_owned(),
        };
        Self { code, message }
    }
}

type Outcome<T> = Result<T, ProjectionError>;

// telemetry_router_projection.py: def _record_host(record)
pub(crate) fn hashable(value: &Value) -> Outcome<()> {
    if matches!(value, Array(_) | Object(_)) {
        return Err(
            StatsError::TypeError(format!("unhashable type: '{}'", type_name(value))).into(),
        );
    }
    Ok(())
}

// telemetry_router_projection.py: def _record_host(record)
fn is_host(value: &Value) -> bool {
    matches!(value, Value::String(name) if matches!(name.as_str(), Some("mac") | Some("windows") | Some("auto")))
}

// telemetry_router_projection.py: def _record_host(record)
pub fn record_host(record: &Value) -> Outcome<Value> {
    let checkpoint = get(record, "checkpoint");
    let evidence = get(checkpoint, "evidence");
    if !matches!(evidence, Object(_)) {
        return Ok(Null);
    }
    let stage = get(checkpoint, "stage");
    hashable(stage)?;
    if matches!(stage, Value::String(name) if name.as_str().is_some_and(|s| MAC_STAGES.contains(&s)))
    {
        return Ok(s("mac"));
    }
    Ok(["selectedHost", "host", "requestedHost"]
        .iter()
        .filter_map(|key| evidence.get(key))
        .find(|host| is_host(host))
        .cloned()
        .unwrap_or(Null))
}

// telemetry_router_projection.py: def _note_projection(note)
pub fn note_projection(note: &Value) -> Outcome<Value> {
    if *note == Null {
        return Ok(Null);
    }
    let mut result = Object(vec![]);
    for key in [
        "phase",
        "resource",
        "step",
        "sinceUnix",
        "untilUnix",
        "admission",
    ] {
        result.set(key, required(note, key)?.clone());
    }
    Ok(result)
}

// telemetry_router_projection.py: def _apply_note(row, note)
pub fn apply_note(row: &mut Value, note: &Value) -> Outcome<()> {
    row.set("note", note_projection(note)?);
    if *note != Null {
        let client = required(note, "client")?;
        row.set(
            "client",
            match client {
                Value::String(name)
                    if matches!(
                        name.as_str(),
                        Some("codex") | Some("claude") | Some("opencode")
                    ) =>
                {
                    client.clone()
                }
                _ => Null,
            },
        );
        row.set("operation", required(note, "operation")?.clone());
        let host = required(note, "host")?;
        if is_host(host) {
            row.set("host", host.clone());
        }
        if *required(row, "inputSha256")? == Null {
            row.set("inputSha256", required(note, "inputSha256")?.clone());
        }
    }
    Ok(())
}

// telemetry_router_projection.py: def _router_lanes(rows)
pub fn router_lanes(rows: &[Value]) -> Outcome<Value> {
    let mut holders = LANES.map(|_| Vec::new());
    let mut waiting = LANES.map(|_| Vec::new());
    let route = LANES
        .iter()
        .position(|(_, name, _)| *name == "pc-route")
        .expect("pc-route");
    for row in rows {
        let note = required(row, "note")?;
        if !required(row, "live")?.truthy() || *note == Null {
            continue;
        }
        let resource = required(note, "resource")?;
        if *resource == Null {
            continue;
        }
        hashable(resource)?;
        let index = LANES
            .iter()
            .position(|(name, _, _)| matches!(resource, Value::String(text) if text == name))
            .ok_or_else(|| ProjectionError {
                code: "KEYERROR",
                message: match resource {
                    Value::String(name) => repr(name),
                    _ => py_str(Some(resource)),
                },
            })?;
        let push = |list: &mut Vec<Value>, unique: bool| -> Outcome<()> {
            let id = required(row, "runId")?;
            if list.len() < ROUTER_PROJECTED && (!unique || !list.contains(id)) {
                list.push(id.clone());
            }
            Ok(())
        };
        match required(note, "phase")? {
            Value::String(phase) if phase == "running" => push(&mut holders[index], false)?,
            Value::String(phase) if phase == "waiting" => push(&mut waiting[index], false)?,
            _ => {}
        }
        if LANES[index].0.starts_with("pc-lane-") {
            push(&mut holders[route], true)?;
        }
    }
    let mut lanes = Object(vec![]);
    for (((_, name, capacity), held), queued) in LANES.into_iter().zip(holders).zip(waiting) {
        lanes.set(
            name,
            Value::object(vec![
                ("capacity", Value::integer(capacity)),
                ("holders", Array(held)),
                ("waiting", Array(queued)),
            ]),
        );
    }
    Ok(lanes)
}

// telemetry_router_projection.py: def _router_queued(row)
pub fn router_queued(row: &Value) -> Outcome<bool> {
    Ok(required(row, "live")?.truthy()
        && matches!(required(row, "state")?, Value::String(state) if matches!(state.as_str(), Some("waiting") | Some("admitting"))))
}

// telemetry_router_projection.py: def _pipeline_rows(observation, now)
fn seconds_left(until: &Value, now: f64) -> Outcome<Value> {
    let time = match until {
        Null => return Ok(Null),
        Float(n) => *n,
        Bool(b) => f64::from(*b),
        Value::Integer(n) => integer_float(n).map_err(|_| StatsError::OverflowError)?,
        _ => {
            return Err(StatsError::TypeError(format!(
                "unsupported operand type(s) for -: '{}' and 'float'",
                type_name(until)
            ))
            .into())
        }
    };
    let seconds = (time - now).max(0.0);
    if seconds == 0.0 {
        return Ok(Float(0.0));
    }
    Ok(Float(
        format!("{seconds:.1}").parse().expect("rounded seconds"),
    ))
}

// telemetry_router_projection.py: def _pipeline_rows(observation, now)
pub fn pipeline_rows(observation: &Value, now: f64) -> Outcome<Vec<Value>> {
    let mut result = Vec::new();
    let rows = required(observation, "rows")?;
    if matches!(rows, Object(_)) {
        panic!("KeyError: slice(None, {ROUTER_PROJECTED}, None)");
    }
    for row in records(rows)?.iter().take(ROUTER_PROJECTED) {
        let note = required(row, "note")?;
        let mut recorded = required(row, "recordedUnix")?;
        if *recorded == Null {
            recorded = required(row, "startedUnix")?;
        }
        let note = if note.truthy() {
            record(note)?;
            note
        } else {
            &Null
        };
        result.push(Value::object(vec![
            ("runId", required(row, "runId")?.clone()),
            ("status", required(row, "state")?.clone()),
            ("stage", required(row, "stage")?.clone()),
            ("host", required(row, "host")?.clone()),
            ("client", required(row, "client")?.clone()),
            ("live", required(row, "live")?.clone()),
            ("layout", required(row, "layout")?.clone()),
            (
                "recoveryRequired",
                required(row, "recoveryRequired")?.clone(),
            ),
            ("ageSeconds", age(recorded, now).map_or(Null, Float)),
            ("resource", get(note, "resource").clone()),
            ("secondsLeft", seconds_left(get(note, "untilUnix"), now)?),
        ]));
    }
    Ok(result)
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
fn keys_match(marker: &Value, router: bool) -> bool {
    let Object(items) = marker else { return false };
    items.len() == if router { 5 } else { 3 }
        && ["kind", "started_unix", "input_sha256"]
            .into_iter()
            .all(|key| marker.contains_key(key))
        && (!router || (marker.contains_key("operation") && marker.contains_key("runId")))
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
fn marker_start(marker: &Value, now: f64) -> Option<f64> {
    if get(marker, "kind") != &s("codemode.nisi.pending.v1") {
        return None;
    }
    finite_number(get(marker, "started_unix"), f64::NEG_INFINITY, now + 5.0)
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
fn owner(marker: &Value, now: f64) -> Option<(&str, f64)> {
    let started = marker_start(marker, now)?;
    if keys_match(marker, false) {
        return Some(("anonymous (legacy)", started));
    }
    if !keys_match(marker, true) {
        return None;
    }
    let id = marker.get("runId")?.as_str()?;
    ((1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')))
    .then_some((id, started))
}

// telemetry_router_projection.py: def _marker_attribution(marker, live_ids, now)
fn valid_marker_digest(marker: &Value) -> bool {
    get(marker, "input_sha256").as_str().is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

// telemetry_router_projection.py: def _anonymous_legacy_marker(marker, now)
fn anonymous_legacy_marker(marker: &Value, now: f64) -> bool {
    keys_match(marker, false) && valid_marker_digest(marker) && marker_start(marker, now).is_some()
}

// telemetry_router_projection.py: def _marker_attribution(marker, live_ids, now)
pub fn marker_attribution<'a>(
    marker: &'a Value,
    live_ids: &HashSet<String>,
    now: f64,
) -> Option<&'a str> {
    let (child, _) = owner(marker, now)?;
    if !matches!(marker.get("operation"), Some(Value::String(op)) if matches!(op.as_str(), Some("draft") | Some("review") | Some("answer")))
    {
        return None;
    }
    if !valid_marker_digest(marker) {
        return None;
    }
    [".draft", ".review", ".mac-return", ".answer"]
        .into_iter()
        .filter_map(|suffix| child.strip_suffix(suffix))
        .find(|id| live_ids.contains(*id))
}

// telemetry_router_projection.py: def _pipeline_initial()
pub fn pipeline_initial() -> (Value, Value) {
    let steps = STEPS
        .into_iter()
        .map(|(id, label)| {
            Value::object(vec![
                ("id", s(id)),
                ("label", s(label)),
                ("state", s("pending")),
            ])
        })
        .collect();
    let pipeline = Value::object(vec![
        ("runId", Null),
        ("status", s("unknown")),
        ("stage", Null),
        ("recoveryRequired", Bool(false)),
        ("pendingMarkerObserved", Bool(false)),
        ("ageSeconds", Null),
        ("pendingMarkerAgeSeconds", Null),
        ("pendingMarkerOwner", Null),
        ("pendingMarkerAttributedTo", Null),
        ("pendingMarkerForeign", Bool(false)),
        ("pendingMarkerUnreadable", Bool(false)),
        ("queuePhase", Null),
        ("queueResource", Null),
        ("steps", Array(steps)),
        (
            "usage",
            Value::object(vec![
                ("inputTokens", Null),
                ("outputTokens", Null),
                ("totalTokens", Null),
            ]),
        ),
        ("authorModel", Null),
        ("reviewerModel", Null),
        ("pipelines", Array(vec![])),
    ]);
    let source = Value::object(vec![
        ("id", s("pipeline-router")),
        ("label", s("Pipeline")),
        ("state", s("unavailable")),
        ("ageSeconds", Null),
        ("detail", s("Router state unavailable")),
    ]);
    (pipeline, source)
}

// telemetry_router_projection.py: def _pipeline_marker(pipeline, source, primary, marker, live_ids, now)
pub fn pipeline_marker(
    pipeline: &mut Value,
    source: &mut Value,
    primary: &Value,
    marker: &Value,
    live_ids: &HashSet<String>,
    now: f64,
) -> Outcome<()> {
    pipeline.set("pendingMarkerObserved", Bool(true));
    if owner(marker, now).is_some_and(|(_, started)| now - started == f64::INFINITY) {
        return Err(ProjectionError {
            code: "OVERFLOWERROR",
            message: "cannot convert float infinity to integer".into(),
        });
    }
    let Object(facts) = &mut pending_marker_facts(marker, now) else {
        unreachable!()
    };
    for (key, value) in facts.drain(..) {
        pipeline.set(&key, value);
    }
    if let Some(id) = marker_attribution(marker, live_ids, now) {
        pipeline.set("pendingMarkerAttributedTo", s(id));
        source.set(
            "detail",
            Value::string(format!("Nisi call in flight for live route {id}")),
        );
    } else {
        pipeline.set("recoveryRequired", Bool(true));
        let foreign = !(anonymous_legacy_marker(marker, now)
            && *primary != Null
            && *required(primary, "layout")? == s("legacy"));
        pipeline.set("pendingMarkerForeign", Bool(foreign));
        if !matches!(required(pipeline, "status")?, Value::String(name) if matches!(name.as_str(), Some("unknown") | Some("stale") | Some("installing") | Some("queued")))
        {
            pipeline.set("status", s("recovery-required"));
        }
        source.set(
            "detail",
            s("Nisi pending marker exists; recovery state is unresolved"),
        );
    }
    Ok(())
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
pub fn pending_marker_facts(marker: &Value, now: f64) -> Value {
    let (seconds, name) = owner(marker, now).map_or((Null, Null), |(id, started)| {
        (
            Value::Integer(PyInt::from_f64((now - started).max(0.0).trunc()).lexeme()),
            s(id),
        )
    });
    Value::object(vec![
        ("pendingMarkerAgeSeconds", seconds),
        ("pendingMarkerOwner", name),
    ])
}

// telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
pub fn mark_live_route(pipeline: &mut Value, source: &mut Value, mode: &Value) -> Outcome<()> {
    if let Err(StatsError::AttributeError(message)) = record(mode) {
        panic!("AttributeError: {message}");
    }
    if get(mode, "state") != &s("processing")
        || !get(pipeline, "runId").truthy()
        || !crate::fleet_state::equal(get(mode, "routeId"), get(pipeline, "runId"))
        || !matches!(pipeline.get("status"), Some(Value::String(name)) if matches!(name.as_str(), Some("recovery-required") | Some("unresolved")))
    {
        return Ok(());
    }
    let foreign = get(pipeline, "pendingMarkerForeign") == &Bool(true);
    pipeline.set("status", s("running"));
    pipeline.set("recoveryRequired", Bool(foreign));
    pipeline.set("liveOwnerVerified", Bool(true));
    let Object(fields) = pipeline else {
        unreachable!()
    };
    let (_, steps) = fields
        .iter_mut()
        .find(|(name, _)| name == "steps")
        .ok_or(StatsError::KeyError("steps"))?;
    if let Array(steps) = steps {
        for step in steps {
            if *required(step, "state")? == s("blocked") && !foreign {
                step.set("state", s("active"));
            }
        }
    } else {
        records(steps)?;
    }
    let mut detail = crate::json::PyStr::from(
        "Live route; its run lock (legacy: owner lock and work process) was verified",
    );
    let attributed = get(pipeline, "pendingMarkerAttributedTo");
    if attributed.truthy() {
        detail.push_str("; Nisi call in flight for live route ");
        detail.append(&crate::mem_guard_common::py_unicode(Some(attributed)));
    }
    if foreign {
        detail.push_str("; a Nisi pending marker belongs to no live route");
    }
    if get(pipeline, "pendingMarkerUnreadable").truthy() {
        source.set("state", s("error"));
        detail.push_str("; Nisi marker invalid or unreadable");
    } else {
        source.set("state", s("live"));
        source.set("observationAgeSeconds", Float(0.0));
    }
    source.set("detail", Value::string(detail));
    Ok(())
}
