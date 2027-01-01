use crate::inference_stats::{required, type_name, StatsError};
use crate::json::Value::{self, Array, Bool, Float, Null, Object};
use crate::python_sum::integer_float;
use crate::telemetry_records::finite;
use crate::telemetry_router_projection::{router_queued, ProjectionError, ROUTER_PROJECTED};

const MAX_AGE: f64 = 300.0;

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn seconds_left(until: &Value, now: f64) -> Result<Value, ProjectionError> {
    let time = match until {
        Float(number) => *number,
        Bool(flag) => f64::from(*flag),
        Value::Integer(number) => integer_float(number).map_err(|_| StatsError::OverflowError)?,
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
    if !seconds.is_finite() {
        return Ok(Float(seconds));
    }
    Ok(Float(format!("{seconds:.1}").parse().unwrap_or(seconds)))
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn row_counts_ok(row: &Value, now: f64) -> Result<bool, ProjectionError> {
    let state = required(row, "state")?;
    if matches!(
        state.as_str(),
        Some("unreadable" | "unverified" | "changing")
    ) {
        return Ok(false);
    }
    let live = required(row, "live")?;
    let evidence = row.get("lockBound") == Some(&Bool(true))
        || row.get("pid").is_some_and(|pid| *pid != Null)
        || (row.get("layout").and_then(Value::as_str) == Some("note")
            && row.get("lockHeld") == Some(&Bool(true)));
    if live.truthy() && evidence {
        return Ok(true);
    }
    let recorded = row.get("recordedUnix").unwrap_or(const { &Null });
    if !finite(recorded) {
        return Ok(false);
    }
    let time = match recorded {
        Float(number) => *number,
        Value::Integer(number) => integer_float(number).map_err(|_| StatsError::OverflowError)?,
        _ => return Ok(false),
    };
    let delta = now - time;
    Ok((-2.0..=MAX_AGE).contains(&delta))
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn run_id_collisions(observation: &Value) -> Result<Value, ProjectionError> {
    let found = observation.get("collisions").unwrap_or(const { &Null });
    if !found.truthy() {
        return Ok(Array(Vec::new()));
    }
    match found {
        Array(items) => Ok(Array(items.clone())),
        Object(pairs) => Ok(Array(
            pairs
                .iter()
                .map(|(key, _)| Value::String(key.clone()))
                .collect(),
        )),
        Value::String(text) => match text.as_str() {
            Some(text) => Ok(Array(
                text.chars()
                    .map(|ch| Value::string(ch.to_string()))
                    .collect(),
            )),
            None => Err(StatsError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(found)
            ))
            .into()),
        },
        _ => Err(
            StatsError::TypeError(format!("'{}' object is not iterable", type_name(found))).into(),
        ),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn projection_rows(rows: &Value) -> Result<Vec<Value>, ProjectionError> {
    match rows {
        Array(items) => Ok(items.clone()),
        Object(pairs) => Ok(pairs
            .iter()
            .map(|(key, _)| Value::String(key.clone()))
            .collect()),
        Value::String(text) => match text.as_str() {
            Some(text) => Ok(text
                .chars()
                .map(|ch| Value::string(ch.to_string()))
                .collect()),
            None => Err(StatsError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(rows)
            ))
            .into()),
        },
        _ => Err(
            StatsError::TypeError(format!("'{}' object is not iterable", type_name(rows))).into(),
        ),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
pub fn router_projection(
    observation: &Value,
    now: f64,
    namespace_initialized: bool,
) -> Result<Value, ProjectionError> {
    router_projection_with(observation, now, || namespace_initialized)
}

// telemetry.py: def _router_projection(observation, now)
pub(crate) fn router_projection_with(
    observation: &Value,
    now: f64,
    namespace_initialized: impl FnOnce() -> bool,
) -> Result<Value, ProjectionError> {
    let rows = projection_rows(required(observation, "rows")?)?;
    let mut active = Vec::new();
    let mut queued = Vec::new();
    let mut running = 0i128;
    let mut unresolved = 0i128;
    for row in &rows {
        if router_queued(row)? {
            let raw_note = required(row, "note")?;
            let empty = Object(Vec::new());
            let note = if raw_note.truthy() {
                if !matches!(raw_note, Object(_)) {
                    return Err(StatsError::AttributeError(format!(
                        "'{}' object has no attribute 'get'",
                        type_name(raw_note)
                    ))
                    .into());
                }
                raw_note
            } else {
                &empty
            };
            let until = note.get("untilUnix").unwrap_or(const { &Null });
            queued.push(Value::object(vec![
                ("runId", required(row, "runId")?.clone()),
                ("phase", required(row, "state")?.clone()),
                ("resource", note.get("resource").cloned().unwrap_or(Null)),
                ("step", note.get("step").cloned().unwrap_or(Null)),
                ("sinceUnix", note.get("sinceUnix").cloned().unwrap_or(Null)),
                ("untilUnix", until.clone()),
                (
                    "secondsLeft",
                    if *until == Null {
                        Null
                    } else {
                        seconds_left(until, now)?
                    },
                ),
                ("client", required(row, "client")?.clone()),
                ("host", required(row, "host")?.clone()),
                ("stage", required(row, "stage")?.clone()),
            ]));
        } else {
            let held = required(row, "lockHeld");
            let mut item = Value::object(vec![
                ("runId", required(row, "runId")?.clone()),
                ("state", required(row, "state")?.clone()),
                ("stage", required(row, "stage")?.clone()),
                ("host", required(row, "host")?.clone()),
                ("client", required(row, "client")?.clone()),
                ("live", required(row, "live")?.clone()),
                ("layout", required(row, "layout")?.clone()),
                ("processVerified", Bool(*required(row, "pid")? != Null)),
                (
                    "recoveryRequired",
                    required(row, "recoveryRequired")?.clone(),
                ),
            ]);
            let held = held?;
            item.set(
                "lockHeld",
                if held.truthy() {
                    Bool(!required(row, "live")?.truthy())
                } else {
                    held.clone()
                },
            );
            item.set("collision", required(row, "collision")?.clone());
            if required(row, "live")?.truthy() {
                running += 1;
            } else if !matches!(
                (
                    required(row, "layout")?.as_str(),
                    required(row, "state")?.as_str()
                ),
                (_, Some("changing")) | (Some("legacy"), Some("unverified"))
            ) {
                unresolved += 1;
            }
            active.push(item);
        }
    }
    let active_count = active.len();
    let queued_count = queued.len();
    let counts_fit = active_count <= ROUTER_PROJECTED && queued_count <= ROUTER_PROJECTED;
    let mut complete = !required(observation, "error")?.truthy();
    if complete {
        complete =
            !required(observation, "truncated")?.truthy() && namespace_initialized() && counts_fit;
    }
    if complete {
        for row in &rows {
            if !row_counts_ok(row, now)? {
                complete = false;
                break;
            }
        }
    }
    let lanes = required(observation, "lanes")?.clone();
    let admission = required(observation, "admission")?.clone();
    let install = required(observation, "install")?.clone();
    let collisions = run_id_collisions(observation)?;
    let truncated = required(observation, "truncated")?;
    let runs_truncated = if truncated.truthy() {
        truncated.clone()
    } else {
        Bool(active_count > ROUTER_PROJECTED || queued_count > ROUTER_PROJECTED)
    };
    Ok(Value::object(vec![
        (
            "activeRuns",
            Array(active.into_iter().take(ROUTER_PROJECTED).collect()),
        ),
        (
            "queuedRuns",
            Array(queued.into_iter().take(ROUTER_PROJECTED).collect()),
        ),
        ("lanes", lanes),
        (
            "runCounts",
            Value::object(vec![
                ("running", Value::integer(running)),
                ("queued", Value::integer(queued_count as i128)),
                ("unresolved", Value::integer(unresolved)),
            ]),
        ),
        ("runCountsComplete", Bool(complete)),
        ("admission", admission),
        ("install", install),
        ("runIdCollisions", collisions),
        ("runsTruncated", runs_truncated),
    ]))
}
