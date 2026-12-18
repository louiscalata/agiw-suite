use super::{get, int_in, number, s, text, valid_model_id, ControlError, Outcome, PyStr, Value};
use crate::inference_stats::type_name;
use crate::mem_guard_common::{bytes_or_none, number_in, py_unicode, GIB};
use crate::mem_guard_policy;
use std::path::Path;

pub const MAX_SNAPSHOT_AGE: f64 = 3.0;
pub const LOAD_FALLBACK_NEED: i128 = 8 * GIB;

// model_control.py: def _source_live(snapshot, source_id)
pub fn source_live(snapshot: &Value, source_id: &str) -> Outcome<bool> {
    if !matches!(snapshot, Value::Object(_)) {
        return Err(ControlError::exception(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(snapshot)),
        ));
    }
    match snapshot.get("sources") {
        Some(Value::Array(sources)) => Ok(sources.iter().any(|source| {
            field(source, "id") == Some(source_id) && field(source, "state") == Some("live")
        })),
        None | Some(Value::Object(_) | Value::String(_)) => Ok(false),
        Some(other) => Err(ControlError::exception(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

// model_control.py: def _target(snapshot, action, model_id)
fn field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    match row.get(key)? {
        Value::String(value) => value.as_str(),
        _ => None,
    }
}

// model_control.py: def _target(snapshot, action, model_id)
fn finite(row: &Value, key: &str) -> Outcome<Option<f64>> {
    let value = row.get(key);
    let parsed = number(value);
    if matches!(value, Some(Value::Integer(_))) && parsed.is_some_and(f64::is_infinite) {
        return Err(ControlError::exception(
            "OverflowError",
            "int too large to convert to float",
        ));
    }
    Ok(parsed.filter(|n| n.is_finite()))
}

// model_control.py: def _target(snapshot, action, model_id)
fn fresh(row: &Value) -> Outcome<bool> {
    Ok(finite(row, "ageSeconds")?.is_some_and(|age| (0.0..=MAX_SNAPSHOT_AGE).contains(&age)))
}

// model_control.py: def _target(snapshot, action, model_id)
fn only<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

// model_control.py: def _target(snapshot, action, model_id)
fn mac(row: &Value) -> bool {
    field(row, "host") == Some("mac")
}

// model_control.py: def _target(snapshot, action, model_id)
fn instances<'a>(rows: &'a [Value], model_key: &str) -> Option<&'a [Value]> {
    only(rows.iter().filter_map(|row| {
        if mac(row) && field(row, "modelKey") == Some(model_key) {
            if let Some(Value::Array(ids)) = row.get("loadedInstanceIds") {
                return Some(ids.as_slice());
            }
        }
        None
    }))
}

