use crate::json::Value;
use crate::machine_state;
use std::cmp::Ordering;
use std::collections::HashMap;

pub const MAP_SCHEMA: &str = "agiw.inference-map.v1";
pub const MAX_MAP_NODES: usize = 128;
pub const MAX_MAP_EDGES: usize = 256;
const RATES: [&str; 3] = [
    "promptTokensPerSecond",
    "generationTokensPerSecond",
    "latencyMs",
];
const COUNTS: [&str; 7] = [
    "queueDepth",
    "slotsBusy",
    "slotsTotal",
    "contextUsed",
    "contextLimit",
    "vramUsedMiB",
    "vramTotalMiB",
];
const ROLES: [&str; 6] = [
    "machine", "lmstudio", "veritas", "router", "llama", "client",
];
const HEALTH: [&str; 4] = ["ok", "degraded", "down", "not_measured"];

// inference_stats.py: def _text(value, limit)
pub fn text(value: Option<&Value>, limit: usize) -> Result<Value, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(s))
            if !s.is_empty() && s.chars().count() <= limit && !s.contains('\0') =>
        {
            Ok(Value::string(s))
        }
        _ => Err("text"),
    }
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
pub fn make_node(source: &Value) -> Result<Value, &'static str> {
    let required = |key: &str| source.get(key).ok_or("node identity");
    let role = required("role")?;
    let health = required("health")?;
    let id = text(Some(required("id")?), 80)?;
    let machine = text(Some(required("machine")?), 32)?;
    let role = if str_value(Some(role)).is_some_and(|s| ROLES.contains(&s)) {
        role.clone()
    } else {
        Value::Null
    };
    let label = text(Some(required("label")?), 80)?;
    let health = if str_value(Some(health)).is_some_and(|s| HEALTH.contains(&s)) {
        health.clone()
    } else {
        Value::Null
    };
    if [&id, &machine, &role, &label, &health]
        .iter()
        .any(|value| matches!(value, Value::Null))
    {
        return Err("node identity");
    }
    let mut fields = vec![
        ("id", id),
        ("machine", machine),
        ("role", role),
        ("label", label),
    ];
    for (key, limit) in [("endpoint", 80), ("modelId", 1024), ("upstream", 200)] {
        fields.push((key, text(source.get(key), limit)?));
    }
    fields.push(("health", health));
    for (key, limit) in [("reason", 64), ("observedAt", 40)] {
        fields.push((key, text(source.get(key), limit)?));
    }
    for key in RATES {
        let value = source.get(key).cloned().unwrap_or(Value::Null);
        if !matches!(value, Value::Null)
            && (!machine_state::finite_number(&value)
                || numeric_sign(&value) == Some(Ordering::Less))
        {
            return Err(key);
        }
        fields.push((key, value));
    }
    for key in COUNTS {
        let value = source.get(key).cloned().unwrap_or(Value::Null);
        if !matches!(value, Value::Null)
            && (!is_integer(&value) || integer_cmp(&value, &Value::integer(0)) == Ordering::Less)
        {
            return Err(key);
        }
        fields.push((key, value));
    }
    fields.push(("detail", text(source.get("detail"), 240)?));
    let mut node = Value::object(fields);
    for key in ["models", "callers"] {
        if let Some(items) = source.get(key).filter(|v| !matches!(v, Value::Null)) {
            node.set(
                key,
                if key == "models" {
                    models(items)?
                } else {
                    callers(items)?
                },
            );
        }
    }
    Ok(node)
}

// inference_stats.py: def _models(models)
pub fn models(value: &Value) -> Result<Value, &'static str> {
    let Value::Array(items) = value else {
        return Err("models");
    };
    if items.len() > 16 {
        return Err("models");
    }
    let mut rows = Vec::new();
    for item in items {
        if !matches!(item, Value::Object(_)) {
            return Err("models");
        }
        let id = text(item.get("id"), 1024)?;
        if matches!(id, Value::Null) {
            return Err("models");
        }
        let upstream = text(item.get("upstream"), 200)?;
        rows.push(Value::object(vec![("id", id), ("upstream", upstream)]));
    }
    Ok(Value::Array(rows))
}

