use crate::json::{PyStr, Value};
use crate::machine_state::{self, finite_number, observation_age, Key};
use crate::mem_guard_common::{number, py_unicode};
use crate::py_int::PyInt;
use crate::python_str::{decimal_value, int_from_str};
use std::collections::{HashMap, HashSet};
use Value::{Array, Float, Null, Object};

pub const MAP_SCHEMA: &str = "agiw.inference-map.v1";
pub const MAX_MAP_NODES: usize = 128;
pub const MAX_MAP_EDGES: usize = 256;
pub const HEALTH: [&str; 4] = ["ok", "degraded", "down", "not_measured"];
pub const ROLES: [&str; 6] = [
    "machine", "lmstudio", "veritas", "router", "llama", "client",
];
const RATES: [&str; 3] = [
    "promptTokensPerSecond",
    "generationTokensPerSecond",
    "latencyMs",
];
const IDENTITY: [&str; 5] = ["id", "machine", "role", "label", "health"];
const COUNTS: [&str; 7] = [
    "queueDepth",
    "slotsBusy",
    "slotsTotal",
    "contextUsed",
    "contextLimit",
    "vramUsedMiB",
    "vramTotalMiB",
];

#[derive(Debug, PartialEq, Eq)]
pub enum StatsError {
    ValueError(String),
    KeyError(&'static str),
    TypeError(String),
    UnexpectedKeyword(PyStr),
    AttributeError(String),
    OverflowError,
}

impl StatsError {
    // inference_stats.py: def public_map(document)
    pub fn code(&self) -> &'static str {
        match self {
            Self::ValueError(_) => "VALUEERROR",
            Self::KeyError(_) => "KEYERROR",
            Self::TypeError(_) | Self::UnexpectedKeyword(_) => "TYPEERROR",
            Self::AttributeError(_) => "ATTRIBUTEERROR",
            Self::OverflowError => "OVERFLOWERROR",
        }
    }
}

use StatsError::*;
type Outcome<T> = Result<T, StatsError>;

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn field<'a>(row: &'a Value, name: &str) -> &'a Value {
    row.get(name).unwrap_or(const { &Null })
}

// inference_stats.py: def client_nodes(nodes)
pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Integer(_) => "int",
        Float(_) => "float",
        Value::String(_) => "str",
        Array(_) => "list",
        Object(_) => "dict",
    }
}

// inference_stats.py: def client_nodes(nodes)
pub(crate) fn record(row: &Value) -> Outcome<()> {
    if matches!(row, Object(_)) {
        Ok(())
    } else {
        Err(AttributeError(format!(
            "'{}' object has no attribute 'get'",
            type_name(row)
        )))
    }
}

// inference_stats.py: def edges_for(nodes)
pub(crate) fn required<'a>(row: &'a Value, key: &'static str) -> Outcome<&'a Value> {
    match row {
        Object(_) => row.get(key).ok_or(KeyError(key)),
        Array(_) => Err(TypeError(
            "list indices must be integers or slices, not str".into(),
        )),
        Value::String(_) => Err(TypeError(
            "string indices must be integers, not 'str'".into(),
        )),
        _ => Err(TypeError(format!(
            "'{}' object is not subscriptable",
            type_name(row)
        ))),
    }
}