// model_control.py: def _target(snapshot, action, model_id)
pub fn target<'a>(
    snapshot: &'a Value,
    action: &Value,
    model_id: &Value,
    now: f64,
) -> Outcome<&'a Value> {
    if !matches!(action, Value::String(a) if a == "load" || a == "unload") {
        return Err(ControlError::new(400, "Action must be load or unload."));
    }
    if !matches!(model_id, Value::String(id) if id.as_str().is_some_and(valid_model_id)) {
        return Err(ControlError::new(
            400,
            "A valid exact model ID is required.",
        ));
    }
    if !matches!(snapshot, Value::Object(_)) {
        return Err(ControlError::new(
            503,
            "Model inventory is not available yet.",
        ));
    }
    let sampled = finite(snapshot, "sampledAt")?
        .ok_or_else(|| ControlError::new(503, "Model inventory has no valid sample time."))?;
    if !(-0.5..=MAX_SNAPSHOT_AGE).contains(&(now - sampled)) {
        return Err(ControlError::new(
            503,
            "Model inventory is stale. Wait for a fresh sample.",
        ));
    }
    let Value::Array(rows) = get(snapshot, "models") else {
        return Err(ControlError::new(503, "Model inventory is unavailable."));
    };
    let row =
        only(rows.iter().filter(|r| mac(r) && get(r, "id") == model_id)).ok_or_else(|| {
            ControlError::new(404, "Selected model is not in the current Mac inventory.")
        })?;
    if !fresh(row)? {
        return Err(ControlError::new(
            503,
            "Selected model observation is stale.",
        ));
    }
    if text(action) == "load" {
        if !source_live(snapshot, "lmstudio-api")? || field(row, "source") != Some("lmstudio-api") {
            return Err(ControlError::new(
                503,
                "A fresh LM Studio model inventory is required to load.",
            ));
        }
        if get(row, "modelKey") != model_id {
            return Err(ControlError::new(
                503,
                "The selected row has no exact LM Studio model key.",
            ));
        }
        if get(row, "loaded") != &Value::Bool(false) || field(row, "state") != Some("unloaded") {
            return Err(ControlError::new(
                409,
                "Selected model is already loaded or its state is unknown.",
            ));
        }
    } else {
        if !source_live(snapshot, "lms-ps")? || field(row, "source") != Some("lms-ps") {
            return Err(ControlError::new(
                503,
                "Fresh loaded-instance activity is required to unload.",
            ));
        }
        if !source_live(snapshot, "lmstudio-api")? {
            return Err(ControlError::new(
                503,
                "Fresh LM Studio instance inventory is required to unload.",
            ));
        }
        if get(row, "loaded") != &Value::Bool(true) {
            return Err(ControlError::new(409, "Selected model is not loaded."));
        }
        if get(row, "instanceId") != model_id {
            return Err(ControlError::new(
                503,
                "The selected row has no exact loaded-instance identifier.",
            ));
        }
        let key = field(row, "modelKey")
            .filter(|key| valid_model_id(key))
            .ok_or_else(|| {
                ControlError::new(503, "The selected instance has no exact model key.")
            })?;
        if !instances(rows, key).is_some_and(|ids| ids.contains(model_id)) {
            return Err(ControlError::new(
                503,
                "The selected instance is not confirmed by LM Studio inventory.",
            ));
        }
        if field(row, "state") != Some("idle") {
            return Err(ControlError::new(
                409,
                "Selected model is busy or its activity is unknown.",
            ));
        }
        if int_in(row.get("queued"), 0, 0).is_none() {
            return Err(ControlError::new(
                409,
                "Selected model has queued work or queue state is unknown.",
            ));
        }
    }
    Ok(row)
}

// model_control.py: def load_need_bytes(row)
pub fn load_need_bytes(row: &Value) -> i128 {
    int_in(row.get("sizeBytes"), 1, 1 << 50).map_or(LOAD_FALLBACK_NEED, |size| {
        (size as f64 * 1.15) as i128 + GIB
    })
}

// model_control.py: def _memory_config()
fn overflows_float(value: &Value) -> bool {
    matches!(value, Value::Integer(_)) && number(Some(value)).is_some_and(f64::is_infinite)
}

// model_control.py: def _memory_config()
pub fn memory_config(path: &Path) -> Value {
    mem_guard_policy::load_config_file_with(path, agiw_posix_sys::getuid(), |raw| {
        if let Value::Object(fields) = raw {
            let defaults = mem_guard_policy::default_config();
            if fields.iter().any(|(key, value)| {
                matches!(defaults.get(key), Some(Value::Float(_))) && overflows_float(value)
            }) {
                return defaults;
            }
        }
        mem_guard_policy::load_config(Some(raw))
    })
}

// model_control.py: def _memory_gate(snapshot, row, config)
fn threshold_used(memory: &Value, cfg: &Value, key: &str) -> bool {
    let ram = int_in(memory.get("ramBytes"), 1, 1 << 52);
    let fraction = |name| {
        bytes_or_none(memory.get(name))
            .zip(ram)
            .map(|(v, r)| v as f64 / r as f64)
    };
    let available = number_in(memory.get("availablePercent"), 0.0, 100.0);
    let threshold = |name| number(cfg.get(name)).unwrap_or(f64::NAN);
    let available_checked = |n: f64, name| {
        !matches!(
            n.partial_cmp(&threshold(name)),
            Some(std::cmp::Ordering::Less)
        )
    };
    let fraction_checked = |n: f64, name| {
        !matches!(
            n.partial_cmp(&threshold(name)),
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        )
    };
    match key {
        "floor_gib" => true,
        "floor_fraction" => ram.is_some(),
        "critical_vm_free_gib" => bytes_or_none(memory.get("vmFreeBytes")).is_some(),
        "critical_available_percent" => available.is_some(),
        "tight_available_percent" => {
            available.is_some_and(|n| available_checked(n, "critical_available_percent"))
        }
        "watch_available_percent" => available.is_some_and(|n| {
            available_checked(n, "critical_available_percent")
                && available_checked(n, "tight_available_percent")
                || fraction("compressedBytes").is_some()
                    && !matches!(int_in(memory.get("pressure"), 1, 4), Some(2 | 4))
        }),
        "critical_swap_fraction" => fraction("swapUsedBytes").is_some(),
        "tight_swap_fraction" => {
            fraction("swapUsedBytes").is_some_and(|n| fraction_checked(n, "critical_swap_fraction"))
        }
        "watch_swap_fraction" => fraction("swapUsedBytes").is_some_and(|n| {
            fraction_checked(n, "critical_swap_fraction")
                && fraction_checked(n, "tight_swap_fraction")
        }),
        "tight_compressor_fraction" => fraction("compressedBytes").is_some(),
        "watch_compressor_fraction" => fraction("compressedBytes")
            .is_some_and(|n| fraction_checked(n, "tight_compressor_fraction")),
        _ => false,
    }
}