// inference_stats.py: def _callers(callers)
pub fn callers(value: &Value) -> Result<Value, &'static str> {
    let Value::Array(items) = value else {
        return Err("callers");
    };
    if items.len() > 8 {
        return Err("callers");
    }
    let mut rows = Vec::new();
    for item in items {
        if !matches!(item, Value::Object(_)) {
            return Err("callers");
        }
        let id = text(item.get("id"), 80)?;
        if matches!(id, Value::Null) {
            return Err("callers");
        }
        let label = text(item.get("label"), 80)?;
        rows.push(Value::object(vec![("id", id), ("label", label)]));
    }
    Ok(Value::Array(rows))
}

// inference_stats.py: def _url_port(url)
pub fn url_port(url: Option<&Value>) -> Option<u16> {
    let s = str_value(Some(url?))?;
    let (_, rest) = s.split_once("://")?;
    let host = rest.split('/').next()?;
    if host.ends_with(']') || !host.contains(':') {
        return None;
    }
    let port = host.rsplit(':').next()?;
    if port.is_empty()
        || !port
            .chars()
            .all(|character| crate::python_str::decimal_value(character).is_some())
    {
        return None;
    }
    let value = port.chars().try_fold(0u32, |value, character| {
        value
            .checked_mul(10)?
            .checked_add(crate::python_str::decimal_value(character)?)
    })?;
    u16::try_from(value).ok().filter(|p| *p > 0)
}

// inference_stats.py: def client_nodes(nodes)
pub fn client_nodes(nodes: &[Value]) -> Result<Vec<Value>, &'static str> {
    let mut out = Vec::new();
    for node in nodes {
        let callers = node.get("callers").filter(|value| value.truthy());
        let Some(callers) = callers else { continue };
        let Value::Array(callers) = callers else {
            return Err("TYPEERROR");
        };
        for caller in callers {
            if !matches!(caller, Value::Object(_)) {
                return Err("ATTRIBUTEERROR");
            }
            let id = caller.get("id").ok_or("KEYERROR")?;
            let owner_id = node.get("id").ok_or("KEYERROR")?;
            let machine = node.get("machine").ok_or("KEYERROR")?;
            let ident = Value::string(&format!("{}:caller:{}", display(owner_id), display(id)));
            let label = caller
                .get("label")
                .filter(|value| value.truthy())
                .cloned()
                .unwrap_or_else(|| id.clone());
            let client = Value::object(vec![
                ("id", ident),
                ("machine", machine.clone()),
                ("role", Value::string("client")),
                ("label", label),
                ("health", Value::string("ok")),
                (
                    "endpoint",
                    node.get("endpoint").cloned().unwrap_or(Value::Null),
                ),
                ("reason", Value::string("reported")),
            ]);
            out.push(make_node(&client).map_err(|_| "VALUEERROR")?);
        }
    }
    Ok(out)
}

// inference_stats.py: def edges_for(nodes)
pub fn edges_for(nodes: &[Value]) -> Result<Vec<Value>, &'static str> {
    let by_id: HashMap<&str, &Value> = nodes.iter().map(|n| (required_str(n, "id"), n)).collect();
    let router = by_id.get("pc:router");
    let model_value = router.and_then(|n| n.get("models")).filter(|v| v.truthy());
    let models = match model_value {
        Some(Value::Array(models)) => models.as_slice(),
        Some(_) => return Err("models type"),
        None => &[],
    };
    let mut edges = Vec::new();
    let mut lanes: HashMap<String, Vec<String>> = HashMap::new();
    for node in nodes {
        let role = required_str(node, "role");
        if role == "machine" {
            continue;
        }
        if role == "client" {
            let id = required_str(node, "id");
            let owner = id.rsplit_once(":caller:").map_or(id, |x| x.0);
            if by_id.contains_key(owner) {
                edges.push(edge(owner, required_str(node, "id"), "caller", None));
            }
            continue;
        }
        let parent = required_str(node, "machine");
        if by_id.contains_key(parent) {
            edges.push(edge(parent, required_str(node, "id"), "hosts", None));
        }
        if !models.is_empty() && role == "llama" {
            if let Some(endpoint) = str_value(
                node.get("upstream")
                    .filter(|v| v.truthy())
                    .or_else(|| node.get("endpoint")),
            ) {
                if let Some((_, port)) = endpoint.rsplit_once(':') {
                    lanes
                        .entry(port.to_string())
                        .or_default()
                        .push(required_str(node, "id").to_string());
                }
            }
        }
    }
    for model in models {
        if !matches!(model, Value::Object(_)) {
            return Err("model type");
        }
        if let Some(port) = url_port(model.get("upstream")) {
            for id in lanes.get(&port.to_string()).into_iter().flatten() {
                edges.push(edge(
                    "pc:router",
                    id,
                    "upstream",
                    Some(model.get("id").ok_or("model id")?.clone()),
                ));
            }
        }
    }
    Ok(edges)
}