// inference_stats.py: def client_nodes(nodes)
pub(crate) fn records(value: &Value) -> Outcome<&[Value]> {
    match value {
        Array(rows) => Ok(rows),
        Object(_) | Value::String(_) if !value.truthy() => Ok(&[]),
        Object(_) | Value::String(_) => {
            Err(AttributeError("'str' object has no attribute 'get'".into()))
        }
        _ => Err(TypeError(format!(
            "'{}' object is not iterable",
            type_name(value)
        ))),
    }
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn string(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => s.as_str(),
        _ => None,
    }
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn count(value: &Value) -> Option<&str> {
    match value {
        Value::Integer(s) if !s.starts_with('-') => Some(s),
        _ => None,
    }
}

// inference_stats.py: def _text(value, limit)
pub fn text(value: &Value, limit: usize) -> Outcome<Value> {
    match value {
        Null => Ok(Null),
        Value::String(s)
            if !s.is_empty()
                && !s.contains("\0")
                && crate::json::text::codepoints(s).count() <= limit =>
        {
            Ok(value.clone())
        }
        _ => Err(ValueError("text".into())),
    }
}

// inference_stats.py: def _models(models)
fn rows(
    value: &Value,
    name: &str,
    max: usize,
    id_limit: usize,
    extra: &str,
    limit: usize,
) -> Outcome<Value> {
    let invalid = || ValueError(name.into());
    let Array(items) = value else {
        return Err(invalid());
    };
    if items.len() > max {
        return Err(invalid());
    }
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        if !matches!(item, Object(_)) {
            return Err(invalid());
        }
        let id = text(field(item, "id"), id_limit)?;
        let other = text(field(item, extra), limit)?;
        if id == Null {
            return Err(invalid());
        }
        result.push(Value::object(vec![("id", id), (extra, other)]));
    }
    Ok(Array(result))
}

// inference_stats.py: def _models(models)
pub fn models(value: &Value) -> Outcome<Value> {
    rows(value, "models", 16, 1024, "upstream", 200)
}

// inference_stats.py: def _callers(callers)
pub fn callers(value: &Value) -> Outcome<Value> {
    rows(value, "callers", 8, 80, "label", 80)
}

