use crate::json::Value;
use crate::telemetry_inventory::{
    lmstudio_route, native_api_endpoint, parse_api, valid_model_id, API_PORT_ENV,
};
use crate::telemetry_records::{text, TelemetryError};
use std::collections::HashSet;

pub enum FetchError {
    Timeout,
    Refused,
    NonJson,
    Oversize,
    Os,
    Other,
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn spread(row: &Value, extras: Vec<(&str, Value)>) -> Value {
    let mut copy = row.clone();
    for (key, value) in extras {
        copy.set(key, value);
    }
    copy
}

// telemetry_inventory.py: def _parse_api(payload: dict[str, Any], now: float) -> list[dict[str, Any]]
fn incomplete_api_message(payload: &Value) -> &'static str {
    let exceeds = "Local inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count";
    let invalid_row = "Local inventory incomplete: invalid model row; this source cannot establish the loaded count";
    let invalid_id = "Local inventory incomplete: invalid or duplicate model identifier; this source cannot establish the loaded count";
    let Some(Value::Array(entries)) = payload.get("models") else {
        return invalid_id;
    };
    if entries.len() > 256 {
        return exceeds;
    }
    let mut seen = HashSet::new();
    for item in entries {
        if !matches!(item, Value::Object(_)) {
            return invalid_row;
        }
        let Some(candidate) = text(item.get("key"), 160).or_else(|| text(item.get("id"), 160))
        else {
            return invalid_id;
        };
        if !valid_model_id(&candidate) || !seen.insert(candidate) {
            return invalid_id;
        }
    }
    invalid_id
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn distinct_ids(rows: &Value) -> usize {
    let Value::Array(items) = rows else {
        return 0;
    };
    let mut seen = HashSet::new();
    for item in items {
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            seen.insert(id);
        }
    }
    seen.len()
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn listed_models(payload: &Value) -> usize {
    match payload.get("models") {
        Some(Value::Array(items)) => items.len(),
        _ => 0,
    }
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn endpoint_port(endpoint: &Value) -> i128 {
    match endpoint.get("port") {
        Some(Value::Integer(lexeme)) => lexeme.parse::<i128>().unwrap_or(0),
        _ => 0,
    }
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn verified_listener(listener: Option<&Value>) -> Value {
    let Some(Value::Array(items)) = listener else {
        return Value::Null;
    };
    if items.len() != 3 {
        return Value::Null;
    }
    Value::object(vec![
        ("pid", items.first().cloned().unwrap_or(Value::Null)),
        ("kind", items.get(1).cloned().unwrap_or(Value::Null)),
        ("executable", items.get(2).cloned().unwrap_or(Value::Null)),
    ])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn absorb_rows(models_by_id: &mut Value, rows: &Value) {
    let Value::Array(items) = rows else {
        return;
    };
    if !matches!(models_by_id, Value::Object(_)) {
        return;
    }
    for item in items {
        if let Some(id) = item.get("id").and_then(Value::as_pystr) {
            models_by_id.set(id.clone(), item.clone());
        }
    }
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
pub fn collect_lmstudio_inventory(
    sampled: f64,
    sources: &mut Vec<Value>,
    models_by_id: &mut Value,
    lms_status: Option<&Value>,
    raw_port_env: Option<&str>,
    listener: &mut dyn FnMut(i128) -> Option<Value>,
    http: &mut dyn FnMut(&Value) -> Result<Value, FetchError>,
) {
    let endpoint = match native_api_endpoint(raw_port_env, lms_status) {
        Ok(endpoint) => endpoint,
        Err(TelemetryError(_)) => {
            sources.push(Value::object(vec![
                ("id", Value::string("lmstudio-api")),
                ("label", Value::string("LM Studio inventory")),
                ("state", Value::string("error")),
                ("ageSeconds", Value::Null),
                ("endpoint", Value::Null),
                ("endpointConfigured", Value::Bool(true)),
                ("portSource", Value::string("env")),
                ("route", Value::string("unknown")),
                ("via", Value::Null),
                (
                    "detail",
                    Value::string(
                        "AGIW_LMSTUDIO_API_PORT must be a decimal TCP port from 1 to 65535; native inventory was not sampled and no other port was tried",
                    ),
                ),
            ]));
            return;
        }
    };
    let port = endpoint_port(&endpoint);
    let prior = if lms_status.is_some() {
        listener(port)
    } else {
        None
    };
    let (route, why) = match prior.as_ref() {
        Some(Value::Array(items)) if items.len() >= 2 => {
            lmstudio_route(port, lms_status, prior.as_ref())
        }
        Some(Value::Array(_)) | Some(_) => (
            "unknown".to_string(),
            "local listener owner is unidentified; inventory identity cannot be told".to_string(),
        ),
        None => lmstudio_route(port, lms_status, None),
    };
    let host = endpoint.get("host").and_then(Value::as_str).unwrap_or("");
    let port_text = match endpoint.get("port") {
        Some(Value::Integer(lexeme)) => lexeme.as_str(),
        _ => "0",
    };
    let endpoint_text = format!("{host}:{port_text}");
    let port_source = endpoint
        .get("portSource")
        .and_then(Value::as_str)
        .unwrap_or("");
    let where_text = match port_source {
        "env" => API_PORT_ENV.to_string(),
        "lms" => "lms server status".to_string(),
        "default" => format!("legacy default; set {API_PORT_ENV} or start lms"),
        other => other.to_string(),
    };
    let row = Value::object(vec![
        ("id", Value::string("lmstudio-api")),
        ("label", Value::string("LM Studio inventory")),
        ("endpoint", Value::string(endpoint_text)),
        ("endpointConfigured", Value::Bool(port_source == "env")),
        ("portSource", Value::string(port_source)),
        ("route", Value::string(route.clone())),
        ("via", Value::Null),
    ]);
    let mut suffix = format!(" at {host}:{port_text} (port from {where_text}); {why}");
    if lms_status.is_some()
        && lms_status.and_then(|status| status.get("running")) == Some(&Value::Bool(false))
    {
        suffix.push_str("; lms reported its server stopped");
    }
    if route == "unknown" {
        sources.push(spread(
            &row,
            vec![
                ("state", Value::string("unavailable")),
                ("ageSeconds", Value::Null),
                (
                    "detail",
                    Value::string(format!(
                        "Inventory not sampled: endpoint identity unknown{suffix}"
                    )),
                ),
            ],
        ));
        return;
    }
    let payload = match http(&endpoint) {
        Ok(payload) => payload,
        Err(FetchError::Timeout) => {
            sources.push(spread(
                &row,
                vec![
                    ("state", Value::string("unavailable")),
                    ("ageSeconds", Value::Null),
                    ("reasonCode", Value::string("timeout")),
                    (
                        "detail",
                        Value::string(format!("Local inventory timed out or unavailable{suffix}")),
                    ),
                ],
            ));
            return;
        }
        Err(error) => {
            let reason = match error {
                FetchError::Timeout => "timeout",
                FetchError::Refused => "refused",
                FetchError::NonJson => "non_json",
                FetchError::Oversize => "oversize",
                FetchError::Os => "read_error",
                FetchError::Other => "schema_invalid",
            };
            sources.push(spread(
                &row,
                vec![
                    ("state", Value::string("error")),
                    ("ageSeconds", Value::Null),
                    ("reasonCode", Value::string(reason)),
                    (
                        "detail",
                        Value::string(format!("Local inventory invalid or unavailable{suffix}")),
                    ),
                ],
            ));
            return;
        }
    };
    if !matches!(payload, Value::Object(_)) {
        sources.push(spread(
            &row,
            vec![
                ("state", Value::string("error")),
                ("ageSeconds", Value::Null),
                ("reasonCode", Value::string("schema_invalid")),
                (
                    "detail",
                    Value::string(format!("Local inventory invalid or unavailable{suffix}")),
                ),
            ],
        ));
        return;
    }
    let api_rows = match parse_api(&payload, sampled) {
        Ok(rows) => rows,
        Err(TelemetryError("_INCOMPLETEINVENTORYERROR")) => {
            let detail = format!("{}{suffix}", incomplete_api_message(&payload));
            sources.push(spread(
                &row,
                vec![
                    ("state", Value::string("error")),
                    ("ageSeconds", Value::Null),
                    ("modelsComplete", Value::Bool(false)),
                    ("detail", Value::string(detail)),
                ],
            ));
            return;
        }
        Err(TelemetryError(_)) => {
            sources.push(spread(
                &row,
                vec![
                    ("state", Value::string("error")),
                    ("ageSeconds", Value::Null),
                    ("reasonCode", Value::string("schema_invalid")),
                    (
                        "detail",
                        Value::string(format!("Local inventory invalid or unavailable{suffix}")),
                    ),
                ],
            ));
            return;
        }
    };
    let again = listener(port);
    if again != prior {
        sources.push(spread(
            &row,
            vec![
                ("state", Value::string("unavailable")),
                ("ageSeconds", Value::Null),
                ("route", Value::string("unknown")),
                ("via", Value::Null),
                ("label", Value::string("LM Studio inventory")),
                (
                    "detail",
                    Value::string(
                        "Local listener changed during inventory read; response discarded",
                    ),
                ),
            ],
        ));
        return;
    }
    if route == "direct" {
        let identity = verified_listener(prior.as_ref());
        let models_complete = distinct_ids(&api_rows) == listed_models(&payload);
        sources.push(spread(
            &row,
            vec![
                ("state", Value::string("live")),
                ("ageSeconds", Value::Float(0.0)),
                ("verifiedListener", identity),
                ("modelsComplete", Value::Bool(models_complete)),
                (
                    "detail",
                    Value::string(format!("Local model inventory sampled{suffix}")),
                ),
            ],
        ));
        absorb_rows(models_by_id, &api_rows);
        return;
    }
    sources.push(spread(
        &row,
        vec![
            ("state", Value::string("recorded")),
            ("ageSeconds", Value::Float(0.0)),
            (
                "detail",
                Value::string(format!(
                    "Proxy responded; Mac residency and loaded count remain unknown{suffix}"
                )),
            ),
        ],
    ));
}