// inference_stats.py: def _sum(nodes, machine, key)
pub fn sum(nodes: &[Value], machine: &str, key: &str) -> Value {
    let mut total: Option<Value> = None;
    let mut unknown_busy = false;
    for node in nodes {
        if str_value(node.get("machine")) != Some(machine)
            || matches!(str_value(node.get("role")), Some("machine" | "client"))
        {
            continue;
        }
        let value = node.get(key).unwrap_or(&Value::Null);
        if machine_state::finite_number(value)
            && numeric_sign(value).is_some_and(|sign| sign != Ordering::Less)
        {
            total = Some(match total {
                None => value.clone(),
                Some(previous) => add_numeric_values(&previous, value),
            });
        } else if exact_positive_int(node.get("slotsBusy"))
            || (str_value(node.get("role")) == Some("llama")
                && matches!(node.get("slotsBusy"), None | Some(Value::Null))
                && str_value(node.get("reason")) == Some("timeout"))
        {
            unknown_busy = true;
        }
    }
    if unknown_busy {
        Value::Null
    } else {
        total.unwrap_or(Value::Null)
    }
}

// inference_stats.py: def machine_node(machine, label, children, *, observed_at=None, vram=None, reason=None)
pub fn machine_node(
    machine: &str,
    label: &str,
    children: &[Value],
    observed_at: Option<&Value>,
    vram: Option<&Value>,
    reason: Option<&Value>,
) -> Result<Value, &'static str> {
    let healths: Vec<_> = children.iter().map(|n| required_str(n, "health")).collect();
    let mut why = reason.cloned().unwrap_or(Value::Null);
    let health = if machine != "mac" && machine != "pc" && healths.contains(&"not_measured") {
        if matches!(why, Value::Null) {
            why = Value::string("lanes_unknown");
        }
        "not_measured"
    } else if healths.contains(&"down") {
        "down"
    } else if healths.contains(&"degraded") {
        "degraded"
    } else if healths.contains(&"ok") {
        "ok"
    } else {
        "not_measured"
    };
    if matches!(why, Value::Null)
        && !children.is_empty()
        && children
            .iter()
            .all(|n| n.get("reason") == children[0].get("reason"))
        && health != "ok"
    {
        why = children[0].get("reason").cloned().unwrap_or(Value::Null);
    }
    let mut used = Value::Null;
    let mut total = Value::Null;
    if let Some(v) = vram.filter(|v| matches!(v, Value::Object(_))) {
        let u = v.get("usedMiB").cloned().unwrap_or(Value::Null);
        let t = v.get("totalMiB").cloned().unwrap_or(Value::Null);
        if is_integer(&u)
            && is_integer(&t)
            && integer_cmp(&u, &Value::integer(0)) != Ordering::Less
            && integer_cmp(&t, &u) != Ordering::Less
        {
            used = u;
            total = t;
        }
    }
    let mut source = Value::object(vec![
        ("id", Value::string(machine)),
        ("machine", Value::string(machine)),
        ("role", Value::string("machine")),
        ("label", Value::string(label)),
        ("health", Value::string(health)),
        ("observedAt", observed_at.cloned().unwrap_or(Value::Null)),
        ("reason", why),
        ("promptTokensPerSecond", sum(children, machine, RATES[0])),
        (
            "generationTokensPerSecond",
            sum(children, machine, RATES[1]),
        ),
        ("vramUsedMiB", used),
        ("vramTotalMiB", total),
    ]);
    source.set("endpoint", Value::Null);
    source.set("modelId", Value::Null);
    source.set("upstream", Value::Null);
    source.set("latencyMs", Value::Null);
    source.set("queueDepth", Value::Null);
    source.set("slotsBusy", Value::Null);
    source.set("slotsTotal", Value::Null);
    source.set("contextUsed", Value::Null);
    source.set("contextLimit", Value::Null);
    source.set("detail", Value::Null);
    make_node(&source)
}

