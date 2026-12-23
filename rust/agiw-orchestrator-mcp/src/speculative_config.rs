use crate::eci_fast_check::values::{get, s};
use crate::fleet_state::equal;
use crate::inference_stats::type_name;
use crate::json::{self, Value};
use crate::mem_guard_common::{int_in, py_str};
use crate::model_control::{ControlError, Outcome};
use crate::python_str::repr;
use std::borrow::Cow;
use Value::{Array, Bool, Null, Object};

const FIELDS: &[&str] = &[
    "enabled",
    "backend",
    "type",
    "modelKey",
    "modelPath",
    "nMax",
    "nMin",
    "deviceDraft",
    "threadsDraft",
    "gpuLayersDraft",
    "fallback",
];

pub type Plan = (&'static str, Option<&'static str>);

// speculative_config.py: def _invalid_spec(machine_id, field, value, rule, lane_id=None)
fn representation(value: &Value) -> String {
    match value {
        Value::String(text) => repr(text),
        _ => py_str(Some(value)),
    }
}

// speculative_config.py: def _invalid_spec(machine_id, field, value, rule, lane_id=None)
pub fn invalid_spec(
    machine_id: &Value,
    field: &(impl json::text::Text + ?Sized),
    value: &Value,
    rule: &str,
    lane_id: &Value,
) -> ControlError {
    let mut location = format!("machine {}", representation(machine_id));
    if lane_id != &Null {
        location.push_str(&format!(", lane {}", representation(lane_id)));
    }
    ControlError::exception(
        "ValueError",
        format!(
            "{location}, speculative field {}, value {}: {rule}",
            repr(field),
            representation(value)
        ),
    )
}

// speculative_config.py: def _validate_speculative_fields(spec, machine_id, lane_id)
fn mapping(spec: &Value) -> Outcome<&Value> {
    if matches!(spec, Object(_)) {
        Ok(spec)
    } else {
        Err(ControlError::exception(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(spec)),
        ))
    }
}

// speculative_config.py: def _validate_enum_field(spec, machine_id, lane_id, field, allowed)
pub fn validate_enum_field<'a>(
    spec: &'a Value,
    machine_id: &Value,
    lane_id: &Value,
    field: &str,
    allowed: &[&str],
) -> Outcome<&'a Value> {
    let value = get(mapping(spec)?, field);
    match value {
        Null => Ok(value),
        Value::String(name) if name.as_str().is_some_and(|s| allowed.contains(&s)) => Ok(value),
        Array(_) | Object(_) => Err(ControlError::exception(
            "TypeError",
            format!("unhashable type: '{}'", type_name(value)),
        )),
        _ => {
            let mut options = allowed.to_vec();
            options.sort_unstable();
            let choices = options.into_iter().map(repr).collect::<Vec<_>>().join(", ");
            Err(invalid_spec(
                machine_id,
                field,
                value,
                &format!("must be one of [{choices}]"),
                lane_id,
            ))
        }
    }
}

// speculative_config.py: def _validate_nonempty_string(spec, machine_id, lane_id, field)
pub fn validate_nonempty_string<'a>(
    spec: &'a Value,
    machine_id: &Value,
    lane_id: &Value,
    field: &str,
) -> Outcome<&'a Value> {
    let value = get(mapping(spec)?, field);
    if value != &Null && !matches!(value, Value::String(text) if !text.is_empty()) {
        return Err(invalid_spec(
            machine_id,
            field,
            value,
            "must be a non-empty string",
            lane_id,
        ));
    }
    Ok(value)
}

// speculative_config.py: def _validate_bounded_int(spec, machine_id, lane_id, field, low, high)
pub fn validate_bounded_int(
    spec: &Value,
    machine_id: &Value,
    lane_id: &Value,
    field: &str,
    low: i128,
    high: i128,
) -> Outcome<Option<i128>> {
    let value = get(mapping(spec)?, field);
    if value == &Null {
        return Ok(None);
    }
    int_in(Some(value), low, high).map(Some).ok_or_else(|| {
        invalid_spec(
            machine_id,
            field,
            value,
            &format!("must be an integer from {low} to {high}"),
            lane_id,
        )
    })
}

