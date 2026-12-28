use super::*;
use crate::{fraction::Fraction, py_int::PyInt, python_sum};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

// eci_tuning.py: def overlap(a, b)
pub(crate) fn ordered(a: &Value, b: &Value, op: &str) -> Result<Option<Ordering>> {
    use Value::*;
    let fraction = |value: &Value| match value {
        Float(v) => Fraction::from_float(*v),
        Bool(v) => Fraction::from_int(PyInt::from_i128(i128::from(*v))),
        _ => fast::values::frac(value),
    };
    match (a, b) {
        (String(a), String(b)) => Ok(Some(a.cmp(b))),
        (Array(a), Array(b)) => {
            for (x, y) in a.iter().zip(b) {
                if !crate::inference_stats::items_match(x, y) {
                    return ordered(x, y, op);
                }
            }
            Ok(Some(a.len().cmp(&b.len())))
        }
        (Float(a), Float(b)) => Ok(a.partial_cmp(b)),
        (Integer(_) | Float(_) | Bool(_), Integer(_) | Float(_) | Bool(_)) => {
            if let Float(v) = a {
                if !v.is_finite() {
                    return Ok(v.partial_cmp(&0.0));
                }
            }
            if let Float(v) = b {
                if !v.is_finite() {
                    return Ok(0.0_f64.partial_cmp(v));
                }
            }
            Ok(Some(fraction(a).compare(&fraction(b))))
        }
        _ => Err(Error::new(
            "TypeError",
            format!(
                "'{op}' not supported between instances of '{}' and '{}'",
                type_name(a),
                type_name(b)
            ),
        )),
    }
}

// eci_tuning.py: def overlap(a, b)
pub fn overlap(a: &Value, b: &Value) -> Result<bool> {
    for row in [a, b] {
        mapping(row)?;
        if get(row, "eci_p05") == &Value::Null || get(row, "eci_p95") == &Value::Null {
            return Ok(false);
        }
    }
    let mut low = at(a, "eci_p05");
    let mut high = at(a, "eci_p95");
    if ordered(at(b, "eci_p05"), low, ">")? == Some(Ordering::Greater) {
        low = at(b, "eci_p05");
    }
    if ordered(at(b, "eci_p95"), high, "<")? == Some(Ordering::Less) {
        high = at(b, "eci_p95");
    }
    Ok(ordered(low, high, "<=")?.is_some_and(Ordering::is_le))
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum HashKey {
    Text(json::PyStr),
    Number(String),
    None,
}

// eci_tuning.py: def item_evidence(items)
fn hash_key(value: &Value) -> Result<HashKey> {
    match value {
        Value::Array(_) | Value::Object(_) => Err(Error::new(
            "TypeError",
            format!("unhashable type: '{}'", type_name(value)),
        )),
        Value::String(v) => Ok(HashKey::Text(v.clone())),
        Value::Null => Ok(HashKey::None),
        Value::Bool(v) => Ok(HashKey::Number(u8::from(*v).to_string())),
        Value::Float(v) if v.fract() == 0.0 => Ok(HashKey::Number(PyInt::from_f64(*v).lexeme())),
        _ => Ok(HashKey::Number(json::dumps(value, json::DUMPS_COMPACT))),
    }
}

// eci_tuning.py: def item_evidence(items)
fn evidence<'a>(items: impl IntoIterator<Item = &'a Value>) -> Result<Value> {
    let mut counts = Vec::<(json::PyStr, usize)>::new();
    let mut by_benchmark = BTreeMap::new();
    let mut keys = Vec::new();
    let (mut observed, mut truncated, mut unknown, mut missing) = (0, 0, 0, 0);
    for item in items {
        mapping(item)?;
        let benchmark = get(item, "benchmark");
        let id = get(item, "item_id");
        let index = by_benchmark.entry(hash_key(benchmark)?).or_insert_with(|| {
            let name = match benchmark {
                Value::String(name) => name.clone(),
                value => json::dumps(value, json::DUMPS_COMPACT).into(),
            };
            counts.push((name, 0));
            counts.len() - 1
        });
        counts[*index].1 += 1;
        if matches!(id, Value::Array(_) | Value::Object(_)) {
            hash_key(id)?;
        }
        let mut key = vec![benchmark, id];
        if let Some(epoch) = item.get("epoch").filter(|v| **v != Value::Null) {
            key.push(epoch);
        }
        keys.push(key);
        observed += 1;
        truncated += usize::from(get(item, "truncated") == &Value::Bool(true));
        unknown += usize::from(get(item, "truncated") == &Value::Null);
        let parsed = get(item, "parsed_answer");
        missing += usize::from(
            parsed == &Value::Null || matches!(parsed, Value::String(v) if v.is_empty()),
        );
    }
    let mut error = None;
    keys.sort_by(|a, b| {
        for (x, y) in a.iter().zip(b) {
            if !equal(x, y) {
                match ordered(x, y, "<") {
                    Ok(order) => return order.unwrap_or(Ordering::Equal),
                    Err(err) => {
                        error = Some(err);
                        return Ordering::Equal;
                    }
                }
            }
        }
        a.len().cmp(&b.len())
    });
    if let Some(error) = error {
        return Err(error);
    }
    Ok(Value::object(vec![
        (
            "observed",
            if observed == 0 {
                Value::Null
            } else {
                num(observed)
            },
        ),
        (
            "by_benchmark",
            Value::Object(
                counts
                    .into_iter()
                    .map(|(name, count)| (name, num(count)))
                    .collect(),
            ),
        ),
        (
            "item_keys",
            Value::Array(
                keys.into_iter()
                    .map(|key| Value::Array(key.into_iter().cloned().collect()))
                    .collect(),
            ),
        ),
        ("truncated", num(truncated)),
        ("truncation_unknown", num(unknown)),
        ("parsed_missing", num(missing)),
        ("missing_parsed_answer", num(missing)),
    ]))
}