// inference_stats.py: def apply_rates(machines, nodes)
pub fn apply_rates(machines: &mut Value, nodes: &[Value]) {
    let Value::Array(rows) = machines else {
        return;
    };
    for platform in ["windows", "mac"] {
        let platforms: &[&str] = if platform == "mac" {
            &["mac", "macos"]
        } else {
            &["windows"]
        };
        let matching: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| str_value(r.get("platform")).is_some_and(|p| platforms.contains(&p)))
            .map(|(i, _)| i)
            .collect();
        let local: Vec<usize> = matching
            .iter()
            .copied()
            .filter(|i| {
                let r = &rows[*i];
                if platform == "windows" {
                    str_value(r.get("role")) == Some("this-machine")
                        || str_value(r.get("trust")) == Some("local")
                        || str_value(r.get("source")) == Some("local")
                } else {
                    str_value(r.get("host")) == Some("mac")
                        || str_value(r.get("trust")) == Some("local")
                        || str_value(r.get("role")) == Some("this-machine")
                }
            })
            .collect();
        let targets = if local.is_empty() && matching.len() == 1 {
            matching
        } else {
            local
        };
        let machine = if platform == "windows" { "pc" } else { "mac" };
        for index in targets {
            if str_value(rows[index].get("state")) == Some("up") {
                for key in [RATES[0], RATES[1]] {
                    let rate = sum(nodes, machine, key);
                    if !matches!(rate, Value::Null) {
                        rows[index].set(key, rate);
                    }
                }
            }
        }
    }
}