// speculative_config.py: def _validate_speculative_fields(spec, machine_id, lane_id)
pub fn validate_speculative_fields<'a>(
    spec: &'a Value,
    machine_id: &Value,
    lane_id: &Value,
) -> Outcome<(bool, &'a Value, &'a Value, &'a Value)> {
    let enabled = mapping(spec)?
        .get("enabled")
        .unwrap_or(const { &Bool(false) });
    let Bool(enabled) = enabled else {
        return Err(invalid_spec(
            machine_id,
            "enabled",
            enabled,
            "must be a boolean",
            lane_id,
        ));
    };
    let backend = validate_enum_field(
        spec,
        machine_id,
        lane_id,
        "backend",
        &["llama.cpp", "lmstudio-dflash"],
    )?;
    validate_enum_field(
        spec,
        machine_id,
        lane_id,
        "type",
        &["draft-dflash", "draft-simple"],
    )?;
    let model_key = validate_nonempty_string(spec, machine_id, lane_id, "modelKey")?;
    let model_path = validate_nonempty_string(spec, machine_id, lane_id, "modelPath")?;
    let max = validate_bounded_int(spec, machine_id, lane_id, "nMax", 1, 32)?;
    let min = validate_bounded_int(spec, machine_id, lane_id, "nMin", 1, 32)?;
    if matches!((min, max), (Some(a), Some(b)) if a > b) {
        return Err(invalid_spec(
            machine_id,
            "nMin",
            get(spec, "nMin"),
            "must not exceed nMax",
            lane_id,
        ));
    }
    validate_nonempty_string(spec, machine_id, lane_id, "deviceDraft")?;
    for (field, rule) in [
        ("threadsDraft", "must be an integer >= 1"),
        ("gpuLayersDraft", "must be a nonnegative integer"),
    ] {
        let value = get(spec, field);
        if value != &Null
            && !matches!(value, Value::Integer(n) if !n.starts_with('-') && (field != "threadsDraft" || n != "0"))
        {
            return Err(invalid_spec(machine_id, field, value, rule, lane_id));
        }
    }
    validate_enum_field(spec, machine_id, lane_id, "fallback", &["plain"])?;
    Ok((*enabled, backend, model_key, model_path))
}

// speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
pub fn validate_speculative<'a>(
    spec: &'a Value,
    machine_id: &Value,
    lane_id: &Value,
) -> Outcome<&'a Value> {
    if spec == &Null {
        return Ok(spec);
    }
    let Object(entries) = spec else {
        return Err(invalid_spec(
            machine_id,
            "speculative",
            spec,
            "must be an object",
            lane_id,
        ));
    };
    if let Some((field, value)) = entries
        .iter()
        .filter(|(name, _)| !name.as_str().is_some_and(|s| FIELDS.contains(&s)))
        .min_by_key(|(name, _)| repr(name))
    {
        return Err(invalid_spec(
            machine_id,
            field,
            value,
            "field is not allowed",
            lane_id,
        ));
    }
    let (enabled, backend, key, path) = validate_speculative_fields(spec, machine_id, lane_id)?;
    if enabled {
        if backend == &Null {
            return Err(invalid_spec(
                machine_id,
                "backend",
                backend,
                "required when enabled",
                lane_id,
            ));
        }
        if (key == &Null) == (path == &Null) {
            let rule = if key == &Null {
                "exactly one of modelKey or modelPath is required"
            } else {
                "cannot specify both modelKey and modelPath"
            };
            return Err(invalid_spec(machine_id, "modelKey", key, rule, lane_id));
        }
    }
    Ok(spec)
}

