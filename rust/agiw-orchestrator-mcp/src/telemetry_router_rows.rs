use crate::json::Value;
use crate::telemetry::valid_active_route;
use crate::telemetry_router_projection::{record_host, ProjectionError};

pub type Outcome<T> = Result<T, ProjectionError>;

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn router_code(code: &Value) -> bool {
    let Some(text) = code.as_str() else {
        return false;
    };
    let Some((first, rest)) = text.as_bytes().split_first() else {
        return false;
    };
    rest.len() <= 63
        && first.is_ascii_uppercase()
        && rest
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
pub fn router_row(
    run_id: Option<&str>,
    layout: &str,
    record: Option<&Value>,
    readable: bool,
    per_run: bool,
) -> Outcome<Value> {
    let validated = match record {
        Some(active @ Value::Object(_)) => valid_active_route(active, per_run),
        _ => None,
    };
    let evidence = if validated.is_some() {
        record
            .and_then(|active| active.get("checkpoint"))
            .filter(|checkpoint| matches!(checkpoint, Value::Object(_)) && checkpoint.truthy())
            .and_then(|checkpoint| checkpoint.get("evidence"))
    } else {
        None
    };
    let evidence_dict = matches!(evidence, Some(Value::Object(_)));
    let raw_code = if evidence_dict
        && record
            .and_then(|active| active.get("stage"))
            .and_then(Value::as_str)
            == Some("incomplete")
    {
        evidence.and_then(|value| value.get("code"))
    } else {
        None
    };
    let code = raw_code
        .filter(|value| router_code(value))
        .cloned()
        .unwrap_or(Value::Null);
    let recovery_required = evidence_dict
        && evidence.and_then(|value| value.get("recoveryRequired")) == Some(&Value::Bool(true));
    let run_id_value = match &validated {
        Some((id, _, _)) => Value::string(id.as_str()),
        None => match run_id {
            Some(id) => Value::string(id),
            None => Value::Null,
        },
    };
    let (started_unix, recorded_unix) = match &validated {
        Some((_, started, recorded)) => (Value::Float(*started), Value::Float(*recorded)),
        None => (Value::Null, Value::Null),
    };
    let field = |key: &str| {
        record
            .and_then(|active| active.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let present = validated.is_some();
    let host = if let (true, Some(active)) = (present, record) {
        record_host(active)?
    } else {
        Value::Null
    };
    Ok(Value::object(vec![
        ("runId", run_id_value),
        ("layout", Value::string(layout)),
        (
            "inputSha256",
            if present {
                field("inputSha256")
            } else {
                Value::Null
            },
        ),
        ("stage", if present { field("stage") } else { Value::Null }),
        (
            "sequence",
            if present {
                field("sequence")
            } else {
                Value::Null
            },
        ),
        ("startedUnix", started_unix),
        ("recordedUnix", recorded_unix),
        ("recoveryRequired", Value::Bool(recovery_required)),
        ("code", code),
        ("host", host),
        ("readable", Value::Bool(readable)),
        ("valid", Value::Bool(present)),
        ("read", Value::Bool(true)),
        (
            "runLock",
            if present && per_run {
                field("runLock")
            } else {
                Value::Null
            },
        ),
        ("live", Value::Bool(false)),
        ("lock", Value::Null),
        ("lockHeld", Value::Bool(false)),
        ("lockBound", Value::Bool(false)),
        ("stalled", Value::Bool(false)),
        ("state", Value::Null),
        ("note", Value::Null),
        ("client", Value::Null),
        ("collision", Value::Bool(false)),
        ("operation", Value::Null),
        ("pid", Value::Null),
        ("archived", Value::Bool(false)),
        ("evidence", Value::Null),
        ("_record", record.cloned().unwrap_or(Value::Null)),
    ]))
}

// telemetry.py: def _per_run_row(run_id: str, record: dict[str, Any] | None, readable: bool)
pub fn per_run_row(run_id: &str, record: Option<&Value>, readable: bool) -> Outcome<Value> {
    let mut row = router_row(Some(run_id), "per-run", record, readable, true)?;
    if record.is_some() && row.get("valid").is_some_and(|valid| !valid.truthy()) {
        row.set("readable", Value::Bool(false));
    }
    if row.get("runId").and_then(Value::as_str) != Some(run_id) {
        row = router_row(Some(run_id), "per-run", None, false, true)?;
    }
    Ok(row)
}