// eci_tuning.py: def item_evidence(items)
pub fn item_evidence(items: &Value) -> Result<Value> {
    evidence(iter(items)?.iter())
}

// eci_tuning.py: def compare_runs(a, b)
fn fields_or_empty<'a>(row: &'a Value, key: &str) -> Result<&'a Value> {
    static EMPTY: Value = Value::Object(Vec::new());
    let value = get(row, key);
    if value.truthy() {
        mapping(value)
    } else {
        Ok(&EMPTY)
    }
}

// eci_tuning.py: def compare_runs(a, b)
fn item_set(row: &Value) -> Result<BTreeMap<Vec<HashKey>, usize>> {
    let mut result = BTreeMap::new();
    if let Some(keys) = fields_or_empty(row, "item_evidence")?.get("item_keys") {
        for tuple in iter(keys)?.iter() {
            let key = iter(tuple)?.iter().map(hash_key).collect::<Result<_>>()?;
            *result.entry(key).or_default() += 1;
        }
    }
    Ok(result)
}

// eci_tuning.py: def compare_runs(a, b)
fn positive_integer(n: &Value) -> Result<bool> {
    match n {
        Value::Integer(v) => Ok(v != "0" && !v.starts_with('-')),
        Value::Float(v) if v.is_nan() => Err(Error::new(
            "ValueError",
            "cannot convert float NaN to integer",
        )),
        Value::Float(v) if *v == f64::INFINITY => Err(Error::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Value::Float(v) => Ok(*v > 0.0 && v.fract() == 0.0),
        _ => Ok(false),
    }
}

// eci_tuning.py: def compare_runs(a, b)
fn component_reasons(
    left: &Value,
    right: &Value,
    reasons: &mut BTreeSet<json::PyStr>,
) -> Result<()> {
    let names = |components: &Value| {
        pairs(components)
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<_>>()
    };
    let (left_names, right_names) = (names(left), names(right));
    if left_names.is_empty() || left_names != right_names {
        reasons.insert("component coverage differs or is unknown".into());
    }
    for name in left_names.intersection(&right_names) {
        let a = mapping(get(left, name))?;
        let b = mapping(get(right, name))?;
        for key in [
            "score",
            "normalized_score",
            "n",
            "scorer_id",
            "prompt_template_id",
        ] {
            if get(a, key) == &Value::Null || get(b, key) == &Value::Null {
                reasons.insert(name.clone() + "." + key + " unknown");
            }
        }
        if !get(a, "admitted").truthy() || !get(b, "admitted").truthy() {
            reasons.insert(name.clone() + " not admitted");
        }
        for key in ["n", "scorer_id", "prompt_template_id"] {
            if !equal(get(a, key), get(b, key)) {
                reasons.insert(name.clone() + "." + key + " differs");
            }
        }
        if !positive_integer(get(a, "n"))? || !positive_integer(get(b, "n"))? {
            reasons.insert(name.clone() + ".n must be a positive integer");
        }
    }
    Ok(())
}

// eci_tuning.py: def compare_runs(a, b)
fn evidence_reasons(
    row: &Value,
    components: &Value,
    reasons: &mut BTreeSet<json::PyStr>,
) -> Result<()> {
    let empty;
    let mut attached = get(row, "item_evidence");
    if !attached.truthy() {
        empty = evidence([])?;
        attached = &empty;
    }
    if get(attached, "observed") == &Value::Null {
        reasons.insert("observed item count unknown".into());
    }
    for (name, component) in pairs(components) {
        let count = match attached.get("by_benchmark") {
            Some(counts) => get(mapping(counts)?, name),
            None => &Value::Null,
        };
        if !equal(count, get(mapping(component)?, "n")) {
            reasons.insert(name.clone() + " observed item count differs from denominator");
        }
    }
    for key in ["truncated", "truncation_unknown", "parsed_missing"] {
        let value = get(attached, key);
        if value == &Value::Null || value.truthy() {
            reasons.insert(format!("item evidence: {key}").into());
        }
    }
    Ok(())
}

// eci_tuning.py: def compare_runs(a, b)
pub fn compare_runs(left: &Value, right: &Value) -> Result<Value> {
    mapping(left)?;
    mapping(right)?;
    let mut reasons = BTreeSet::<json::PyStr>::new();
    for key in [
        "comparability_class",
        "hardware_profile_id",
        "dataset_artifact_id",
        "protocol_id",
        "settings_id",
        "machine",
        "backend",
        "backend_version",
    ] {
        if !get(left, key).truthy() || !get(right, key).truthy() {
            reasons.insert(format!("{key} unknown").into());
        } else if !equal(get(left, key), get(right, key)) {
            reasons.insert(format!("{key} differs").into());
        }
    }
    for row in [left, right] {
        if !get(row, "model_artifact_id").truthy() {
            reasons.insert("model_artifact_id unknown".into());
        }
        if get(row, "status") != &s("COMPUTED")
            || get(row, "partial").truthy()
            || get(fields_or_empty(row, "diagnostics")?, "status") != &s("PASS")
        {
            reasons.insert("complete computed result with passing diagnostics required".into());
        }
    }
    let (a, b) = (
        get(left, "model_artifact_id"),
        get(right, "model_artifact_id"),
    );
    if equal(a, b) {
        if get(left, "quant") == &Value::Null || get(right, "quant") == &Value::Null {
            reasons.insert("quant unknown".into());
        } else if !equal(get(left, "quant"), get(right, "quant")) {
            reasons.insert("quant differs for the same model artifact".into());
        }
    } else if a.truthy() && b.truthy() && equal(get(left, "model"), get(right, "model")) {
        reasons.insert("model artifact differs for the same model".into());
    }
    let (a, b) = (
        fields_or_empty(left, "settings")?,
        fields_or_empty(right, "settings")?,
    );
    for key in SETTINGS {
        if get(a, key) == &Value::Null || get(b, key) == &Value::Null {
            reasons.insert(format!("settings.{key} unknown").into());
        } else if !equal(get(a, key), get(b, key)) {
            reasons.insert(format!("settings.{key} differs").into());
        }
    }
    let (a, b) = (
        fields_or_empty(left, "components")?,
        fields_or_empty(right, "components")?,
    );
    component_reasons(a, b, &mut reasons)?;
    let (left_set, right_set) = (item_set(left)?, item_set(right)?);
    if left_set.is_empty() || right_set.is_empty() {
        reasons.insert("item set unknown".into());
    } else if left_set != right_set {
        reasons.insert("item set differs".into());
    }
    evidence_reasons(left, a, &mut reasons)?;
    evidence_reasons(right, b, &mut reasons)?;
    let known = [left, right].into_iter().all(|row| {
        ["eci_p05", "eci_posterior_mean", "eci_p95"]
            .into_iter()
            .all(|key| get(row, key) != &Value::Null)
    });
    let relation = if !known {
        reasons.insert("ECI interval unknown".into());
        "unknown"
    } else if overlap(left, right)? {
        "overlap"
    } else {
        "disjoint"
    };
    let uncertainty = if !reasons.is_empty() {
        "Not comparable; no winner established."
    } else if relation == "overlap" {
        "90% posterior intervals overlap; no clean winner."
    } else {
        "90% posterior intervals do not overlap; causal superiority is not established."
    };
    Ok(Value::object(vec![
        ("left_run_id", required(left, "run_id")?.clone()),
        ("right_run_id", required(right, "run_id")?.clone()),
        ("comparable", Value::Bool(reasons.is_empty())),
        (
            "reasons",
            Value::Array(reasons.into_iter().map(Value::string).collect()),
        ),
        ("interval_relation", s(relation)),
        ("uncertainty", s(uncertainty)),
    ]))
}

// eci_tuning.py: def performance(rows, items, metric)
fn measured_value(value: &Value) -> std::result::Result<f64, python_sum::FloatError> {
    let message = match value {
        Value::Float(_) | Value::Integer(_) => return fast::values::number(value),
        Value::Bool(v) => return Ok(f64::from(*v)),
        Value::String(_) => "must be real number, not str",
        Value::Array(_) => "must be real number, not list",
        Value::Object(_) => "must be real number, not dict",
        Value::Null => unreachable!(),
    };
    Err(python_sum::FloatError {
        code: "TYPEERROR",
        message,
    })
}

// eci_tuning.py: def performance(rows, items, metric)
fn metrics<'a>(
    rows: impl IntoIterator<Item = &'a Value>,
    items: &[Value],
    metric: &str,
) -> Result<(Value, Value)> {
    let mut measured = Vec::new();
    let mut unknown = Vec::new();
    for row in rows {
        let mut observed = Vec::new();
        for item in items {
            if equal(required(item, "run_id")?, required(row, "run_id")?) {
                observed.push(item);
            }
        }
        let mut values = Vec::new();
        for item in &observed {
            let value = required(item, metric)?;
            if value != &Value::Null {
                values.push(value);
            }
        }
        let mut value = required(row, metric)?.clone();
        let id = required(row, "run_id")?;
        let mut basis = "provided run metric";
        let mut count = Value::Null;
        if value == Value::Null {
            if values.is_empty() {
                unknown.push(id.clone());
                continue;
            }
            let total = python_sum::try_fsum(values.iter().map(|v| measured_value(v)))?;
            value = Value::Float(total / values.len() as f64);
            basis = "mean of measured items; includes API/prefill/transport time for latency";
            count = num(values.len());
        }
        measured.push(Value::object(vec![
            ("run_id", id.clone()),
            ("model", required(row, "model")?.clone()),
            (metric, value),
            (
                "measurement",
                Value::object(vec![
                    ("basis", s(basis)),
                    ("n_measured", count),
                    (
                        "n_items",
                        if observed.is_empty() {
                            Value::Null
                        } else {
                            num(observed.len())
                        },
                    ),
                ]),
            ),
            ("status", required(row, "status")?.clone()),
        ]));
    }
    Ok((Value::Array(measured), Value::Array(unknown)))
}