// model_control.py: def _memory_gate(snapshot, row, config)
fn memory_decision(memory: &Value, mut cfg: Value, need: Value) -> mem_guard_policy::Decision {
    let failed = || {
        let (kind, bytes) = mem_guard_policy::kind_and_need(&need, Some("heavy"));
        mem_guard_policy::failed_admission(kind, bytes)
    };
    if memory.get("availablePercent").is_some_and(overflows_float) {
        return failed();
    }
    if let Value::Object(fields) = &mut cfg {
        let mut invalid = Vec::new();
        for (key, value) in fields {
            match (key.as_str(), &*value) {
                (Some("notes"), Value::Array(_) | Value::Object(_) | Value::String(_)) => (),
                (Some("notes"), n) if n.truthy() => return failed(),
                (_, Value::Bool(flag)) => *value = Value::integer(i128::from(*flag)),
                (_, Value::Integer(_) | Value::Float(_)) => (),
                _ => invalid.push(key.clone()),
            }
        }
        if !invalid.is_empty() {
            let merged = mem_guard_policy::cfg(Some(&cfg));
            for key in invalid {
                if key
                    .as_str()
                    .is_some_and(|k| threshold_used(memory, &merged, k))
                {
                    return failed();
                }
                cfg.set(&key, Value::integer(0));
            }
        }
    }
    mem_guard_policy::admit(&need, Some("heavy"), memory, Some(&cfg), None)
}

// model_control.py: def _memory_gate(snapshot, row, config)
pub fn memory_gate(
    snapshot: &Value,
    row: &Value,
    config: impl FnOnce() -> Option<Value>,
) -> Outcome<()> {
    let memory = match snapshot.get("memory") {
        Some(block @ Value::Object(_)) => block,
        _ => &Value::Object(Vec::new()),
    };
    let cfg = config().unwrap_or_else(mem_guard_policy::default_config);
    let decision = memory_decision(memory, cfg, Value::integer(load_need_bytes(row)));
    if decision.allowed {
        return Ok(());
    }
    if !matches!(row, Value::Object(_)) {
        return Err(ControlError::exception(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(row)),
        ));
    }
    let name = row
        .get("name")
        .and_then(Value::as_pystr)
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| py_unicode(row.get("id")));
    let mut message = PyStr::from("Not enough free memory to load ") + &name;
    message.push_str(&format!(" safely: {}.", decision.reason));
    if let Value::Array(tips) = get(memory, "suggestions") {
        if let Some(Value::String(tip)) = tips
            .iter()
            .find(|v| matches!(v, Value::String(t) if !t.is_empty()))
        {
            message.push(' ');
            message.append(tip);
            message.push('.');
        }
    }
    Err(ControlError::new(409, message))
}

