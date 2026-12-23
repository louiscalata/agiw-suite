use crate::json::{PyStr, Value};
use crate::telemetry_records::{
    finite, integer, metadata_label, text, TelemetryError, MAX_EXACT_INT,
};
use std::collections::{HashMap, HashSet};

pub const API_HOST: &str = "127.0.0.1";
pub const API_PORT: i128 = 1234;
pub const API_PORT_ENV: &str = "AGIW_LMSTUDIO_API_PORT";

// telemetry_inventory.py: def _parse_api(payload: dict[str, Any], now: float) -> list[dict[str, Any]]
pub(crate) fn valid_model_id(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    (1..=160).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'/' | b'+' | b'-')
        })
}

// telemetry_inventory.py: def _parse_lms_server_status(value: Any) -> dict[str, Any]
pub fn parse_lms_server_status(value: &Value) -> Result<Value, TelemetryError> {
    let Value::Object(_) = value else {
        return Err(TelemetryError("VALUEERROR"));
    };
    let Some(Value::Integer(port_lexeme)) = value.get("port") else {
        return Err(TelemetryError("VALUEERROR"));
    };
    let port = port_lexeme
        .parse::<i128>()
        .map_err(|_| TelemetryError("VALUEERROR"))?;
    if !(1..=65535).contains(&port) {
        return Err(TelemetryError("VALUEERROR"));
    }
    let running = match value.get("running") {
        None | Some(Value::Null) => Value::Null,
        Some(value @ Value::Bool(_)) => value.clone(),
        Some(_) => return Err(TelemetryError("VALUEERROR")),
    };
    Ok(Value::object(vec![
        ("port", Value::integer(port)),
        ("running", running),
    ]))
}

// telemetry_inventory.py: def _native_api_endpoint(lms_status: dict[str, Any] | None = None) -> dict[str, Any]
pub fn native_api_endpoint(
    raw_environment: Option<&str>,
    lms_status: Option<&Value>,
) -> Result<Value, TelemetryError> {
    if let Some(raw) = raw_environment {
        let valid = (1..=5).contains(&raw.len())
            && raw.as_bytes()[0].is_ascii_digit()
            && raw.as_bytes()[0] != b'0'
            && raw.bytes().all(|byte| byte.is_ascii_digit());
        let port = raw.parse::<i128>().ok();
        if !valid || port.is_none_or(|number| number > 65535) {
            return Err(TelemetryError("VALUEERROR"));
        }
        return Ok(Value::object(vec![
            ("host", Value::string(API_HOST)),
            (
                "port",
                Value::integer(port.expect("validated decimal port")),
            ),
            ("portSource", Value::string("env")),
        ]));
    }
    if let Some(status @ Value::Object(_)) = lms_status {
        if let Some(port @ Value::Integer(_)) = status.get("port") {
            return Ok(Value::object(vec![
                ("host", Value::string(API_HOST)),
                ("port", port.clone()),
                ("portSource", Value::string("lms")),
            ]));
        }
    }
    Ok(Value::object(vec![
        ("host", Value::string(API_HOST)),
        ("port", Value::integer(API_PORT)),
        ("portSource", Value::string("default")),
    ]))
}

// telemetry_inventory.py: def _lmstudio_route(port: int, lms_status: dict[str, Any] | None, listener: tuple | None) -> tuple[str, str]
pub fn lmstudio_route(
    port: i128,
    lms_status: Option<&Value>,
    listener: Option<&Value>,
) -> (String, String) {
    let Some(Value::Array(listener)) = listener else {
        return (
            "unknown".to_string(),
            "local listener owner is unidentified; inventory identity cannot be told".to_string(),
        );
    };
    let owner = listener.get(1).expect("listener has an owner field");
    if owner != &Value::string("lmstudio") {
        return (
            "unknown".to_string(),
            "local listener owner is unidentified; inventory identity cannot be told".to_string(),
        );
    }
    let own = lms_status.and_then(|status| match status {
        Value::Object(_) => status.get("port"),
        _ => None,
    });
    if own == Some(&Value::integer(port))
        && lms_status.and_then(|status| status.get("running")) == Some(&Value::Bool(true))
    {
        return (
            "direct".to_string(),
            format!(
                "read directly from LM Studio's own port {port} (fresh lms server status and listener owner)"
            ),
        );
    }
    (
        "unknown".to_string(),
        "fresh lms server status and local listener ownership do not establish a running LM Studio endpoint"
            .to_string(),
    )
}