// eci_tuning.py: def performance(rows, items, metric)
pub fn performance(rows: &Value, items: &Value, metric: &str) -> Result<(Value, Value)> {
    let rows = iter(rows)?;
    if rows.is_empty() {
        return Ok((Value::Array(Vec::new()), Value::Array(Vec::new())));
    }
    metrics(rows.iter(), &iter(items)?, metric)
}

// eci_tuning.py: def rank(data)
fn component_ranks(rows: &[&Value]) -> Result<Value> {
    let mut groups = Vec::<(String, Vec<Value>)>::new();
    let mut indices = BTreeMap::new();
    for row in rows {
        let components = required(row, "components")?;
        let Value::Object(components) = components else {
            return Err(Error::new(
                "AttributeError",
                format!(
                    "'{}' object has no attribute 'items'",
                    type_name(components)
                ),
            ));
        };
        for (benchmark, component) in components {
            if required(component, "score")? == &Value::Null
                || !required(component, "admitted")?.truthy()
            {
                continue;
            }
            let key = json::dumps(
                &Value::Array(vec![
                    s(benchmark),
                    required(component, "scorer_id")?.clone(),
                    required(component, "prompt_template_id")?.clone(),
                    required(row, "protocol_id")?.clone(),
                ]),
                json::Dumps {
                    sort_keys: false,
                    ..json::DUMPS_DEFAULT_SORTED
                },
            );
            let index = indices.entry(key.clone()).or_insert_with(|| {
                groups.push((key, Vec::new()));
                groups.len() - 1
            });
            let mut ranked = Value::object(vec![
                ("run_id", required(row, "run_id")?.clone()),
                ("model", required(row, "model")?.clone()),
            ]);
            for (key, value) in pairs(component) {
                ranked.set(key, value.clone());
            }
            groups[*index].1.push(ranked);
        }
    }
    Ok(Value::Object(
        groups
            .into_iter()
            .map(|(key, rows)| (key.into(), Value::Array(rows)))
            .collect(),
    ))
}