// inference_stats.py: def edges_for(nodes)
pub(crate) fn key(value: &Value) -> Outcome<Key<'_>> {
    if matches!(value, Float(n) if n.is_nan()) {
        return Ok(Key::Float(f64::NAN.to_bits()));
    }
    machine_state::key(value)
        .map_err(|_| TypeError(format!("unhashable type: '{}'", type_name(value))))
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn member(value: &Value, choices: &[&str]) -> Outcome<Value> {
    key(value)?;
    Ok(if string(value).is_some_and(|s| choices.contains(&s)) {
        value.clone()
    } else {
        Null
    })
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
pub fn make_node(source: &Value) -> Outcome<Value> {
    if let Object(fields) = source {
        for (name, _) in fields {
            if !name.as_str().is_some_and(|name| {
                IDENTITY.contains(&name)
                    || RATES.contains(&name)
                    || COUNTS.contains(&name)
                    || matches!(
                        name,
                        "endpoint"
                            | "modelId"
                            | "upstream"
                            | "reason"
                            | "observedAt"
                            | "detail"
                            | "models"
                            | "callers"
                    )
            }) {
                return Err(UnexpectedKeyword(
                    PyStr::from("make_node() got an unexpected keyword argument '") + name + "'",
                ));
            }
        }
    }
    let missing: Vec<_> = IDENTITY
        .iter()
        .filter(|name| !source.contains_key(*name))
        .map(|name| format!("'{name}'"))
        .collect();
    if let Some((last, others)) = missing.split_last() {
        let (plural, names) = match others {
            [] => ("", last.clone()),
            [first] => ("s", format!("{first} and {last}")),
            _ => ("s", format!("{}, and {last}", others.join(", "))),
        };
        return Err(TypeError(format!(
            "make_node() missing {} required keyword-only argument{plural}: {names}",
            missing.len()
        )));
    }
    node_fields(source)
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn node_fields(source: &Value) -> Outcome<Value> {
    let get = |name| field(source, name);
    let mut node = Value::object(vec![
        ("id", text(get("id"), 80)?),
        ("machine", text(get("machine"), 32)?),
        ("role", member(get("role"), &ROLES)?),
        ("label", text(get("label"), 80)?),
        ("endpoint", text(get("endpoint"), 80)?),
        ("modelId", text(get("modelId"), 1024)?),
        ("upstream", text(get("upstream"), 200)?),
        ("health", member(get("health"), &HEALTH)?),
        ("reason", text(get("reason"), 64)?),
        ("observedAt", text(get("observedAt"), 40)?),
    ]);
    let detail = text(get("detail"), 240)?;
    if IDENTITY.iter().any(|k| field(&node, k) == &Null) {
        return Err(ValueError("node identity".into()));
    }
    for name in RATES {
        let value = get(name);
        if *value != Null && (!finite_number(value) || number(Some(value)) < Some(0.0)) {
            return Err(ValueError(name.into()));
        }
        node.set(name, value.clone());
    }
    for name in COUNTS {
        let value = get(name);
        if *value != Null && count(value).is_none() {
            return Err(ValueError(name.into()));
        }
        node.set(name, value.clone());
    }
    node.set("detail", detail);
    if get("models") != &Null {
        node.set("models", models(get("models"))?);
    }
    if get("callers") != &Null {
        node.set("callers", callers(get("callers"))?);
    }
    Ok(node)
}

// inference_stats.py: def _url_port(url)
pub fn url_port(url: &Value) -> Outcome<Option<u16>> {
    let Some((_, rest)) = url.as_pystr().and_then(|s| s.split_once("://")) else {
        return Ok(None);
    };
    let host = rest.split('/').next().expect("first split field");
    let Some((_, port)) = host.rsplit_once(":") else {
        return Ok(None);
    };
    let Some(port) = port.as_str() else {
        return Ok(None);
    };
    if port.is_empty() || !port.chars().all(|c| decimal_value(c).is_some()) {
        return Ok(None);
    }
    let Some(n) = int_from_str(port) else {
        let limit = crate::json::INT_MAX_STR_DIGITS;
        return Err(ValueError(format!(
            "Exceeds the limit ({limit} digits) for integer string conversion: value has {} digits; \
             use sys.set_int_max_str_digits() to increase the limit",
            port.chars().count()
        )));
    };
    Ok(u16::try_from(n).ok().filter(|p| *p != 0))
}

// inference_stats.py: def client_nodes(nodes)
pub fn client_nodes(nodes: &[Value]) -> Outcome<Vec<Value>> {
    let mut extra = Vec::new();
    for node in nodes {
        record(node)?;
        let Some(items) = node.get("callers").filter(|v| v.truthy()) else {
            continue;
        };
        for caller in records(items)? {
            record(caller)?;
            let label = match caller.get("label").filter(|v| v.truthy()) {
                Some(label) => label,
                None => required(caller, "id")?,
            };
            let id = py_unicode(Some(required(node, "id")?))
                + ":caller:"
                + &py_unicode(Some(required(caller, "id")?));
            extra.push(make_node(&Value::object(vec![
                ("id", Value::string(id)),
                ("machine", required(node, "machine")?.clone()),
                ("role", Value::string("client")),
                ("label", label.clone()),
                ("health", Value::string("ok")),
                ("endpoint", field(node, "endpoint").clone()),
                ("reason", Value::string("reported")),
            ]))?);
        }
    }
    Ok(extra)
}

// inference_stats.py: def edges_for(nodes)
pub fn edges_for(nodes: &[Value]) -> Outcome<Vec<Value>> {
    let mut by_id = HashMap::new();
    for node in nodes {
        by_id.insert(key(required(node, "id")?)?, node);
    }
    let models = by_id
        .get(&Key::Text(&"pc:router".into()))
        .and_then(|n| n.get("models"))
        .filter(|v| v.truthy());
    let mut edges = Vec::new();
    let mut lanes: HashMap<PyStr, Vec<&Value>> = HashMap::new();
    for node in nodes {
        let id = field(node, "id");
        let role = string(required(node, "role")?);
        if role == Some("machine") {
            continue;
        }
        if role == Some("client") {
            let name = id.as_pystr().ok_or_else(|| {
                AttributeError(format!(
                    "'{}' object has no attribute 'rsplit'",
                    type_name(id)
                ))
            })?;
            let owner = name
                .rsplit_once(":caller:")
                .map_or_else(|| name.clone(), |(left, _)| left);
            if by_id.contains_key(&Key::Text(&owner)) {
                edges.push(Value::object(vec![
                    ("from", Value::string(owner)),
                    ("to", id.clone()),
                    ("kind", Value::string("caller")),
                ]));
            }
            continue;
        }
        let parent = required(node, "machine")?;
        if by_id.contains_key(&key(parent)?) {
            edges.push(Value::object(vec![
                ("from", parent.clone()),
                ("to", id.clone()),
                ("kind", Value::string("hosts")),
            ]));
        }
        if models.is_some() && role == Some("llama") {
            let endpoint = node
                .get("upstream")
                .filter(|v| v.truthy())
                .or_else(|| node.get("endpoint"));
            if let Some((_, port)) = endpoint
                .and_then(Value::as_pystr)
                .and_then(|s| s.rsplit_once(":"))
            {
                lanes.entry(port).or_default().push(id);
            }
        }
    }
    if let Some(items) = models {
        for model in records(items)? {
            record(model)?;
            let Some(port) = url_port(field(model, "upstream"))? else {
                continue;
            };
            if let Some(ids) = lanes.get(&PyStr::from(port.to_string())) {
                for &id in ids {
                    edges.push(Value::object(vec![
                        ("from", Value::string("pc:router")),
                        ("to", id.clone()),
                        ("kind", Value::string("upstream")),
                        ("modelId", required(model, "id")?.clone()),
                    ]));
                }
            }
        }
    }
    Ok(edges)
}

// inference_stats.py: def _sum(nodes, machine, key)
fn add(total: Value, value: &Value) -> Outcome<Value> {
    match (&total, value) {
        (Null, _) => Ok(value.clone()),
        (Value::Integer(a), Value::Integer(b)) => {
            let sum = PyInt::from_digits(false, a).add(&PyInt::from_digits(false, b));
            Ok(Value::Integer(sum.lexeme()))
        }
        _ => {
            let left = number(Some(&total)).expect("numeric total");
            if matches!(total, Value::Integer(_)) && !left.is_finite() {
                return Err(OverflowError);
            }
            Ok(Float(left + number(Some(value)).expect("finite reading")))
        }
    }
}

// inference_stats.py: def _sum(nodes, machine, key)
pub(crate) fn items_match(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Float(x), Float(y)) if x.is_nan() => y.is_nan(),
        _ => machine_equal(a, b),
    }
}