// inference_stats.py: def expire_map(document, now)
pub fn expire_map(document: &mut Value, now: f64) -> Result<(), &'static str> {
    let Value::Object(_) = document else {
        return Ok(());
    };
    let top_stamp = document
        .get("observedAt")
        .and_then(|v| str_value(Some(v)))
        .map(str::to_owned);
    let top_age = top_stamp
        .as_deref()
        .and_then(|s| timestamp(s).map(|t| now - t));
    if document.get("tunnel").is_some_and(Value::truthy)
        && !top_age.is_some_and(|a| (-2.0..=30.0).contains(&a))
    {
        document.set(
            "tunnel",
            Value::object(vec![
                ("state", Value::string("not_measured")),
                ("reason", Value::string("stale")),
                ("detail", Value::string("PC tunnel observation stale.")),
            ]),
        );
    }
    let mut expired = Vec::new();
    let nodes_present = document.get("nodes");
    let nodes = match nodes_present {
        Some(Value::Array(xs)) => Some(xs.clone()),
        Some(value) if value.truthy() => return Err("nodes type"),
        _ => None,
    };
    let mut updated = nodes.clone().unwrap_or_default();
    for node in &mut updated {
        let registry = str_value(node.get("observationSource")) == Some("registry");
        let stamp = if registry {
            node.get("observedAt")
        } else {
            node.get("observedAt")
                .filter(|v| v.truthy())
                .or_else(|| document.get("observedAt"))
        };
        let age = stamp
            .and_then(|s| str_value(Some(s)))
            .and_then(|s| timestamp(s).map(|t| now - t));
        if registry {
            node.set(
                "ageSeconds",
                age.filter(|a| a.is_finite())
                    .map_or(Value::Null, |a| Value::Float(a.max(0.0))),
            );
            let interval = node
                .get("probeIntervalSeconds")
                .filter(|v| machine_state::finite_number(v))
                .and_then(number)
                .filter(|n| *n > 0.0)
                .unwrap_or(3.0);
            if node
                .get("observedAt")
                .is_none_or(|stamp| matches!(stamp, Value::Null))
                && str_value(node.get("health")) == Some("not_measured")
                && node
                    .get("modelId")
                    .is_none_or(|value| matches!(value, Value::Null))
            {
                continue;
            }
            if !age.is_some_and(|a| (-2.0..=interval * 2.0).contains(&a)) {
                expire_node(node, &mut expired)?;
            }
        } else {
            let max = if str_value(node.get("machine")) == Some("pc") {
                30.0
            } else {
                3.0
            };
            if !age.is_some_and(|a| (-2.0..=max).contains(&a)) {
                expire_node(node, &mut expired)?;
            }
        }
    }
    let copy = updated.clone();
    for node in &mut updated {
        if str_value(node.get("role")) == Some("machine") {
            let machine = required_str(node, "machine");
            let children: Vec<Value> = copy
                .iter()
                .filter(|child| {
                    str_value(child.get("machine")) == Some(machine)
                        && !matches!(str_value(child.get("role")), Some("machine" | "client"))
                })
                .cloned()
                .collect();
            let rollup = machine_node(
                machine,
                required_str(node, "label"),
                &children,
                None,
                None,
                None,
            )
            .expect("machine rollup");
            for key in ["health", "reason", RATES[0], RATES[1]] {
                node.set(key, rollup.get(key).cloned().unwrap_or(Value::Null));
            }
            if str_value(node.get("inventoryScope")) == Some("configured-lanes")
                && children
                    .iter()
                    .any(|c| str_value(c.get("health")) != Some("ok"))
            {
                node.set("health", Value::string("not_measured"));
                node.set("reason", Value::string("lane_unknown"));
            }
        }
    }
    if document.contains_key("edges") {
        let Some(Value::Array(edges)) = document.get("edges") else {
            return Err("edges type");
        };
        if edges
            .iter()
            .filter(|edge| matches!(str_value(edge.get("kind")), Some("upstream" | "caller")))
            .flat_map(|edge| [edge.get("from"), edge.get("to")])
            .flatten()
            .any(|endpoint| matches!(endpoint, Value::Array(_) | Value::Object(_)))
        {
            return Err("unhashable endpoint");
        }
        let edges = edges
            .iter()
            .filter(|edge| {
                let kind = str_value(edge.get("kind"));
                if matches!(kind, Some("upstream" | "caller")) {
                    [edge.get("from"), edge.get("to")]
                        .into_iter()
                        .map(|endpoint| endpoint.cloned().unwrap_or(Value::Null))
                        .all(|endpoint| !expired.iter().any(|id| py_equal(id, &endpoint)))
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        document.set("edges", Value::Array(edges));
    }
    if nodes.is_some() {
        document.set("nodes", Value::Array(updated));
    }
    Ok(())
}

// inference_stats.py: def public_map(document)
pub fn public_map(document: &Value) -> Option<Value> {
    if str_value(document.get("schema")) != Some(MAP_SCHEMA) {
        return None;
    }
    let nodes = match document.get("nodes") {
        Some(Value::Array(x)) if x.len() <= MAX_MAP_NODES => x,
        _ => return None,
    };
    let edges = match document.get("edges") {
        Some(Value::Array(x)) if x.len() <= MAX_MAP_EDGES => x,
        _ => return None,
    };
    let mut copied = Vec::new();
    for source in nodes {
        let mut node = make_node(source).ok()?;
        if str_value(source.get("observationSource")) == Some("registry") {
            let interval = source
                .get("probeIntervalSeconds")
                .cloned()
                .unwrap_or(Value::integer(3));
            let age = source.get("ageSeconds").cloned().unwrap_or(Value::Null);
            if !machine_state::finite_number(&interval)
                || numeric_sign(&interval).is_none_or(|sign| sign != Ordering::Greater)
                || (!matches!(age, Value::Null)
                    && (!machine_state::finite_number(&age)
                        || numeric_sign(&age) == Some(Ordering::Less)))
            {
                return None;
            }
            for (key, value) in [
                ("observationSource", Value::string("registry")),
                ("probeIntervalSeconds", interval),
                ("ageSeconds", age),
            ] {
                node.set(key, value);
            }
            for key in [
                "configuredEndpoint",
                "probeState",
                "probeStartedAt",
                "lastProbeAt",
                "lastSuccessAt",
                "lastSuccessModelId",
            ] {
                if let Some(v) = source.get(key) {
                    node.set(
                        key,
                        text(
                            Some(v),
                            if key == "lastSuccessModelId" {
                                1024
                            } else {
                                80
                            },
                        )
                        .ok()?,
                    );
                }
            }
            if let Some(v) = source.get("probeTimeoutSeconds") {
                if !machine_state::finite_number(v)
                    || numeric_sign(v).is_none_or(|sign| sign != Ordering::Greater)
                    || number(v).is_none_or(|n| n > 6.0)
                {
                    return None;
                }
                node.set("probeTimeoutSeconds", v.clone());
            }
            if str_value(source.get("inventoryScope")) == Some("configured-lanes") {
                node.set("inventoryScope", Value::string("configured-lanes"));
            }
            if source.contains_key("replaces") {
                if str_value(source.get("role")) != Some("machine")
                    || str_value(source.get("replaces")) != Some("legacy-pc")
                {
                    return None;
                }
                node.set("replaces", Value::string("legacy-pc"));
            }
        }
        if let Some(v) = source.get("contextTokens") {
            if !is_integer(v) || integer_cmp(v, &Value::integer(0)) == Ordering::Less {
                return None;
            }
            node.set("contextTokens", v.clone());
        }
        if let Some(v) = source.get("thinking") {
            if !matches!(str_value(Some(v)), Some("on" | "off" | "unknown")) {
                return None;
            }
            node.set("thinking", v.clone());
        }
        copied.push(node);
    }
    let _ = edges;
    Some(Value::object(vec![
        ("schema", Value::string(MAP_SCHEMA)),
        ("nodes", Value::Array(copied.clone())),
        (
            "edges",
            Value::Array(edges_for(&copied).expect("validated map edges")),
        ),
    ]))
}

// inference_stats.py: def _sum(nodes, machine, key)
fn exact_positive_int(value: Option<&Value>) -> bool {
    value.is_some_and(|v| is_integer(v) && integer_cmp(v, &Value::integer(0)) == Ordering::Greater)
}
// inference_stats.py: def _url_port(url)
fn str_value(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Float(n) => Some(*n),
        Value::Integer(i) => i.parse().ok(),
        _ => None,
    }
}
// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn is_integer(value: &Value) -> bool {
    matches!(value, Value::Integer(_))
}
// inference_stats.py: def client_nodes(nodes)
fn required_str<'a>(value: &'a Value, key: &str) -> &'a str {
    str_value(value.get(key)).expect("validated field")
}
// inference_stats.py: def edges_for(nodes)
fn edge(from: &str, to: &str, kind: &str, model: Option<Value>) -> Value {
    let mut e = Value::object(vec![
        ("from", Value::string(from)),
        ("to", Value::string(to)),
        ("kind", Value::string(kind)),
    ]);
    if let Some(id) = model {
        e.set("modelId", id);
    }
    e
}
// inference_stats.py: def expire_map(document, now)
fn timestamp(value: &str) -> Option<f64> {
    let report = Value::object(vec![("observedAt", Value::string(value))]);
    machine_state::observation_age(&report, 0.0).and_then(|age| number(&age).map(|n| -n))
}