// eci_tuning.py: def rank(data)
fn class_ranking(
    rows: &[&Value],
    computed: Vec<Value>,
    comparisons: &[Value],
    items: &[Value],
) -> Result<Value> {
    let mut notes = BTreeSet::new();
    for (index, a) in computed.iter().enumerate() {
        for b in &computed[index + 1..] {
            if overlap(a, b)? {
                notes.insert(
                    py_str(at(a, "run_id"))
                        + " / "
                        + &py_str(at(b, "run_id"))
                        + ": 90% CIs overlap; no clean winner.",
                );
            }
        }
    }
    if computed.len() == 1 {
        notes.insert("Only one computed ECI in this class; no overall winner established.".into());
    }
    for row in &computed {
        if required(required(row, "diagnostics")?, "status")? != &s("PASS") {
            notes.insert(
                py_str(at(row, "run_id"))
                    + ": diagnostics not PASS; excluded from recommendations.",
            );
        }
    }
    let groups = component_ranks(rows)?;
    let (latency, unknown_latency) = metrics(rows.iter().copied(), items, "latency_s")?;
    let (cost, unknown_cost) = metrics(rows.iter().copied(), items, "cost_usd")?;
    let ids = rows
        .iter()
        .map(|row| hash_key(at(row, "run_id")))
        .collect::<Result<BTreeSet<_>>>()?;
    let mut relevant = Vec::new();
    for pair in comparisons {
        if ids.contains(&hash_key(at(pair, "left_run_id"))?)
            || ids.contains(&hash_key(at(pair, "right_run_id"))?)
        {
            relevant.push(pair.clone());
        }
    }
    Ok(Value::object(vec![
        ("eci", Value::Array(computed)),
        (
            "notes",
            Value::Array(notes.into_iter().map(Value::string).collect()),
        ),
        ("comparisons", Value::Array(relevant)),
        ("components", groups),
        ("latency", latency),
        ("cost", cost),
        ("unknown_latency", unknown_latency),
        ("unknown_cost", unknown_cost),
    ]))
}