// inference_stats.py: def _sum(nodes, machine, key)
fn machine_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Array(a), Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| items_match(x, y))
        }
        (Object(a), Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| right.get(k).is_some_and(|w| items_match(v, w)))
        }
        _ => crate::fleet_state::equal(left, right),
    }
}

// inference_stats.py: def _sum(nodes, machine, key)
pub fn sum(nodes: &[Value], machine: &Value, key: &str) -> Outcome<Value> {
    let mut total = Null;
    let mut unmeasured_busy = false;
    for node in nodes {
        record(node)?;
        let role = string(field(node, "role"));
        if !machine_equal(field(node, "machine"), machine)
            || matches!(role, Some("machine" | "client"))
        {
            continue;
        }
        let value = field(node, key);
        let busy = field(node, "slotsBusy");
        if finite_number(value) && number(Some(value)) >= Some(0.0) {
            total = add(total, value)?;
        } else if count(busy).is_some_and(|n| n != "0")
            || (role == Some("llama")
                && busy == &Null
                && string(field(node, "reason")) == Some("timeout"))
        {
            unmeasured_busy = true;
        }
    }
    Ok(if unmeasured_busy { Null } else { total })
}

// inference_stats.py: def machine_node(machine, label, children, *, observed_at=None, vram=None, reason=None)
pub fn machine_node(
    machine: &Value,
    label: &Value,
    children: &[Value],
    observed_at: &Value,
    vram: &Value,
    reason: &Value,
) -> Outcome<Value> {
    let mut healths = HashSet::new();
    for child in children {
        if let Some(s) = string(required(child, "health")?) {
            healths.insert(s);
        }
    }
    let mut reason = reason.clone();
    let health =
        if !matches!(string(machine), Some("pc" | "mac")) && healths.contains("not_measured") {
            if reason == Null {
                reason = Value::string("lanes_unknown");
            }
            "not_measured"
        } else {
            ["down", "degraded", "ok"]
                .into_iter()
                .find(|s| healths.contains(s))
                .unwrap_or("not_measured")
        };
    if reason == Null && !children.is_empty() {
        let mut reasons = HashSet::new();
        for child in children {
            reasons.insert(key(field(child, "reason"))?);
        }
        if reasons.len() == 1 && health != "ok" {
            reason = field(&children[0], "reason").clone();
        }
    }
    let used = field(vram, "usedMiB");
    let total = field(vram, "totalMiB");
    let valid = matches!(
        (count(used), count(total)),
        (Some(a), Some(b)) if (a.len(), a) <= (b.len(), b)
    );
    make_node(&Value::object(vec![
        ("id", machine.clone()),
        ("machine", machine.clone()),
        ("role", Value::string("machine")),
        ("label", label.clone()),
        ("health", Value::string(health)),
        ("reason", reason),
        ("observedAt", observed_at.clone()),
        (RATES[0], sum(children, machine, RATES[0])?),
        (RATES[1], sum(children, machine, RATES[1])?),
        ("vramUsedMiB", if valid { used.clone() } else { Null }),
        ("vramTotalMiB", if valid { total.clone() } else { Null }),
    ]))
}