// inference_stats.py: def client_nodes(nodes)
fn display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Integer(integer) => integer.clone(),
        Value::Float(number) => crate::json::float_repr(*number),
        Value::Array(_) => "[]".to_string(),
        Value::Object(_) => "{}".to_string(),
    }
}

// inference_stats.py: def _sum(nodes, machine, key)
fn integer_value(value: &Value) -> crate::py_int::PyInt {
    let Value::Integer(integer) = value else {
        panic!("integer required");
    };
    let (negative, digits) = integer
        .strip_prefix('-')
        .map_or((false, integer.as_str()), |digits| (true, digits));
    crate::py_int::PyInt::from_digits(negative, digits)
}

// inference_stats.py: def _sum(nodes, machine, key)
fn integer_cmp(left: &Value, right: &Value) -> Ordering {
    let left = integer_value(left).lexeme();
    let right = integer_value(right).lexeme();
    let (left_negative, left_digits) = left
        .strip_prefix('-')
        .map_or((false, left.as_str()), |digits| (true, digits));
    let (right_negative, right_digits) = right
        .strip_prefix('-')
        .map_or((false, right.as_str()), |digits| (true, digits));
    match (left_negative, right_negative) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => left_digits
            .len()
            .cmp(&right_digits.len())
            .then_with(|| left_digits.cmp(right_digits)),
        (true, true) => right_digits
            .len()
            .cmp(&left_digits.len())
            .then_with(|| right_digits.cmp(left_digits)),
    }
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn numeric_sign(value: &Value) -> Option<Ordering> {
    match value {
        Value::Integer(_) => Some(integer_cmp(value, &Value::integer(0))),
        Value::Float(number) => number.partial_cmp(&0.0),
        _ => None,
    }
}