// eci_tuning.py: def rank(data)
pub fn rank(data: &Value) -> Result<Value> {
    rank_at(data, MODULE_FRAMES + 1)
}

// eci_tuning.py: def rank(data)
pub(super) fn rank_at(data: &Value, frames: usize) -> Result<Value> {
    validate_provenance_at(data, None, true, frames)?;
    mapping(data)?;
    let empty = Value::Array(Vec::new());
    let items = iter(data.get("items").unwrap_or(&empty))?;
    let mut observed = BTreeMap::<HashKey, Vec<&Value>>::new();
    for item in items.iter() {
        observed
            .entry(hash_key(required(item, "run_id")?)?)
            .or_default()
            .push(item);
    }
    let runs = iter(required(data, "runs")?)?;
    let mut evidence_by_run = BTreeMap::new();
    for row in runs.iter() {
        let id = hash_key(required(row, "run_id")?)?;
        let attached = observed.get(&id).map_or(&[][..], Vec::as_slice);
        evidence_by_run.insert(id, evidence(attached.iter().copied())?);
    }
    let mut computed = Vec::new();
    for row in runs.iter() {
        if required(row, "status")? == &s("COMPUTED")
            && required(row, "eci_posterior_mean")? != &Value::Null
        {
            let mut row = row.clone();
            let key = hash_key(at(&row, "run_id"))?;
            row.set("item_evidence", evidence_by_run[&key].clone());
            computed.push(row);
        }
    }
    let mut comparisons = Vec::new();
    for (index, a) in computed.iter().enumerate() {
        for b in &computed[index + 1..] {
            comparisons.push(compare_runs(a, b)?);
        }
    }
    let mut result = Value::object(Vec::new());
    for label in CLASSES {
        let class = s(label);
        let mut rows = Vec::new();
        for row in runs.iter() {
            if required(row, "comparability_class")? == &class {
                rows.push(row);
            }
        }
        let selected = computed
            .iter()
            .filter(|row| at(row, "comparability_class") == &class)
            .cloned()
            .collect();
        result.set(label, class_ranking(&rows, selected, &comparisons, &items)?);
    }
    let checks = data.get("fast_checks").unwrap_or(&empty);
    iter(checks)?;
    result.set(
        "fast_check",
        Value::object(vec![
            ("label", s("fast check")),
            ("hardware_views", fast::rank(checks)?),
        ]),
    );
    Ok(result)
}