// inference_stats.py: def assign(rows, machine)
fn assign(rows: &mut [Value], machine: &str, nodes: &[Value]) -> Outcome<()> {
    let pc = machine == "pc";
    let platform = |row: &Value| match string(field(row, "platform")) {
        Some("windows") => pc,
        Some("mac" | "macos") => !pc,
        _ => false,
    };
    let local = |row: &Value| {
        string(field(row, "role")) == Some("this-machine")
            || string(field(row, "trust")) == Some("local")
            || if pc {
                string(field(row, "source")) == Some("local")
            } else {
                string(field(row, "host")) == Some("mac")
            }
    };
    let single = rows.iter().filter(|row| platform(row)).count() == 1;
    let machine = Value::string(machine);
    let prompt = sum(nodes, &machine, RATES[0])?;
    let generation = sum(nodes, &machine, RATES[1])?;
    for row in rows {
        if !platform(row) || !(single || local(row)) || string(field(row, "state")) != Some("up") {
            continue;
        }
        if prompt != Null {
            row.set(RATES[0], prompt.clone());
        }
        if generation != Null {
            row.set(RATES[1], generation.clone());
        }
    }
    Ok(())
}

// inference_stats.py: def apply_rates(machines, nodes)
pub fn apply_rates(machines: &mut Value, nodes: &[Value]) -> Outcome<()> {
    if let Array(rows) = machines {
        assign(rows, "pc", nodes)?;
        assign(rows, "mac", nodes)?;
    }
    Ok(())
}