// inference_stats.py: def _sum(nodes, machine, key)
fn add_numeric_values(left: &Value, right: &Value) -> Value {
    match (left, right) {
        (Value::Integer(_), Value::Integer(_)) => {
            Value::Integer(integer_value(left).add(&integer_value(right)).lexeme())
        }
        _ => Value::Float(
            number(left).expect("finite numeric conversion")
                + number(right).expect("finite numeric conversion"),
        ),
    }
}

// inference_stats.py: def expire_map(document, now)
fn py_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Bool(a), Value::Integer(_)) => {
            integer_cmp(right, &Value::integer(i128::from(*a))) == Ordering::Equal
        }
        (Value::Integer(_), Value::Bool(b)) => {
            integer_cmp(left, &Value::integer(i128::from(*b))) == Ordering::Equal
        }
        (Value::Bool(a), Value::Float(_)) => py_equal(&Value::integer(i128::from(*a)), right),
        (Value::Float(_), Value::Bool(b)) => py_equal(left, &Value::integer(i128::from(*b))),
        (Value::Integer(_), Value::Integer(_)) => integer_cmp(left, right) == Ordering::Equal,
        (Value::Integer(_), Value::Float(b)) => {
            if !b.is_finite() || b.fract() != 0.0 {
                return false;
            }
            let float_integer = crate::py_int::PyInt::from_f64(*b).lexeme();
            let float_value = Value::Integer(float_integer);
            integer_cmp(left, &float_value) == Ordering::Equal
        }
        (Value::Float(a), Value::Integer(_)) => {
            if !a.is_finite() || a.fract() != 0.0 {
                return false;
            }
            let float_integer = crate::py_int::PyInt::from_f64(*a).lexeme();
            integer_cmp(right, &Value::Integer(float_integer)) == Ordering::Equal
        }
        (Value::Float(a), Value::Float(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        _ => false,
    }
}
// inference_stats.py: def expire_map(document, now)
fn expire_node(node: &mut Value, expired: &mut Vec<Value>) -> Result<(), &'static str> {
    let id = node.get("id").cloned().unwrap_or(Value::Null);
    if matches!(id, Value::Object(_) | Value::Array(_)) {
        return Err("unhashable id");
    }
    if !expired.iter().any(|other| py_equal(other, &id)) {
        expired.push(id);
    }
    node.set("health", Value::string("not_measured"));
    node.set("reason", Value::string("stale"));
    for key in RATES
        .iter()
        .chain(COUNTS.iter())
        .chain(["modelId", "upstream", "detail", "models", "callers"].iter())
    {
        node.set(key, Value::Null);
    }
    Ok(())
}