// eci_tuning.py: def recommend(data)
pub fn recommend(data: &Value) -> Result<Value> {
    recommend_at(data, MODULE_FRAMES + 1)
}

// eci_tuning.py: def recommend(data)
pub(super) fn recommend_at(data: &Value, frames: usize) -> Result<Value> {
    validate_provenance_at(data, None, true, frames)?;
    let route = Value::object(vec![
        ("model", Value::Null),
        ("machine", Value::Null),
        ("run_id", Value::Null),
        ("status", s("NOT_COMPUTED")),
        ("confidence", s("unknown")),
        ("eci", Value::Null),
        ("basis", s("No target profile and validated selection rule supplied; task-specific routing outcomes NOT_MEASURED.")),
    ]);
    Ok(Value::object(vec![
        ("schema_version", num(1)),
        (
            "routes",
            Value::object(vec![
                ("general", route.clone()),
                ("reasoning", route.clone()),
                ("coding", route),
            ]),
        ),
        (
            "nisi_mac",
            Value::object(vec![
                ("status", s("NOT_APPLIED")),
                ("author", Value::Null),
                ("reviewer", Value::Null),
                (
                    "requires",
                    s("Two distinct LLMs already resident in Mac LM Studio; no PC artifact."),
                ),
            ]),
        ),
        ("runtime_activation", s("NOT_APPLIED")),
    ]))
}