// inference_stats.py: def public_map(document)
pub fn public_map(document: &Value) -> Option<Value> {
    if string(field(document, "schema")) != Some(MAP_SCHEMA) {
        return None;
    }
    let (Array(nodes), Array(edges)) = (field(document, "nodes"), field(document, "edges")) else {
        return None;
    };
    if nodes.len() > MAX_MAP_NODES || edges.len() > MAX_MAP_EDGES {
        return None;
    }
    let mut copied = Vec::with_capacity(nodes.len());
    for source in nodes {
        let mut node = node_fields(source).ok()?;
        if string(field(source, "observationSource")) == Some("registry") {
            let interval = source
                .get("probeIntervalSeconds")
                .cloned()
                .unwrap_or_else(|| Value::integer(3));
            let age = field(source, "ageSeconds");
            if !finite_number(&interval)
                || number(Some(&interval)) <= Some(0.0)
                || (*age != Null && (!finite_number(age) || number(Some(age)) < Some(0.0)))
            {
                return None;
            }
            node.set("observationSource", Value::string("registry"));
            node.set("probeIntervalSeconds", interval);
            node.set("ageSeconds", age.clone());
            for name in [
                "configuredEndpoint",
                "probeState",
                "probeStartedAt",
                "lastProbeAt",
                "lastSuccessAt",
                "lastSuccessModelId",
            ] {
                if let Some(value) = source.get(name) {
                    let limit = if name == "lastSuccessModelId" {
                        1024
                    } else {
                        80
                    };
                    node.set(name, text(value, limit).ok()?);
                }
            }
            if let Some(value) = source.get("probeTimeoutSeconds") {
                let timeout = number(Some(value))?;
                if !(0.0 < timeout && timeout <= 6.0) {
                    return None;
                }
                node.set("probeTimeoutSeconds", value.clone());
            }
            if string(field(source, "inventoryScope")) == Some("configured-lanes") {
                node.set("inventoryScope", Value::string("configured-lanes"));
            }
            if let Some(value) = source.get("replaces") {
                if string(field(source, "role")) != Some("machine")
                    || string(value) != Some("legacy-pc")
                {
                    return None;
                }
                node.set("replaces", value.clone());
            }
        }
        if let Some(value) = source.get("contextTokens") {
            count(value)?;
            node.set("contextTokens", value.clone());
        }
        if let Some(value) = source.get("thinking") {
            if !matches!(string(value), Some("on" | "off" | "unknown")) {
                return None;
            }
            node.set("thinking", value.clone());
        }
        copied.push(node);
    }
    let mut edges = edges_for(&copied).ok()?;
    let truncated = edges.len() > MAX_MAP_EDGES;
    edges.truncate(MAX_MAP_EDGES);
    let mut result = Value::object(vec![
        ("schema", Value::string(MAP_SCHEMA)),
        ("nodes", Array(copied)),
        ("edges", Array(edges)),
    ]);
    if truncated {
        result.set("edgesTruncated", Value::Bool(true));
    }
    Some(result)
}

// inference_stats.py: def expire_map(document, now)
fn age(stamp: &Value, now: &Value) -> f64 {
    let report = Value::object(vec![("observedAt", stamp.clone())]);
    if let Float(clock) = now {
        if !clock.is_finite()
            && observation_age(&report, &Float(0.0))
                .expect("timestamp report")
                .is_some()
        {
            return *clock;
        }
    }
    match observation_age(&report, now).expect("timestamp report") {
        Some(Float(seconds)) => seconds,
        _ => f64::INFINITY,
    }
}

// inference_stats.py: def expire_map(document, now)
fn registry_fresh(age: f64, interval: &Value) -> bool {
    let seconds = number(Some(interval))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(3.0);
    let limit = 2.0 * seconds;
    if let Value::Integer(digits) = interval {
        if age == limit && age >= 9_007_199_254_740_992.0 && finite_number(interval) {
            if !age.is_finite() {
                return false;
            }
            let n = PyInt::from_digits(false, digits);
            let exact = n.add(&n).lexeme();
            let measured = PyInt::from_f64(age).lexeme();
            return (measured.len(), measured) <= (exact.len(), exact);
        }
    }
    (-2.0..=limit).contains(&age)
}

