use super::*;
use std::collections::BTreeSet;

pub const STATUSES: [&str; 4] = ["COMPUTED", "NOT_COMPUTED", "NOT_RUN", "FAILED"];
pub const SCORERS: [&str; 3] = ["strict_choice", "lenient_v1", "gsm_numeric_em"];
pub const COMPARISON_IDS: [&str; 4] = [
    "hardware_profile_id",
    "dataset_artifact_id",
    "model_artifact_id",
    "settings_id",
];
pub const PROTOCOL_FIELDS: [&str; 3] = ["protocol_id", "protocol", "kind"];
pub(super) const MODULE_FRAMES: usize = 1;

// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
fn check_recursion(frames: usize) -> Result<()> {
    if frames > 1000 {
        return Err(Error::new(
            "RecursionError",
            "maximum recursion depth exceeded",
        ));
    }
    Ok(())
}

// eci_tuning.py: def number(value, field, minimum=None, maximum=None)
pub fn number(
    value: &Value,
    field: &str,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Result<Value> {
    let value = match value {
        Value::Null => return Ok(Value::Null),
        Value::String(v) if v.is_empty() => return Ok(Value::Null),
        Value::String(v) => v.as_str().and_then(python_str::float_from_str),
        Value::Integer(_) | Value::Float(_) => fast::values::number(value).ok(),
        _ => None,
    }
    .ok_or_else(|| Error::validation(format!("{field} must be a finite number or null")))?;
    if !value.is_finite()
        || minimum.is_some_and(|lo| value < lo)
        || maximum.is_some_and(|hi| value > hi)
    {
        return Err(Error::validation(format!("{field} outside allowed range")));
    }
    Ok(Value::Float(value))
}

// eci_tuning.py: def text(value, field, required=False)
pub fn text(value: &Value, field: &str, required: bool) -> Result<Value> {
    if value == &Value::Null || matches!(value, Value::String(v) if v.is_empty()) {
        if required {
            return Err(Error::validation(format!("{field} is required")));
        }
        return Ok(Value::Null);
    }
    if !matches!(value, Value::String(_)) {
        return Err(Error::validation(format!("{field} must be text")));
    }
    Ok(value.clone())
}

// eci_tuning.py: def validate_manifest(manifest)
pub fn validate_manifest(manifest: &Value) -> Result<()> {
    if !matches!(get(manifest, "status"), Value::String(status) if status.as_str().is_some_and(|s| STATUSES.contains(&s)))
    {
        return Err(Error::validation("invalid manifest status"));
    }
    let sampling = get(manifest, "sampling");
    if sampling.truthy() {
        let ci = get(mapping(sampling)?, "ci_level");
        if !matches!(ci, Value::Null | Value::Float(0.9)) {
            return Err(Error::validation("manifest CI level is not 90%"));
        }
    }
    Ok(())
}

// eci_tuning.py: def comparability(row, hint=None)
fn hashable(value: &Value) -> Result<()> {
    if matches!(value, Value::Array(_) | Value::Object(_)) {
        return Err(Error::new(
            "TypeError",
            format!("unhashable type: '{}'", type_name(value)),
        ));
    }
    Ok(())
}

// eci_tuning.py: def comparability(row, hint=None)
pub fn comparability(row: &Value, hint: Option<&str>) -> Result<Value> {
    let settings = get(mapping(row)?, "settings");
    if !matches!(settings, Value::Object(_) | Value::Null) {
        return Err(Error::validation("settings must be an object"));
    }
    let configuration = get(row, "configuration_label");
    let fallback = match configuration {
        Value::String(label) if label.starts_with("pipeline-configured") => {
            Some("pipeline_configured")
        }
        Value::String(label) if label == "baseline" => Some("baseline_protocol"),
        _ => hint,
    };
    let label = row
        .get("comparability_class")
        .or_else(|| row.get("comparability"));
    let label = match label {
        Some(v) if !v.truthy() => Some("unclassified"),
        Some(v) => {
            hashable(v)?;
            v.as_str()
        }
        None => Some(fallback.filter(|v| !v.is_empty()).unwrap_or("unclassified")),
    };
    let mut label = match label {
        Some("epoch_comparable" | "epoch-comparable") => Some("baseline_protocol"),
        Some("pipeline-configured") => Some("pipeline_configured"),
        other => other,
    };
    let components = match get(row, "components") {
        Value::Object(fields) => fields.as_slice(),
        _ => &[],
    };
    let mut markers = ["model_id", "model", "scoring", "protocol", "scorer_id"]
        .into_iter()
        .filter_map(|key| row.get(key))
        .chain(settings.get("scorer_id"))
        .chain(components.iter().filter_map(|(_, c)| c.get("scorer_id")));
    if markers.any(|v| {
        let marker = py_str(v).to_lowercase();
        ["lenient", "pipecfg", "pipeline-configured"]
            .iter()
            .any(|word| marker.contains(word))
    }) {
        if label == Some("baseline_protocol") {
            return Err(Error::validation(
                "lenient scoring cannot be baseline_protocol",
            ));
        }
        label = Some("pipeline_configured");
    }
    label
        .filter(|name| CLASSES.contains(name))
        .map(s)
        .ok_or_else(|| Error::validation("unknown comparability_class"))
}

// eci_tuning.py: def reject_fast_marker(value)
fn reject_marker_text(value: &json::PyStr) -> Result<()> {
    let value = value.to_lowercase();
    if value.contains(fast::PROTOCOL) || value.contains("agiw_fast_check") {
        return Err(Error::validation(
            "fast checks belong only in fast_checks, never ECI runs or items",
        ));
    }
    Ok(())
}

// eci_tuning.py: def reject_fast_marker(value)
pub fn reject_fast_marker(value: &Value) -> Result<()> {
    if let Value::String(value) = value {
        reject_marker_text(value)?;
    }
    Ok(())
}

// eci_tuning.py: def eci_protocol(row)
fn protocol_alias(row: &Value, frames: usize) -> Result<Option<&json::PyStr>> {
    if !matches!(row, Value::Object(_)) {
        return Err(Error::validation("ECI row must be an object"));
    }
    let mut protocol = None;
    let mut conflict = false;
    for key in PROTOCOL_FIELDS {
        let value = get(row, key);
        match value {
            Value::Null => {}
            Value::String(value) => {
                if !value.is_empty() {
                    check_recursion(frames + 2)?;
                }
                reject_marker_text(value)?;
                if key != "kind" && !value.is_empty() {
                    conflict = protocol.is_some_and(|previous| previous != value);
                    protocol = Some(value);
                }
            }
            _ => return Err(Error::validation(format!("{key} must be text"))),
        }
    }
    if conflict {
        return Err(Error::validation("conflicting protocol aliases"));
    }
    Ok(protocol)
}

// eci_tuning.py: def eci_protocol(row)
pub fn eci_protocol(row: &Value) -> Result<Value> {
    Ok(protocol_alias(row, 0)?.map_or(Value::Null, s))
}

// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
pub fn validate_eci_provenance(
    value: &Value,
    inherited_protocol: Option<&str>,
    dedicated_fast_checks: bool,
) -> Result<()> {
    validate_provenance_at(value, inherited_protocol, dedicated_fast_checks, 1)
}

// eci_tuning.py: def validate_eci_provenance(value, inherited_protocol=None, dedicated_fast_checks=False)
pub(super) fn validate_provenance_at(
    value: &Value,
    inherited_protocol: Option<&str>,
    dedicated_fast_checks: bool,
    caller_frames: usize,
) -> Result<()> {
    let inherited = inherited_protocol.map(json::PyStr::from);
    let mut stack = vec![(
        None,
        value,
        inherited.as_ref(),
        dedicated_fast_checks,
        caller_frames + 1,
    )];
    while let Some((key, value, inherited, dedicated, frames)) = stack.pop() {
        if let Some(key) = key {
            reject_marker_text(key)?;
            if dedicated && key == "fast_checks" {
                if !matches!(value, Value::Array(_)) {
                    return Err(Error::validation("fast_checks must be a collection"));
                }
                continue;
            }
        }
        let helper_frames = match value {
            Value::Array(_) => 0,
            Value::String(_) | Value::Object(_) => 2,
            _ => 1,
        };
        check_recursion(frames + helper_frames)?;
        match value {
            Value::Object(entries) => {
                let protocol = protocol_alias(value, frames + 1)?;
                if inherited.is_some() && protocol.is_some() && inherited != protocol {
                    return Err(Error::validation(
                        "conflicting parent/child protocol fields",
                    ));
                }
                let collection = key.is_none()
                    && dedicated
                    && equal(get(value, "schema_version"), &num(1))
                    && value.contains_key("runs")
                    && value.contains_key("items");
                for (name, child) in entries.iter().rev() {
                    stack.push((
                        Some(name),
                        child,
                        protocol.or(inherited),
                        collection,
                        frames + 1,
                    ));
                }
            }
            Value::Array(values) => {
                for child in values.iter().rev() {
                    stack.push((None, child, inherited, false, frames + 1));
                }
            }
            _ => reject_fast_marker(value)?,
        }
    }
    Ok(())
}

pub(super) fn run_conditions(row: &Value, run: &mut Value) -> Result<()> {
    for key in IDENTITY.into_iter().chain(COMPARISON_IDS) {
        let value = if key == "machine" {
            row.get(key).unwrap_or_else(|| get(row, "host"))
        } else {
            get(row, key)
        };
        let value = text(value, key, false)?;
        run.set(
            key,
            match value {
                Value::String(ref v) if key == "machine" => Value::String(v.to_lowercase()),
                _ => value,
            },
        );
    }
    run.set("settings", settings(row)?);
    Ok(())
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn settings(row: &Value) -> Result<Value> {
    let source = get(row, "settings");
    let mut settings = Value::object(
        SETTINGS
            .into_iter()
            .map(|key| {
                (
                    key,
                    row.get(key).unwrap_or_else(|| get(source, key)).clone(),
                )
            })
            .collect(),
    );
    let scorer = get(&settings, "scorer_id");
    if scorer != &Value::Null
        && !matches!(scorer, Value::String(v) if v.as_str().is_some_and(|s| SCORERS.contains(&s)))
    {
        return Err(Error::validation("unknown scorer_id"));
    }
    for key in [
        "temperature",
        "max_tokens",
        "ctx",
        "n_gpu_layers",
        "reasoning_budget",
        "n_epochs",
    ] {
        let minimum = if key == "n_gpu_layers" { -1.0 } else { 0.0 };
        settings.set(key, number(get(&settings, key), key, Some(minimum), None)?);
    }
    for key in ["prompt_template_id", "system_message"] {
        text(get(&settings, key), key, false)?;
    }
    match get(&settings, "stop") {
        Value::Null => {}
        stop @ Value::String(_) => settings.set("stop", Value::Array(vec![stop.clone()])),
        Value::Array(items) if items.iter().all(|v| matches!(v, Value::String(_))) => {}
        _ => {
            return Err(Error::validation(
                "stop must be text, a list of text, or null",
            ))
        }
    }
    Ok(settings)
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn associations(row: &Value) -> Result<Value> {
    let mut result = Vec::new();
    let associations = get(row, "eci_associations");
    if associations.truthy() {
        for association in iter(associations)?.iter() {
            let id = text(get(mapping(association)?, "fit_id"), "fit_id", true)?;
            let mut entry = Value::object(vec![("fit_id", id)]);
            for key in ["eci", "eci_p05", "eci_p95"] {
                entry.set(key, number(get(association, key), key, None, None)?);
            }
            result.push(entry);
        }
    }
    Ok(Value::Array(result))
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn interval(row: &Value, run: &mut Value) -> Result<()> {
    let from_analysis = row.contains_key("eci") && !row.contains_key("eci_posterior_mean");
    for key in ["eci_posterior_mean", "eci_p05", "eci_p95"] {
        let value = if from_analysis {
            &Value::Null
        } else {
            get(row, key)
        };
        run.set(key, number(value, key, None, None)?);
    }
    match (
        get(run, "eci_p05"),
        get(run, "eci_posterior_mean"),
        get(run, "eci_p95"),
    ) {
        (Value::Null, Value::Null, Value::Null) => return Ok(()),
        (Value::Float(lo), Value::Float(mean), Value::Float(hi))
            if lo <= mean && mean <= hi && get(run, "status") == &s("COMPUTED") => {}
        _ => {
            return Err(Error::validation(
                "ECI requires COMPUTED status and ordered mean/90% CI",
            ))
        }
    }
    if get(run, "partial").truthy()
        || matches!(get(run,"source_status"), Value::String(v) if matches!(v.as_str(), Some("FAILED") | Some("PARTIAL") | Some("NOT_RUN") | Some("NOT_COMPUTED")))
    {
        return Err(Error::validation(
            "failed, partial or pending source cannot admit computed ECI",
        ));
    }
    Ok(())
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn diagnostics(row: &Value) -> Result<Value> {
    let source = get(row, "diagnostics");
    if source.truthy() && !matches!(source, Value::Object(_)) {
        return Err(Error::validation("diagnostics must be an object"));
    }
    let status = row
        .get("diagnostic_status")
        .unwrap_or_else(|| get(source, "status"));
    let mut result = Value::object(vec![("status", status.clone())]);
    for key in ["divergences", "max_rhat", "min_bulk_ess"] {
        let value = row.get(key).unwrap_or_else(|| get(source, key));
        result.set(key, number(value, key, Some(0.0), None)?);
    }
    Ok(result)
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None) with the component union sorted by name
fn components(row: &Value, run: &Value) -> Result<Value> {
    let empty = Value::object(vec![]);
    let [components, raw, normalized] = ["components", "component_raw_scores", "normalized_scores"]
        .map(|key| row.get(key).filter(|v| v.truthy()).unwrap_or(&empty));
    let maps = [components, raw, normalized];
    if !maps.iter().all(|v| matches!(v, Value::Object(_))) {
        return Err(Error::validation("component score maps must be objects"));
    }
    let settings = at(run, "settings");
    let status = get(row, "status");
    let partial = at(run, "partial").truthy();
    let failed = matches!(status, Value::String(v) if matches!(v.as_str(), Some("FAILED")|Some("NOT_RUN")|Some("PARTIAL")));
    let benchmark = match at(run, "benchmark") {
        Value::String(name) if at(run, "aggregate_score") != &Value::Null => Some(name),
        _ => None,
    };
    let names: BTreeSet<_> = maps
        .into_iter()
        .flat_map(pairs)
        .map(|(name, _)| name)
        .collect();
    let mut entries = Vec::with_capacity(names.len());
    for name in names {
        let component = components.get(name).unwrap_or(&empty);
        let admitted = component.get("admitted");
        if !matches!(admitted, None | Some(Value::Bool(_))) {
            return Err(Error::validation("component admitted must be boolean"));
        }
        let scorer = get(component, "scorer_id");
        if scorer != &Value::Null
            && !matches!(scorer, Value::String(v) if v.as_str().is_some_and(|s| SCORERS.contains(&s)))
        {
            return Err(Error::validation("unknown component scorer_id"));
        }
        let score = if matches!(component, Value::Object(_)) {
            component.get("score").unwrap_or_else(|| get(raw, name))
        } else {
            component
        };
        let normalized_score = component
            .get("normalized_score")
            .unwrap_or_else(|| get(normalized, name));
        let admitted = admitted.map_or_else(
            || status == &s("COMPUTED") || get(component, "status") == &s("OK"),
            Value::truthy,
        ) && !failed
            && !partial;
        let setting = |key| {
            component
                .get(key)
                .unwrap_or_else(|| at(settings, key))
                .clone()
        };
        entries.push((
            name.to_owned(),
            Value::object(vec![
                (
                    "score",
                    number(score, "component score", Some(0.0), Some(1.0))?,
                ),
                (
                    "normalized_score",
                    number(normalized_score, "normalized score", None, None)?,
                ),
                (
                    "n",
                    number(get(component, "n"), "component n", Some(0.0), None)?,
                ),
                (
                    "stderr",
                    number(
                        get(component, "stderr"),
                        "component stderr",
                        Some(0.0),
                        None,
                    )?,
                ),
                ("scorer_id", setting("scorer_id")),
                ("prompt_template_id", setting("prompt_template_id")),
                ("admitted", Value::Bool(admitted)),
            ]),
        ));
    }
    let mut result = Value::Object(entries);
    if let Some(name) = benchmark {
        let admitted = at(run, "source_status") == &s("OK")
            && at(run, "admitted_score") != &Value::Null
            && !partial;
        let mut entry = Value::object(vec![
            ("score", at(run, "aggregate_score").clone()),
            ("normalized_score", Value::Null),
            ("n", at(run, "n").clone()),
            ("stderr", at(run, "stderr").clone()),
            ("scorer_id", at(settings, "scorer_id").clone()),
            (
                "prompt_template_id",
                at(settings, "prompt_template_id").clone(),
            ),
            ("admitted", Value::Bool(admitted)),
        ]);
        if let Some(explicit) = result.get(name) {
            let excluded =
                components.get(name).and_then(|v| v.get("admitted")) == Some(&Value::Bool(false));
            let score = at(explicit, "score");
            let agrees = score == &Value::Null || score == at(run, "aggregate_score");
            if agrees || !admitted || excluded {
                entry.set("normalized_score", at(explicit, "normalized_score").clone());
                if score != &Value::Null {
                    entry.set("score", score.clone());
                }
                for key in ["n", "stderr"] {
                    if at(explicit, key) != &Value::Null || !agrees {
                        entry.set(key, at(explicit, key).clone());
                    }
                }
                for key in ["scorer_id", "prompt_template_id"] {
                    if at(explicit, key) != &Value::Null {
                        entry.set(key, at(explicit, key).clone());
                    }
                }
                entry.set("admitted", Value::Bool(admitted && !excluded));
            }
        }
        result.set(name, entry);
    }
    Ok(result)
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
pub fn normalize_run(row: &Value, hint: Option<&str>, run_id: Option<&str>) -> Result<Value> {
    normalize_run_with_id(row, hint, run_id.map(json::PyStr::from), MODULE_FRAMES)
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
pub(super) fn normalize_run_with_id(
    row: &Value,
    hint: Option<&str>,
    run_id: Option<json::PyStr>,
    caller_frames: usize,
) -> Result<Value> {
    if !matches!(row, Value::Object(_)) {
        return Err(Error::validation("run must be an object"));
    }
    validate_provenance_at(row, None, false, caller_frames + 1)?;
    let protocol_id = eci_protocol(row)?;
    let id = row
        .get("run_id")
        .filter(|v| v.truthy())
        .cloned()
        .or_else(|| run_id.map(s))
        .unwrap_or(Value::Null);
    let id = text(&id, "run_id", true)?;
    let model = row
        .get("model")
        .filter(|v| v.truthy())
        .unwrap_or_else(|| get(row, "model_id"));
    let model = text(model, "model", true)?;
    let source = get(row, "status");
    hashable(source)?;
    let status = match source {
        Value::String(v)
            if matches!(
                v.as_str(),
                Some("OK") | Some("PARTIAL") | Some("ECI_NOT_COMPUTED")
            ) =>
        {
            s("NOT_COMPUTED")
        }
        v if !v.truthy() => s("NOT_COMPUTED"),
        v => v.clone(),
    };
    let mut run = Value::object(vec![
        ("run_id", id),
        ("model", model),
        ("status", status),
        ("comparability_class", comparability(row, hint)?),
        ("protocol_id", protocol_id),
        ("reason", text(get(row, "reason"), "reason", false)?),
        (
            "source_status",
            text(
                row.get("source_status").unwrap_or(source),
                "source_status",
                false,
            )?,
        ),
    ]);
    let partial = row.get("partial").unwrap_or(const { &Value::Bool(false) });
    if !matches!(partial, Value::Bool(_)) {
        return Err(Error::validation("partial must be boolean"));
    }
    run.set("partial", partial.clone());
    run.set(
        "admitted_score",
        number(
            get(row, "admitted_score"),
            "admitted_score",
            Some(0.0),
            Some(1.0),
        )?,
    );
    if !matches!(at(&run,"status"), Value::String(v) if v.as_str().is_some_and(|s| STATUSES.contains(&s)))
    {
        return Err(Error::validation("unknown run status"));
    }
    run_conditions(row, &mut run)?;
    for key in METRICS {
        let alias = match key {
            "memory_bytes" => "mem_bytes",
            "gpu_memory_bytes" => "gpu_mem_bytes",
            _ => key,
        };
        let value = row.get(key).unwrap_or_else(|| get(row, alias));
        run.set(key, number(value, key, Some(0.0), None)?);
    }
    run.set(
        "benchmark",
        text(get(row, "benchmark"), "benchmark", false)?,
    );
    run.set("eci_associations", associations(row)?);
    run.set(
        "aggregate_score",
        number(
            row.get("aggregate_score")
                .unwrap_or_else(|| get(row, "score")),
            "aggregate_score",
            Some(0.0),
            Some(1.0),
        )?,
    );
    run.set(
        "n",
        number(
            row.get("n").unwrap_or_else(|| get(row, "n_items")),
            "n",
            Some(0.0),
            None,
        )?,
    );
    run.set(
        "stderr",
        number(get(row, "stderr"), "stderr", Some(0.0), None)?,
    );
    interval(row, &mut run)?;
    run.set("diagnostics", diagnostics(row)?);
    run.set("components", components(row, &run)?);
    Ok(run)
}

// eci_tuning.py: def normalize_item(row)
fn item_run(row: &Value, frames: usize) -> Result<Value> {
    let mut record = if matches!(row, Value::Object(_)) {
        row.clone()
    } else {
        let mut record = Value::object(vec![]);
        for (index, entry) in iter(row)?.iter().enumerate() {
            let pair = iter(entry).map_err(|_| {
                Error::new(
                    "TypeError",
                    format!(
                        "cannot convert dictionary update sequence element #{index} to a sequence"
                    ),
                )
            })?;
            let [key, value] = &*pair else {
                return Err(Error::new(
                    "ValueError",
                    format!(
                        "dictionary update sequence element #{index} has length {}; 2 is required",
                        pair.len()
                    ),
                ));
            };
            hashable(key)?;
            if let Value::String(name) = key {
                record.set(name, value.clone());
            }
        }
        record
    };
    record.set("status", s("NOT_COMPUTED"));
    normalize_run_with_id(&record, None, None, frames)
}

// eci_tuning.py: def normalize_item(row)
pub fn normalize_item(row: &Value) -> Result<Value> {
    normalize_item_at(row, MODULE_FRAMES)
}

// eci_tuning.py: def normalize_item(row)
pub(super) fn normalize_item_at(row: &Value, caller_frames: usize) -> Result<Value> {
    let run = item_run(row, caller_frames + 1)?;
    let mut item = Value::object(
        ["run_id", "model", "comparability_class", "protocol_id"]
            .into_iter()
            .chain(IDENTITY)
            .chain(METRICS)
            .map(|key| (key, at(&run, key).clone()))
            .collect(),
    );
    mapping(row)?;
    for key in ["inference_id", "split"] {
        item.set(key, text(get(row, key), key, false)?);
    }
    for (key, value) in pairs(at(&run, "settings")) {
        item.set(key, value.clone());
    }
    for key in ["benchmark", "item_id", "scorer_id"] {
        item.set(key, text(get(row, key), key, true)?);
    }
    if !at(&item, "scorer_id")
        .as_str()
        .is_some_and(|id| SCORERS.contains(&id))
    {
        return Err(Error::validation("unknown scorer_id"));
    }
    for key in ["gold", "parsed_answer", "finish_reason"] {
        item.set(key, get(row, key).clone());
    }
    for key in ["correct", "truncated"] {
        let value = match get(row, key) {
            Value::Integer(n) if n == "0" || n == "1" => Value::Bool(n == "1"),
            v @ (Value::Null | Value::Bool(_)) => v.clone(),
            _ => return Err(Error::validation(format!("{key} must be boolean or null"))),
        };
        item.set(key, value);
    }
    for key in ["tokens_in", "tokens_out", "epoch"] {
        item.set(key, number(get(row, key), key, Some(0.0), None)?);
    }
    Ok(item)
}