// model_control.py: def _observed(snapshot, action, model_id, model_key, after)
pub fn observed(
    snapshot: &Value,
    action: &str,
    model_id: &str,
    model_key: &str,
    after: f64,
) -> Outcome<bool> {
    if number(snapshot.get("sampledAt")).is_none_or(|sampled| sampled <= after) {
        return Ok(false);
    }
    let rows = match snapshot.get("models") {
        None => &[][..],
        Some(Value::Array(rows)) => rows,
        _ => return Ok(false),
    };
    let loaded = |row: &Value| {
        mac(row) && field(row, "id") == Some(model_id) && get(row, "loaded") == &Value::Bool(true)
    };
    if action == "load" {
        return Ok(
            (source_live(snapshot, "lmstudio-api")? || source_live(snapshot, "lms-ps")?)
                && rows.iter().any(loaded),
        );
    }
    Ok(source_live(snapshot, "lms-ps")?
        && source_live(snapshot, "lmstudio-api")?
        && !rows
            .iter()
            .any(|row| loaded(row) && field(row, "source") == Some("lms-ps"))
        && instances(rows, model_key).is_some_and(|ids| !ids.contains(&s(model_id))))
}

// model_control.py: def _exact_loaded_instance(rows, model_id, model_key)
pub fn exact_loaded_instance(rows: &[Value], model_id: &str, model_key: &str) -> bool {
    let relevant = |row: &&Value| mac(row) && field(row, "modelKey") == Some(model_key);
    let Some(key) = only(rows.iter().filter(relevant).filter(|row| {
        field(row, "id") == Some(model_id) && get(row, "loaded") == &Value::Bool(true)
    })) else {
        return false;
    };
    let Value::Array(ids) = get(key, "loadedInstanceIds") else {
        return false;
    };
    let [Value::String(instance)] = ids.as_slice() else {
        return false;
    };
    let Some(instance) = instance.as_str() else {
        return false;
    };
    valid_model_id(instance)
        && only(
            rows.iter()
                .filter(relevant)
                .filter(|row| field(row, "source") == Some("lms-ps")),
        )
        .is_some_and(|row| {
            field(row, "id") == Some(instance)
                && field(row, "instanceId") == Some(instance)
                && get(row, "loaded") == &Value::Bool(true)
        })
}

// model_control.py: def _positive_settlement(snapshot, action, model_id, model_key, after)
pub fn positive_settlement(
    snapshot: &Value,
    action: &str,
    model_id: &str,
    model_key: &str,
    after: f64,
    now: f64,
) -> Outcome<bool> {
    let Some(sampled) = finite(snapshot, "sampledAt")? else {
        return Ok(false);
    };
    if sampled <= after
        || !(-0.5..=MAX_SNAPSHOT_AGE).contains(&(now - sampled))
        || !source_live(snapshot, "lmstudio-api")?
        || !source_live(snapshot, "lms-ps")?
    {
        return Ok(false);
    }
    let Value::Array(rows) = get(snapshot, "models") else {
        return Ok(false);
    };
    if !fresh_rows(rows, model_key)? {
        return Ok(false);
    }
    match action {
        "load" if !exact_loaded_instance(rows, model_id, model_key) => return Ok(false),
        "load" | "unload" => (),
        _ => return Ok(false),
    }
    observed(snapshot, action, model_id, model_key, after)
}

// model_control.py: def reconcile(self, operation_id)
fn fresh_rows(rows: &[Value], model_key: &str) -> Outcome<bool> {
    let mut found = false;
    for row in rows
        .iter()
        .filter(|row| mac(row) && field(row, "modelKey") == Some(model_key))
    {
        found = true;
        if !fresh(row)? {
            return Ok(false);
        }
    }
    Ok(found)
}

// model_control.py: def reconcile(self, operation_id)
pub(super) fn reconcile_evidence(
    snapshot: &Value,
    id: super::Identity<'_>,
    after: f64,
    now: f64,
) -> Outcome<bool> {
    let rows = match get(snapshot, "models") {
        Value::Array(rows) => rows,
        Value::String(_) | Value::Object(_) => return Ok(false),
        other if id.action == "load" => {
            return Err(ControlError::exception(
                "TypeError",
                format!("'{}' object is not iterable", type_name(other)),
            ))
        }
        _ => return Ok(false),
    };
    let fresh = fresh_rows(rows, id.model_key)?;
    let Some(sampled) = finite(snapshot, "sampledAt")? else {
        return Ok(false);
    };
    Ok((-0.5..=MAX_SNAPSHOT_AGE).contains(&(now - sampled))
        && fresh
        && (id.action != "load" || exact_loaded_instance(rows, id.model_id, id.model_key))
        && source_live(snapshot, "lmstudio-api")?
        && source_live(snapshot, "lms-ps")?
        && observed(snapshot, id.action, id.model_id, id.model_key, after)?)
}