// inference_stats.py: def expire_map(document, now)
fn expire_nodes(nodes: &mut [Value], snapshot: &Value, now: &Value) -> Outcome<Vec<Value>> {
    let mut expired = Vec::new();
    for node in nodes.iter_mut() {
        record(node)?;
        let registry = string(field(node, "observationSource")) == Some("registry");
        let stamp = field(node, "observedAt");
        let elapsed = age(
            if registry || stamp.truthy() {
                stamp
            } else {
                snapshot
            },
            now,
        );
        let fresh = if registry {
            node.set(
                "ageSeconds",
                if elapsed.is_finite() {
                    Float(elapsed.max(0.0))
                } else {
                    Null
                },
            );
            if field(node, "observedAt") == &Null
                && string(field(node, "health")) == Some("not_measured")
                && field(node, "modelId") == &Null
            {
                continue;
            }
            registry_fresh(elapsed, field(node, "probeIntervalSeconds"))
        } else {
            let limit = if string(field(node, "machine")) == Some("pc") {
                30.0
            } else {
                3.0
            };
            (-2.0..=limit).contains(&elapsed)
        };
        if !fresh {
            let id = field(node, "id");
            key(id)?;
            expired.push(id.clone());
            node.set("health", Value::string("not_measured"));
            node.set("reason", Value::string("stale"));
            for name in RATES
                .into_iter()
                .chain(COUNTS)
                .chain(["modelId", "upstream", "detail", "models", "callers"])
            {
                node.set(name, Null);
            }
        }
    }
    for index in 0..nodes.len() {
        let node = &nodes[index];
        if string(field(node, "role")) != Some("machine") {
            continue;
        }
        let machine = required(node, "machine")?;
        let children: Vec<_> = nodes
            .iter()
            .filter(|child| {
                machine_equal(field(child, "machine"), machine)
                    && !matches!(string(field(child, "role")), Some("machine" | "client"))
            })
            .cloned()
            .collect();
        let mut rollup = machine_node(
            machine,
            required(node, "label")?,
            &children,
            &Null,
            &Null,
            &Null,
        )?;
        if string(field(node, "inventoryScope")) == Some("configured-lanes")
            && children
                .iter()
                .any(|c| string(field(c, "health")) != Some("ok"))
        {
            rollup.set("health", Value::string("not_measured"));
            rollup.set("reason", Value::string("lane_unknown"));
        }
        for name in ["health", "reason", RATES[0], RATES[1]] {
            nodes[index].set(name, required(&rollup, name)?.clone());
        }
    }
    Ok(expired)
}

// inference_stats.py: def expire_map(document, now)
pub fn expire_map(document: &mut Value, now: &Value) -> Outcome<()> {
    if !matches!(document, Object(_)) {
        return Ok(());
    }
    let snapshot = field(document, "observedAt").clone();
    if field(document, "tunnel").truthy() && !(-2.0..=30.0).contains(&age(&snapshot, now)) {
        document.set(
            "tunnel",
            Value::object(vec![
                ("state", Value::string("not_measured")),
                ("reason", Value::string("stale")),
                ("detail", Value::string("PC tunnel observation stale.")),
            ]),
        );
    }
    let Object(fields) = document else {
        unreachable!()
    };
    let expired = match fields.iter_mut().find(|(k, _)| k == "nodes") {
        Some((_, Array(nodes))) => expire_nodes(nodes, &snapshot, now)?,
        Some((_, value)) if value.truthy() => {
            records(value)?;
            unreachable!()
        }
        _ => Vec::new(),
    };
    if let Some(edges) = document.get("edges") {
        let expired = expired.iter().map(key).collect::<Outcome<HashSet<_>>>()?;
        let mut retained = Vec::new();
        for edge in records(edges)? {
            record(edge)?;
            if matches!(string(field(edge, "kind")), Some("upstream" | "caller")) {
                let from = expired.contains(&key(field(edge, "from"))?);
                if from && expired.len() == 1 {
                    continue;
                }
                let to = expired.contains(&key(field(edge, "to"))?);
                if from || to {
                    continue;
                }
            }
            retained.push(edge.clone());
        }
        document.set("edges", Array(retained));
    }
    Ok(())
}