// telemetry_inventory.py: def _api_model_metadata(item: dict[str, Any]) -> dict[str, Any]
pub fn api_model_metadata(item: &Value) -> Value {
    let Value::Object(_) = item else {
        panic!("model metadata annotation violated")
    };
    let empty = Value::Object(Vec::new());
    let quantization = match item.get("quantization") {
        Some(value @ Value::Object(_)) => value,
        _ => &empty,
    };
    let capabilities = match item.get("capabilities") {
        Some(value @ Value::Object(_)) => value,
        _ => &empty,
    };
    let reasoning = capabilities.get("reasoning");
    let options = match reasoning {
        Some(Value::Object(_)) => match reasoning.and_then(|value| value.get("allowed_options")) {
            Some(Value::Array(items)) => Value::Array(
                items
                    .iter()
                    .take(16)
                    .filter_map(|value| metadata_label(Some(value), 32).map(Value::string))
                    .collect(),
            ),
            _ => Value::Null,
        },
        _ => Value::Null,
    };
    let raw_instances = item.get("loaded_instances");
    let loaded_instances = match raw_instances {
        Some(Value::Array(instances)) => {
            let mut projected = Vec::new();
            for raw in instances.iter().take(16) {
                let Value::Object(_) = raw else {
                    continue;
                };
                let instance_id =
                    text(raw.get("id"), 160).or_else(|| text(raw.get("identifier"), 160));
                let Some(instance_id) = instance_id.filter(|identifier| valid_model_id(identifier))
                else {
                    continue;
                };
                let config = match raw.get("config") {
                    Some(value @ Value::Object(_)) => value,
                    _ => &empty,
                };
                projected.push(Value::object(vec![
                    ("id", Value::string(instance_id)),
                    (
                        "context",
                        integer(config.get("context_length"), 1, MAX_EXACT_INT)
                            .map_or(Value::Null, Value::integer),
                    ),
                    (
                        "parallel",
                        integer(config.get("parallel"), 1, 10000)
                            .map_or(Value::Null, Value::integer),
                    ),
                    (
                        "remainingTtlSeconds",
                        integer(raw.get("remaining_ttl_seconds"), 0, MAX_EXACT_INT)
                            .map_or(Value::Null, Value::integer),
                    ),
                ]));
            }
            Some(projected)
        }
        _ => None,
    };
    let instance_count = match (raw_instances, loaded_instances.as_ref()) {
        (Some(Value::Array(raw)), Some(projected))
            if raw.len() <= 16 && raw.len() == projected.len() =>
        {
            let identifiers: HashSet<PyStr> = projected
                .iter()
                .map(|row| match row.get("id") {
                    Some(Value::String(identifier)) => identifier.clone(),
                    _ => panic!("projected instance has an id"),
                })
                .collect();
            (identifiers.len() == raw.len()).then(|| Value::integer(raw.len() as i128))
        }
        _ => None,
    }
    .unwrap_or(Value::Null);
    let reasoning_value = match reasoning {
        Some(Value::Object(_)) => Value::Bool(true),
        Some(value @ Value::Bool(_)) => value.clone(),
        _ => Value::Null,
    };
    Value::object(vec![
        (
            "type",
            metadata_label(item.get("type"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "publisher",
            metadata_label(item.get("publisher"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "architecture",
            metadata_label(item.get("architecture"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "quantization",
            metadata_label(quantization.get("name"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "bitsPerWeight",
            integer(quantization.get("bits_per_weight"), 1, 128)
                .map_or(Value::Null, Value::integer),
        ),
        (
            "parameters",
            metadata_label(item.get("params_string"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "format",
            metadata_label(item.get("format"), 96).map_or(Value::Null, Value::string),
        ),
        (
            "capabilities",
            Value::object(vec![
                (
                    "vision",
                    capabilities
                        .get("vision")
                        .filter(|value| matches!(value, Value::Bool(_)))
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "toolUse",
                    capabilities
                        .get("trained_for_tool_use")
                        .filter(|value| matches!(value, Value::Bool(_)))
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("reasoning", reasoning_value),
                ("reasoningOptions", options),
            ]),
        ),
        (
            "loadedInstances",
            loaded_instances.map_or(Value::Null, Value::Array),
        ),
        ("loadedInstanceCount", instance_count),
    ])
}

// telemetry_inventory.py: def _model_row(model_id: str, name: str, *, state: str, loaded: bool | None, source: str, age: float | None, raw: dict[str, Any] | None = None) -> dict[str, Any]
pub fn model_row(
    model_id: &str,
    name: &str,
    state: &str,
    loaded: Option<bool>,
    source: &str,
    age: Option<f64>,
    raw: Option<&Value>,
) -> Value {
    let empty = Value::Object(Vec::new());
    let raw = match raw {
        None | Some(Value::Null) => &empty,
        Some(value @ Value::Object(_)) => value,
        Some(_) => panic!("model row raw annotation violated"),
    };
    let state = match raw.get("status") {
        Some(Value::String(status)) if status == "generating" => "generating",
        Some(Value::String(status)) if status == "busy" || status == "processingPrompt" => "busy",
        Some(Value::String(status)) if status == "idle" => "idle",
        Some(Value::Null) | None => state,
        Some(_) if loaded == Some(true) => "loaded",
        Some(_) => "unknown",
    };
    Value::object(vec![
        ("id", Value::string(model_id)),
        ("name", Value::string(name)),
        ("host", Value::string("mac")),
        ("state", Value::string(state)),
        ("loaded", loaded.map_or(Value::Null, Value::Bool)),
        (
            "queued",
            integer(raw.get("queued"), 0, MAX_EXACT_INT).map_or(Value::Null, Value::integer),
        ),
        (
            "parallel",
            integer(raw.get("parallel"), 1, 10000).map_or(Value::Null, Value::integer),
        ),
        (
            "context",
            integer(raw.get("contextLength"), 1, MAX_EXACT_INT).map_or(Value::Null, Value::integer),
        ),
        (
            "sizeBytes",
            integer(raw.get("sizeBytes"), 1, MAX_EXACT_INT).map_or(Value::Null, Value::integer),
        ),
        ("source", Value::string(source)),
        ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ("role", Value::Null),
        ("metadata", Value::Null),
        ("modelKey", Value::Null),
        ("loadedInstanceIds", Value::Null),
        ("instanceId", Value::Null),
    ])
}

// telemetry_inventory.py: def _parse_api(payload: dict[str, Any], now: float) -> list[dict[str, Any]]
pub fn parse_api(payload: &Value, now: f64) -> Result<Value, TelemetryError> {
    let _ = now;
    let Value::Object(_) = payload else {
        panic!("api payload annotation violated")
    };
    let Some(Value::Array(entries)) = payload.get("models") else {
        return Err(TelemetryError("VALUEERROR"));
    };
    if entries.len() > 256 {
        return Err(TelemetryError("_INCOMPLETEINVENTORYERROR"));
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for item in entries {
        let Value::Object(_) = item else {
            return Err(TelemetryError("_INCOMPLETEINVENTORYERROR"));
        };
        let candidate = text(item.get("key"), 160).or_else(|| text(item.get("id"), 160));
        let Some(candidate) = candidate else {
            return Err(TelemetryError("_INCOMPLETEINVENTORYERROR"));
        };
        if !valid_model_id(&candidate) || !seen.insert(candidate.clone()) {
            return Err(TelemetryError("_INCOMPLETEINVENTORYERROR"));
        }
        let name =
            metadata_label(item.get("display_name"), 96).unwrap_or_else(|| candidate.clone());
        let raw_instances = item.get("loaded_instances");
        let loaded = match raw_instances {
            Some(Value::Array(instances)) => Some(!instances.is_empty()),
            _ => None,
        };
        let initial_state = match loaded {
            Some(true) => "loaded",
            Some(false) => "unloaded",
            None => "unknown",
        };
        let raw = Value::object(vec![
            (
                "contextLength",
                item.get("max_context_length")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "sizeBytes",
                item.get("size_bytes").cloned().unwrap_or(Value::Null),
            ),
        ]);
        let mut row = model_row(
            &candidate,
            &name,
            initial_state,
            loaded,
            "lmstudio-api",
            Some(0.0),
            Some(&raw),
        );
        let metadata = api_model_metadata(item);
        let key = text(item.get("key"), 160).filter(|value| valid_model_id(value));
        let loaded_instance_ids = match (raw_instances, metadata.get("loadedInstances")) {
            (Some(Value::Array(raw)), Some(Value::Array(projected)))
                if raw.len() <= 16 && raw.len() == projected.len() =>
            {
                let identifiers: Vec<Value> = projected
                    .iter()
                    .map(|instance| instance.get("id").expect("projected instance id").clone())
                    .collect();
                let unique: HashSet<PyStr> = identifiers
                    .iter()
                    .map(|value| match value {
                        Value::String(identifier) => identifier.clone(),
                        _ => panic!("projected instance id is text"),
                    })
                    .collect();
                (unique.len() == raw.len()).then_some(identifiers)
            }
            _ => None,
        };
        let instances_empty = metadata
            .get("loadedInstances")
            .is_none_or(|value| !value.truthy());
        row.set("metadata", metadata);
        row.set("modelKey", key.map_or(Value::Null, Value::string));
        row.set(
            "loadedInstanceIds",
            loaded_instance_ids
                .clone()
                .map_or(Value::Null, Value::Array),
        );
        row.set(
            "inventoryComplete",
            Value::Bool(loaded_instance_ids.is_some_and(|identifiers| identifiers.len() <= 1)),
        );
        if loaded == Some(true) && instances_empty {
            row.set("loaded", Value::Null);
            row.set("state", Value::string("unknown"));
        }
        rows.push(row);
    }
    Ok(Value::Array(rows))
}

// telemetry_inventory.py: def _parse_lms(payload: dict[str, Any], now: float) -> list[dict[str, Any]]
pub fn parse_lms(payload: &Value, now: f64) -> Result<Value, TelemetryError> {
    parse_lms_detailed(payload, now).map_err(|failure| match failure {
        LmsFailure::MissingList => TelemetryError("VALUEERROR"),
        LmsFailure::Incomplete(_) => TelemetryError("_INCOMPLETEINVENTORYERROR"),
    })
}

pub(crate) enum LmsFailure {
    MissingList,
    Incomplete(&'static str),
}

// telemetry_inventory.py: def _parse_lms(payload: dict[str, Any], now: float) -> list[dict[str, Any]]
pub(crate) fn parse_lms_detailed(payload: &Value, _now: f64) -> Result<Value, LmsFailure> {
    let Value::Object(_) = payload else {
        panic!("lms payload annotation violated")
    };
    let Some(Value::Array(entries)) = payload.get("models") else {
        return Err(LmsFailure::MissingList);
    };
    if entries.len() > 256 {
        return Err(LmsFailure::Incomplete("Local inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count"));
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for item in entries {
        let Value::Object(_) = item else {
            return Err(LmsFailure::Incomplete("Local inventory incomplete: invalid model row; this source cannot establish the loaded count"));
        };
        let candidate = text(item.get("identifier"), 160)
            .or_else(|| text(item.get("modelKey"), 160))
            .or_else(|| text(item.get("key"), 160))
            .or_else(|| text(item.get("id"), 160))
            .filter(|id| valid_model_id(id) && seen.insert(id.clone()))
            .ok_or(LmsFailure::Incomplete("Local inventory incomplete: invalid or duplicate model identifier; this source cannot establish the loaded count"))?;
        let name = metadata_label(item.get("displayName"), 96).unwrap_or_else(|| candidate.clone());
        let raw = Value::object(vec![
            ("status", item.get("status").cloned().unwrap_or(Value::Null)),
            ("queued", item.get("queued").cloned().unwrap_or(Value::Null)),
            (
                "parallel",
                item.get("parallel").cloned().unwrap_or(Value::Null),
            ),
            (
                "contextLength",
                item.get("contextLength").cloned().unwrap_or(Value::Null),
            ),
            (
                "sizeBytes",
                item.get("sizeBytes").cloned().unwrap_or(Value::Null),
            ),
            (
                "max_context_length",
                item.get("max_context_length")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
        ]);
        let mut row = model_row(
            &candidate,
            &name,
            "loaded",
            Some(true),
            "lms-ps",
            Some(0.0),
            Some(&raw),
        );
        let key = text(item.get("modelKey"), 160)
            .or_else(|| text(item.get("key"), 160))
            .filter(|value| valid_model_id(value));
        let identifier = text(item.get("identifier"), 160).filter(|value| valid_model_id(value));
        row.set("modelKey", key.map_or(Value::Null, Value::string));
        row.set("instanceId", identifier.map_or(Value::Null, Value::string));
        rows.push(row);
    }
    Ok(Value::Array(rows))
}

// telemetry_inventory.py: def _merge_cli_rows(models_by_id: dict[str, dict[str, Any]], cli_rows: list[dict[str, Any]], *, isolate_collisions: bool = False) -> list[dict[str, Any]]
pub fn merge_cli_rows(
    models_by_id: &mut Value,
    cli_rows: &mut Value,
    isolate_collisions: bool,
) -> Result<Value, TelemetryError> {
    let Value::Object(model_pairs) = &*models_by_id else {
        panic!("model map annotation violated")
    };
    let Value::Array(cli_items) = &*cli_rows else {
        panic!("cli rows annotation violated")
    };
    let mut api_by_id: HashMap<PyStr, Value> = HashMap::new();
    let mut api_order = Vec::new();
    for (_, row) in model_pairs {
        if row.get("source") == Some(&Value::string("lmstudio-api")) {
            let Value::String(identifier) = row.get("id").expect("api row id") else {
                panic!("api row id is text")
            };
            if api_by_id.insert(identifier.clone(), row.clone()).is_none() {
                api_order.push(identifier);
            }
        }
    }
    let mut api_by_key: HashMap<PyStr, Value> = HashMap::new();
    let mut api_by_instance: HashMap<PyStr, Option<Value>> = HashMap::new();
    for api in api_order.into_iter().filter_map(|id| api_by_id.get(id)) {
        if let Some(Value::String(key)) = api.get("modelKey") {
            api_by_key.insert(key.clone(), api.clone());
        }
        if let Some(Value::Array(instances)) = api.get("loadedInstanceIds") {
            for instance in instances {
                let Value::String(identifier) = instance else {
                    panic!("loaded instance id is text")
                };
                if api_by_instance.contains_key(identifier) {
                    api_by_instance.insert(identifier.clone(), None);
                } else {
                    api_by_instance.insert(identifier.clone(), Some(api.clone()));
                }
            }
        }
    }
    if !isolate_collisions {
        for row in cli_items {
            let Value::String(identifier) = row.get("id").expect("cli row id") else {
                panic!("cli row id is text")
            };
            if let Some(same_id) = models_by_id.get(identifier) {
                let model_key = row.get("modelKey").expect("cli model key");
                if model_key != &Value::Null && same_id.get("modelKey") != Some(model_key) {
                    return Err(TelemetryError("_INCOMPLETEINVENTORYERROR"));
                }
            }
        }
    }
    let Value::Array(cli_items) = cli_rows else {
        unreachable!("validated cli rows")
    };
    let mut collisions = Vec::new();
    let mut stored_index: HashMap<PyStr, usize> = HashMap::new();
    for (index, row) in cli_items.iter_mut().take(256).enumerate() {
        let Value::String(identifier) = row.get("id").expect("cli row id") else {
            panic!("cli row id is text")
        };
        let identifier = identifier.clone();
        let model_key = row.get("modelKey").expect("cli model key").clone();
        let mut previous = match &model_key {
            Value::String(key) => api_by_key.get(key).cloned(),
            Value::Null => match row.get("instanceId") {
                Some(Value::String(instance)) => api_by_instance.get(instance).cloned().flatten(),
                _ => None,
            },
            _ => panic!("cli model key is text or null"),
        };
        let coincident = api_by_id.get(&identifier).cloned();
        if previous.is_none() {
            if let Some(api) = &coincident {
                let allowed = model_key == Value::Null
                    || api.get("modelKey") == Some(&model_key)
                    || api.get("id") == Some(&model_key);
                if allowed {
                    previous = Some(api.clone());
                }
            }
        }
        if let Some(previous) = previous {
            if row.get("context").is_none_or(|value| *value == Value::Null) {
                row.set(
                    "context",
                    previous.get("context").cloned().unwrap_or(Value::Null),
                );
            }
            if row
                .get("sizeBytes")
                .is_none_or(|value| *value == Value::Null)
            {
                row.set(
                    "sizeBytes",
                    previous.get("sizeBytes").cloned().unwrap_or(Value::Null),
                );
            }
            if row
                .get("metadata")
                .is_none_or(|value| *value == Value::Null)
            {
                let mut metadata = previous.get("metadata").cloned().unwrap_or(Value::Null);
                let fresh = previous.get("ageSeconds").is_some_and(|value| {
                    finite(value)
                        && match value {
                            Value::Float(number) => (0.0..=3.0).contains(number),
                            Value::Integer(lexeme) => lexeme
                                .parse::<i128>()
                                .is_ok_and(|number| (0..=3).contains(&number)),
                            _ => false,
                        }
                });
                if !fresh {
                    if !matches!(metadata, Value::Object(_)) {
                        metadata = Value::Object(Vec::new());
                    }
                    metadata.set("loadedInstances", Value::Null);
                    metadata.set("loadedInstanceCount", Value::Null);
                }
                row.set("metadata", metadata);
            }
            if row.get("name") == row.get("id") {
                row.set("name", previous.get("name").cloned().unwrap_or(Value::Null));
            }
            if row
                .get("modelKey")
                .is_none_or(|value| *value == Value::Null)
            {
                let inherited = previous
                    .get("modelKey")
                    .filter(|value| value.truthy())
                    .or_else(|| previous.get("id"))
                    .cloned()
                    .unwrap_or(Value::Null);
                row.set("modelKey", inherited);
            }
            let fresh = previous.get("ageSeconds").is_some_and(|value| match value {
                Value::Float(number) => number.is_finite() && (0.0..=3.0).contains(number),
                Value::Integer(lexeme) => lexeme
                    .parse::<i128>()
                    .is_ok_and(|number| (0..=3).contains(&number)),
                _ => false,
            });
            if row
                .get("loadedInstanceIds")
                .is_none_or(|value| *value == Value::Null)
                && row.get("id") == previous.get("id")
                && fresh
            {
                row.set(
                    "loadedInstanceIds",
                    previous
                        .get("loadedInstanceIds")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
            }
        }
        if let Some(coincident) = coincident {
            let expected = coincident
                .get("modelKey")
                .filter(|value| value.truthy())
                .or_else(|| coincident.get("id"))
                .expect("coincident api identity");
            if row.get("modelKey") != Some(expected) {
                let mut collision = Value::Object(Vec::new());
                for key in [
                    "id",
                    "host",
                    "modelKey",
                    "instanceId",
                    "loadedInstanceIds",
                    "loaded",
                    "state",
                    "source",
                    "ageSeconds",
                ] {
                    collision.set(key, row.get(key).expect("collision field").clone());
                }
                collisions.push(collision);
                continue;
            }
        }
        stored_index.insert(identifier.clone(), index);
        models_by_id.set(&identifier, row.clone());
    }
    let collision_ids: HashSet<PyStr> = collisions
        .iter()
        .map(|collision| match collision.get("id") {
            Some(Value::String(identifier)) => identifier.clone(),
            _ => panic!("collision id is text"),
        })
        .collect();
    let Value::Object(model_pairs) = models_by_id else {
        unreachable!("validated model map")
    };
    for (_, row) in model_pairs.iter_mut() {
        if row.get("source") != Some(&Value::string("lmstudio-api")) {
            continue;
        }
        let model_key = row.get("modelKey").unwrap_or(const { &Value::Null });
        let matching: HashSet<PyStr> = cli_items
            .iter()
            .filter_map(|cli| {
                let same_key = cli.get("modelKey").unwrap_or(const { &Value::Null }) == model_key;
                let same_instance = cli.get("instanceId") == cli.get("id");
                if same_key && same_instance {
                    match cli.get("id") {
                        Some(Value::String(identifier)) => Some(identifier.clone()),
                        _ => panic!("cli id is text"),
                    }
                } else {
                    None
                }
            })
            .collect();
        let instances = match row.get("loadedInstanceIds") {
            Some(Value::Array(values)) => Some(
                values
                    .iter()
                    .map(|value| match value {
                        Value::String(identifier) => identifier.clone(),
                        _ => panic!("loaded instance id is text"),
                    })
                    .collect::<HashSet<_>>(),
            ),
            _ => None,
        };
        let collision = matching
            .iter()
            .any(|identifier| collision_ids.contains(identifier));
        if model_key.truthy()
            && instances
                .as_ref()
                .is_some_and(|known| !known.is_empty() && *known == matching)
            && !collision
        {
            row.set("representedByInstances", Value::Bool(true));
        } else if !matching.is_empty() && !collision {
            row.set("inventoryComplete", Value::Bool(false));
        }
    }
    for catalog in api_by_key.values() {
        let Some(Value::String(key)) = catalog.get("modelKey") else {
            continue;
        };
        let matching: HashSet<PyStr> = cli_items
            .iter()
            .filter_map(|row| {
                if row.get("modelKey") == Some(&Value::String(key.clone())) {
                    match row.get("id") {
                        Some(Value::String(identifier)) => Some(identifier.clone()),
                        _ => panic!("cli id is text"),
                    }
                } else {
                    None
                }
            })
            .collect();
        let instances = match catalog.get("loadedInstanceIds") {
            Some(Value::Array(values)) => Some(
                values
                    .iter()
                    .map(|value| match value {
                        Value::String(identifier) => identifier.clone(),
                        _ => panic!("loaded instance id is text"),
                    })
                    .collect::<HashSet<_>>(),
            ),
            _ => None,
        };
        if catalog.get("loaded") == Some(&Value::Bool(true))
            && !matching.is_empty()
            && instances.as_ref() != Some(&matching)
        {
            for (index, row) in cli_items.iter_mut().enumerate() {
                if row.get("modelKey") == Some(&Value::String(key.clone())) {
                    row.set("inventoryComplete", Value::Bool(false));
                    let Value::String(identifier) = row.get("id").expect("cli row id") else {
                        panic!("cli id is text")
                    };
                    if stored_index.get(identifier) == Some(&index) {
                        let mut aliased = models_by_id
                            .get(identifier)
                            .expect("aliased model row")
                            .clone();
                        aliased.set("inventoryComplete", Value::Bool(false));
                        models_by_id.set(identifier, aliased);
                    }
                }
            }
        }
    }
    Ok(Value::Array(collisions))
}

// telemetry_inventory.py: def _flag_oversized_inventory(sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
pub fn flag_oversized_inventory(sources: &mut Value, models_by_id: &Value) {
    let Value::Object(models) = models_by_id else {
        panic!("model map annotation violated")
    };
    if models.len() <= 256 {
        return;
    }
    let Value::Array(sources) = sources else {
        panic!("sources annotation violated")
    };
    for source in sources {
        if matches!(source.get("id"), Some(Value::String(identifier)) if identifier == "lmstudio-api" || identifier == "lms-ps")
        {
            source.set("state", Value::string("error"));
            source.set("ageSeconds", Value::Null);
            source.set("modelsComplete", Value::Bool(false));
            source.set(
                "detail",
                Value::string(
                    "Local combined inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count",
                ),
            );
        }
    }
}

// telemetry_inventory.py: def _inventory_complete(sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> bool
pub fn inventory_complete(sources: &mut Value, models_by_id: &Value) -> bool {
    let Value::Object(models) = models_by_id else {
        panic!("model map annotation violated")
    };
    let Value::Array(source_rows) = sources else {
        panic!("sources annotation violated")
    };
    if models.len() > 256 {
        for source in source_rows.iter_mut() {
            let inventory_source = matches!(source.get("id"), Some(Value::String(identifier)) if identifier == "lmstudio-api" || identifier == "lms-ps");
            if inventory_source && source.get("state") == Some(&Value::string("live")) {
                source.set("modelsComplete", Value::Bool(false));
                source.set(
                    "detail",
                    Value::string("Combined model inventory truncated; counts unknown"),
                );
            }
        }
    }
    let source_complete = source_rows.iter().any(|source| {
        source.get("state") == Some(&Value::string("live"))
            && match source.get("id") {
                Some(Value::String(identifier)) if identifier == "lms-ps" => true,
                Some(Value::String(identifier)) if identifier == "lmstudio-api" => {
                    source.get("route") == Some(&Value::string("direct"))
                }
                _ => false,
            }
    });
    source_complete
        && models.iter().all(|(_, row)| {
            row.get("representedByInstances").is_some_and(Value::truthy)
                || matches!(row.get("loaded"), Some(Value::Bool(_)))
                    && row.get("inventoryComplete") != Some(&Value::Bool(false))
        })
}