// speculative_config.py: def effective_speculative(machine_spec, lane_spec)
pub fn effective_speculative<'a>(machine_spec: &'a Value, lane_spec: &'a Value) -> &'a Value {
    if lane_spec == &Null {
        machine_spec
    } else {
        lane_spec
    }
}

// CPython 3.13, Objects/dictobject.c: PyDict_MergeFromSeq2 as used by speculative_config.py: def normalize_speculative(spec)
fn sequence(value: &Value) -> Option<Cow<'_, [Value]>> {
    match value {
        Array(items) => Some(Cow::Borrowed(items)),
        Object(items) => Some(Cow::Owned(items.iter().map(|(name, _)| s(name)).collect())),
        Value::String(text) => Some(Cow::Owned(
            json::text::characters(text).map(Value::String).collect(),
        )),
        _ => None,
    }
}

// speculative_config.py: def normalize_speculative(spec)
fn as_dict(spec: &Value) -> Outcome<Value> {
    let rows = sequence(spec).ok_or_else(|| {
        ControlError::exception(
            "TypeError",
            format!("'{}' object is not iterable", type_name(spec)),
        )
    })?;
    let mut entries: Vec<(Value, Value)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let pair = sequence(row).ok_or_else(|| {
            ControlError::exception(
                "TypeError",
                format!("cannot convert dictionary update sequence element #{index} to a sequence"),
            )
        })?;
        let [key, value] = &*pair else {
            return Err(ControlError::exception(
                "ValueError",
                format!(
                    "dictionary update sequence element #{index} has length {}; 2 is required",
                    pair.len()
                ),
            ));
        };
        if matches!(key, Array(_) | Object(_)) {
            return Err(ControlError::exception(
                "TypeError",
                format!("unhashable type: '{}'", type_name(key)),
            ));
        }
        if let Some((_, old)) = entries
            .iter_mut()
            .find(|(candidate, _)| equal(candidate, key))
        {
            *old = value.clone();
        } else {
            entries.push((key.clone(), value.clone()));
        }
    }
    Ok(Object(
        entries
            .into_iter()
            .map(|(mut key, value)| {
                let name = match key {
                    Value::String(ref mut text) => std::mem::take(text),
                    _ => json::dumps(&key, json::DUMPS_COMPACT).into(),
                };
                (name, value)
            })
            .collect(),
    ))
}

// speculative_config.py: def normalize_speculative(spec)
pub fn normalize_speculative(spec: &Value) -> Outcome<Value> {
    let mut result = match spec {
        Null => Object(vec![]),
        Object(_) => spec.clone(),
        _ => as_dict(spec)?,
    };
    if !result.contains_key("enabled") {
        result.set("enabled", Bool(false));
    }
    if !result.contains_key("fallback") {
        result.set("fallback", s("plain"));
    }
    Ok(result)
}

// speculative_config.py: def resolve_lane_speculative(machine, lane)
pub fn resolve_lane_speculative(machine: &Value, lane: &Value) -> Outcome<Value> {
    normalize_speculative(effective_speculative(
        get(machine, "speculative"),
        get(lane, "speculative"),
    ))
}

// speculative_config.py: def resolve_speculative_plan(effective_config, *, draft_present=None, vocab_compatible=None, load_error=None)
pub fn resolve_speculative_plan(
    effective_config: &Value,
    draft_present: &Value,
    vocab_compatible: &Value,
    load_error: &Value,
) -> Outcome<Plan> {
    let reason =
        if effective_config == &Null || !get(mapping(effective_config)?, "enabled").truthy() {
            "disabled"
        } else if draft_present == &Bool(false) {
            "missing_draft"
        } else if vocab_compatible == &Bool(false) {
            "vocab_mismatch"
        } else if load_error.truthy() {
            "load_failure"
        } else {
            return Ok(("speculative", None));
        };
    Ok(("plain", Some(reason)))
}
