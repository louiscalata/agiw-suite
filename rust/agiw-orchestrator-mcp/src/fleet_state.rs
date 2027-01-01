use crate::json::{PyStr, Value};
use crate::machine_state::{finite_number, observed_timestamp, utc_iso, utc_parts};
use crate::mem_guard_common::{number, py_str, py_unicode};
use crate::py_int::PyInt;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use Value::{Array, Bool, Float, Null, Object};

pub const ENDPOINT_FAILURES: [&str; 5] = [
    "refused",
    "timeout",
    "unavailable",
    "upstream_error",
    "tunnel_down",
];
pub const ANSWERED_WITHOUT_IDENTITY: [&str; 8] = [
    "load_state_unreported",
    "identity_unknown",
    "multiple_loaded",
    "model_unreported",
    "model_id_too_long",
    "models_unreadable",
    "model_not_loaded",
    "no_models",
];

#[derive(Debug, PartialEq, Eq)]
pub struct FleetError {
    pub code: &'static str,
    pub message: String,
}

type Outcome<T> = Result<T, FleetError>;

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn field<'a>(row: &'a Value, key: &str) -> &'a Value {
    row.get(key).unwrap_or(const { &Null })
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
pub(crate) fn text(value: &Value) -> Option<&str> {
    value.as_str()
}

// fleet_state.py: def _fact(identity, scope, label, source, row, now, default, parent=None)
fn fallback<'a>(value: &'a Value, default: &'a Value) -> &'a Value {
    if value.truthy() {
        value
    } else {
        default
    }
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn records(value: &Value) -> Outcome<Vec<&Value>> {
    let kind = match value {
        Array(rows) => return Ok(rows.iter().filter(|v| matches!(v, Object(_))).collect()),
        Object(_) | Value::String(_) => return Ok(Vec::new()),
        v if !v.truthy() => return Ok(Vec::new()),
        Bool(_) => "bool",
        Value::Integer(_) => "int",
        Float(_) => "float",
        Null => unreachable!("None defaults to []"),
    };
    Err(FleetError {
        code: "TYPEERROR",
        message: format!("'{kind}' object is not iterable"),
    })
}

// fleet_state.py: def _prepare_reports(snapshot, rows, roots)
fn hashable(value: &Value) -> Outcome<()> {
    let kind = match value {
        Array(_) => "list",
        Object(_) => "dict",
        _ => return Ok(()),
    };
    Err(FleetError {
        code: "TYPEERROR",
        message: format!("unhashable type: '{kind}'"),
    })
}

// fleet_state.py: def _report_metadata(row, sources)
pub(crate) fn equal(a: &Value, b: &Value) -> bool {
    let mut pending = Vec::new();
    let mut next = Some((a, b));
    while let Some((a, b)) = next {
        let matched = match (a, b) {
            (Bool(flag), Value::Integer(n)) | (Value::Integer(n), Bool(flag)) => {
                n == if *flag { "1" } else { "0" }
            }
            (Bool(flag), Float(n)) | (Float(n), Bool(flag)) => *n == f64::from(*flag),
            (Float(n), Value::Integer(s)) | (Value::Integer(s), Float(n)) => {
                n.fract() == 0.0 && PyInt::from_f64(*n).lexeme() == *s
            }
            (Array(x), Array(y)) if x.len() == y.len() => {
                pending.extend(x.iter().zip(y));
                true
            }
            (Object(x), Object(y)) if x.len() == y.len() => {
                for (key, value) in x {
                    let Some(other) = b.get(key) else {
                        return false;
                    };
                    pending.push((value, other));
                }
                true
            }
            _ => a == b,
        };
        if !matched {
            return false;
        }
        next = pending.pop();
    }
    true
}

// fleet_state.py: def _stamp(value)
pub fn stamp(value: &Value) -> Option<f64> {
    observed_timestamp(&value.as_pystr()?.isoformat_text()?)
}

// fleet_state.py: def _clock(row, now, default)
fn iso(seconds: &Value) -> Outcome<Value> {
    utc_iso(seconds).map(Value::string).map_err(|code| {
        let message = match code {
            "VALUEERROR" if matches!(seconds, Float(n) if n.is_nan()) => {
                "Invalid value NaN (not a number)".into()
            }
            "VALUEERROR" => {
                let (time, _) = utc_parts(seconds).expect("finite timestamp with invalid year");
                let year = time.year as i32;
                format!("year {year} is out of range")
            }
            "OVERFLOWERROR" => "timestamp out of range for platform time_t".into(),
            "OSERROR" if cfg!(target_os = "macos") => {
                "[Errno 84] Value too large to be stored in data type".into()
            }
            "OSERROR" => "[Errno 75] Value too large for defined data type".into(),
            _ => panic!("unexpected utc_iso failure {code}"),
        };
        FleetError { code, message }
    })
}

// fleet_state.py: def _clock(row, now, default)
pub fn clock(row: &Value, now: f64, default: f64) -> Outcome<(Value, &'static str)> {
    let observed = stamp(field(row, "observedAt"));
    let positive = |key| {
        row.get(key)
            .filter(|v| finite_number(v))
            .and_then(|v| number(Some(v)))
            .filter(|v| *v > 0.0)
    };
    let window =
        positive("freshForSeconds").or_else(|| positive("probeIntervalSeconds").map(|v| 2.0 * v));
    let mut expires = stamp(field(row, "expiresAt"));
    let invalid = expires.zip(observed).is_some_and(|(e, o)| e < o);
    if expires.is_none() && observed.is_some() {
        if window.is_some_and(f64::is_infinite)
            && matches!(row.get("probeIntervalSeconds"), Some(Value::Integer(_)))
        {
            return Err(FleetError {
                code: "OVERFLOWERROR",
                message: "int too large to convert to float".into(),
            });
        }
        expires = observed.map(|o| o + window.unwrap_or(default));
    }
    let age = observed.map(|o| now - o);
    let freshness = if invalid {
        "invalid_expiry"
    } else if age.is_none_or(|a| a < -2.0) {
        "unknown"
    } else if expires.is_some_and(|e| now > e) {
        "stale"
    } else {
        "fresh"
    };
    let formatted = |t: Option<f64>| t.map_or(Ok(Null), |n| iso(&Float(n)));
    Ok((
        Value::object(vec![
            ("observedAt", formatted(observed)?),
            ("expiresAt", formatted(expires)?),
            (
                "ageSeconds",
                age.map_or(Null, |a| Float(if a > 0.0 { a } else { 0.0 })),
            ),
        ]),
        freshness,
    ))
}

// fleet_state.py: def _fact(identity, scope, label, source, row, now, default, parent=None)
fn fact(
    identity: &PyStr,
    scope: &str,
    label: &Value,
    source: &str,
    row: &Value,
    now: f64,
    default: f64,
) -> Outcome<(Value, &'static str)> {
    let (mut clock, freshness) = clock(row, now, default)?;
    let parent = if scope == "lane" {
        field(row, "machine").clone()
    } else {
        Null
    };
    let mut result = Value::object(vec![
        ("id", Value::string(identity)),
        ("scope", Value::string(scope)),
        ("label", fallback(label, &Value::string(identity)).clone()),
        ("parentId", parent),
        ("source", Value::string(source)),
    ]);
    let Object(fields) = &mut clock else {
        unreachable!("clock object")
    };
    for (key, value) in fields.drain(..) {
        result.set(&key, value);
    }
    result.set("completeness", Value::string("unknown"));
    result.set(
        "reason",
        fallback(field(row, "reason"), field(row, "reasonCode")).clone(),
    );
    result.set("state", Value::string("unknown"));
    result.set("evidence", row.clone());
    Ok((result, freshness))
}

// fleet_state.py: def _fact(identity, scope, label, source, row, now, default, parent=None)
fn evidence(fact: &mut Value) -> &mut Value {
    let Object(fields) = fact else {
        unreachable!("fact object")
    };
    &mut fields
        .iter_mut()
        .find(|(k, _)| k == "evidence")
        .expect("fact evidence")
        .1
}

// fleet_state.py: def _identity_only(row)
pub fn identity_only(row: &Value) -> bool {
    text(field(row, "observationSource")) == Some("registry")
        || text(field(row, "inventoryScope")) == Some("configured-lanes")
}

// fleet_state.py: def _machine_state(fact, row, freshness)
fn machine_state(fact: &mut Value, row: &Value, freshness: &str, now: f64) {
    let code = field(row, "reasonCode");
    if freshness != "fresh" || text(code) == Some("stale") {
        for key in ["loadedCount", "busyCount"] {
            if row.contains_key(key) {
                evidence(fact).set(key, Null);
            }
        }
    }
    if row.contains_key("busyCount") && !crate::machine_state::slot_current(row, now) {
        evidence(fact).set("busyCount", Null);
    }
    let reason = if !row.truthy() || identity_only(row) {
        Value::string("host_not_measured")
    } else if freshness == "invalid_expiry" {
        Value::string("invalid_expiry")
    } else if freshness == "unknown" {
        Value::string(if field(fact, "observedAt").truthy() {
            "clock_skew"
        } else {
            "not_observed"
        })
    } else if freshness == "stale" || text(code) == Some("stale") {
        fact.set("state", Value::string("stale"));
        Value::string("stale")
    } else if matches!(text(field(row, "state")), Some("up" | "down")) {
        fact.set("state", Value::string("reported"));
        fact.set(
            "completeness",
            Value::string(if field(row, "modelsComplete") == &Bool(true) {
                "complete"
            } else {
                "partial"
            }),
        );
        fallback(code, &Value::string("reported")).clone()
    } else {
        fallback(code, &Value::string("host_not_measured")).clone()
    };
    fact.set("reason", reason);
}

// fleet_state.py: def _report_metadata(row, sources)
fn identity(row: &Value) -> &Value {
    fallback(field(row, "id"), field(row, "host"))
}

// fleet_state.py: def targets(items)
fn targets<'a>(items: &[&'a Value]) -> HashSet<&'a PyStr> {
    items
        .iter()
        .flat_map(|item| {
            ["attributedMachineId", "registryMachineId", "machineId"]
                .into_iter()
                .filter_map(|key| field(item, key).as_pystr().filter(|id| !id.is_empty()))
        })
        .collect()
}

#[derive(Debug)]
pub struct Metadata<'a> {
    pub declared: Option<&'a PyStr>,
    pub has_attribution: bool,
    pub marked: bool,
}

// fleet_state.py: def _report_metadata(row, sources)
pub fn report_metadata<'a>(row: &'a Value, sources: &[&'a Value]) -> Metadata<'a> {
    let id = identity(row);
    let related: Vec<_> = sources
        .iter()
        .copied()
        .filter(|s| {
            equal(field(s, "node"), id)
                || field(s, "host").truthy() && equal(field(s, "host"), field(row, "host"))
                || field(s, "id").truthy() && equal(field(s, "id"), field(row, "sourceId"))
        })
        .collect();
    let mut carriers = vec![row];
    if let Some(source @ Object(_)) = row.get("source") {
        carriers.push(source);
    }
    let mut attributed = targets(&carriers);
    if attributed.is_empty() {
        attributed = targets(&related);
    }
    let marked = carriers.iter().chain(&related).any(|item| {
        field(item, "legacy") == &Bool(true)
            || ["id", "sourceId", "source"]
                .iter()
                .any(|key| text(field(item, key)) == Some("legacy-pc"))
    });
    Metadata {
        declared: if attributed.len() == 1 {
            attributed.iter().copied().next()
        } else {
            None
        },
        has_attribution: !attributed.is_empty(),
        marked,
    }
}

// fleet_state.py: def _coverage(lanes)
pub fn coverage<'a>(lanes: impl IntoIterator<Item = &'a Value>) -> Value {
    let (mut count, mut answering, mut unavailable, mut stale, mut unknown) = (0, 0, 0, 0, 0);
    for lane in lanes {
        count += 1;
        match text(lane.get("state").expect("lane state")) {
            Some("endpoint answering") => answering += 1,
            Some("endpoint unavailable") => unavailable += 1,
            Some("stale") => stale += 1,
            Some("unknown") => unknown += 1,
            _ => (),
        }
    }
    let uncertain = answering == 0 && (count == 0 || unknown != 0 || stale != 0);
    Value::object(vec![
        ("lanes", Value::integer(count)),
        (
            "answering",
            if uncertain {
                Null
            } else {
                Value::integer(answering)
            },
        ),
        ("unavailable", Value::integer(unavailable)),
        ("stale", Value::integer(stale)),
        ("unknown", Value::integer(unknown)),
    ])
}

// fleet_state.py: def _build_roots(nodes)
fn build_roots(nodes: &[&Value]) -> Value {
    let mut roots = Object(Vec::new());
    for &node in nodes {
        if text(field(node, "role")) == Some("machine") {
            if let Some(id) = field(node, "id").as_pystr() {
                roots.set(id, node.clone());
            }
        }
    }
    for node in nodes {
        if matches!(text(field(node, "role")), Some("machine" | "client")) {
            continue;
        }
        if let Some(parent) = field(node, "machine")
            .as_pystr()
            .filter(|p| !roots.contains_key(*p))
        {
            roots.set(
                parent,
                Value::object(vec![
                    ("id", Value::string(parent)),
                    ("label", Value::string(parent)),
                    ("role", Value::string("machine")),
                ]),
            );
        }
    }
    roots
}

// fleet_state.py: def _local_identity(snapshot, rows, roots)
fn local_identity(snapshot: &Value, rows: &[&Value], roots: &mut Value) -> PyStr {
    let local = rows.iter().find(|row| {
        text(field(row, "trust")) == Some("local")
            || text(field(row, "role")) == Some("this-machine")
            || text(field(row, "source")) == Some("local")
    });
    let default = if matches!(text(field(snapshot, "host")), Some("pc" | "windows"))
        || text(field(snapshot, "platform")) == Some("windows")
    {
        "pc"
    } else {
        "mac"
    };
    let id = local
        .map(|row| identity(row))
        .filter(|id| id.truthy())
        .map_or_else(|| PyStr::from(default), |v| py_unicode(Some(v)));
    if !roots.contains_key(&id) {
        let label = if id == "mac" {
            "This Mac"
        } else {
            "This machine"
        };
        roots.set(
            &id,
            Value::object(vec![
                ("id", Value::string(&id)),
                ("label", Value::string(label)),
            ]),
        );
    }
    id
}

// fleet_state.py: def _prepare_reports(snapshot, rows, roots)
fn prepare_reports<'a>(
    snapshot: &'a Value,
    rows: &[&'a Value],
    roots: &Value,
) -> Outcome<(Vec<Metadata<'a>>, Option<&'a PyStr>)> {
    let sources = records(field(snapshot, "sources"))?;
    let mut metadata = Vec::with_capacity(rows.len());
    let mut eligible = HashSet::new();
    let mut marked = HashSet::new();
    for &row in rows {
        let info = report_metadata(row, &sources);
        if text(field(row, "platform")) == Some("windows") {
            let id = identity(row);
            hashable(id)?;
            let candidate = id.as_pystr();
            if !candidate.is_some_and(|k| roots.contains_key(k))
                && text(field(row, "observationSource")) != Some("registry")
                && !info.has_attribution
            {
                eligible.insert(candidate);
                if info.marked {
                    marked.insert(candidate);
                }
            }
        }
        metadata.push(info);
    }
    let candidates = if marked.is_empty() { eligible } else { marked };
    let legacy = if candidates.len() == 1 {
        candidates.into_iter().next().flatten()
    } else {
        None
    };
    Ok((metadata, legacy))
}

#[derive(Default)]
struct Reports<'a> {
    by_id: HashMap<PyStr, &'a Value>,
    peer_reports: HashMap<PyStr, Vec<(&'a PyStr, &'a Value)>>,
}

// fleet_state.py: def _merge_root_rows(snapshot, rows, roots, metadata, local_id, legacy_peer_id)
fn merge_root_rows<'a>(
    rows: &[&'a Value],
    roots: &mut Value,
    metadata: &[Metadata<'_>],
    local_id: &PyStr,
    legacy_peer_id: Option<&PyStr>,
) -> Reports<'a> {
    let mut reports = Reports::default();
    let Object(items) = roots else {
        unreachable!("machine roots")
    };
    let mut replacements = items
        .iter()
        .filter(|(_, root)| text(field(root, "replaces")) == Some("legacy-pc"));
    let replacement = replacements
        .next()
        .map(|(id, _)| id.clone())
        .filter(|id| !id.is_empty() && replacements.next().is_none());
    for (&row, info) in rows.iter().zip(metadata) {
        let Some(report_id) = identity(row).as_pystr().filter(|id| !id.is_empty()) else {
            continue;
        };
        let id = if let Some(declared) = info.declared.filter(|id| roots.contains_key(*id)) {
            declared
        } else if !info.has_attribution
            && !roots.contains_key(report_id)
            && Some(report_id) == legacy_peer_id
        {
            replacement.as_ref().unwrap_or(report_id)
        } else {
            report_id
        };
        if text(field(row, "observationSource")) == Some("registry") {
            if !roots.contains_key(id) {
                roots.set(
                    id,
                    Value::object(vec![
                        ("id", Value::string(id)),
                        ("label", field(row, "label").clone()),
                        ("observationSource", Value::string("registry")),
                    ]),
                );
            }
            continue;
        }
        if replacement.is_some()
            && text(field(row, "platform")) == Some("windows")
            && report_id != local_id
            && matches!(report_id.as_str(), Some("pc" | "windows"))
            && field(row, "observedAt") == &Null
            && row
                .get("trust")
                .is_none_or(|v| text(v) == Some("unverified"))
            && row
                .get("reasonCode")
                .is_none_or(|v| text(v) == Some("not_observed"))
        {
            continue;
        }
        reports.by_id.entry(id.to_owned()).or_insert(row);
        if id != report_id {
            reports
                .peer_reports
                .entry(id.to_owned())
                .or_default()
                .push((report_id, row));
        }
        if !roots.contains_key(id) {
            let label = fallback(field(row, "label"), field(row, "host"));
            roots.set(
                id,
                Value::object(vec![
                    ("id", Value::string(id)),
                    ("label", fallback(label, &Value::string(id)).clone()),
                ]),
            );
        }
    }
    reports
}

// fleet_state.py: def _build_lane_facts(nodes, now)
pub fn build_lane_facts(nodes: &[&Value], now: f64) -> Outcome<Vec<Value>> {
    let mut lanes = Vec::new();
    let mut seen = HashSet::new();
    for node in nodes {
        let Some(id) = field(node, "id").as_pystr() else {
            continue;
        };
        let reason = field(node, "reason");
        if matches!(text(field(node, "role")), Some("machine" | "client"))
            || text(reason) == Some("not_configured")
            || !seen.insert(id)
        {
            continue;
        }
        let source = if text(field(node, "observationSource")) == Some("registry") {
            "registry /v1/models"
        } else {
            "inference endpoint"
        };
        let default = if text(field(node, "machine")) == Some("pc") {
            30.0
        } else {
            3.0
        };
        let (mut lane, freshness) =
            fact(id, "lane", field(node, "label"), source, node, now, default)?;
        let answering = matches!(text(field(node, "health")), Some("ok" | "degraded"))
            && field(node, "modelId")
                .as_pystr()
                .is_some_and(|m| !m.is_empty());
        match (freshness, text(reason)) {
            ("invalid_expiry", _) => lane.set("reason", Value::string("invalid_expiry")),
            ("unknown", _) => {
                let why = if field(&lane, "observedAt").truthy() {
                    Value::string("clock_skew")
                } else {
                    fallback(reason, &Value::string("not_observed")).clone()
                };
                lane.set("reason", why);
            }
            ("fresh", _) if answering => {
                lane.set("state", Value::string("endpoint answering"));
                lane.set("completeness", Value::string("complete"));
                lane.set("reason", reason.clone());
            }
            ("stale", _) | ("fresh", Some("stale")) => {
                lane.set("state", Value::string("stale"));
                lane.set("reason", Value::string("stale"));
            }
            ("fresh", reason_text) => {
                hashable(reason)?;
                if reason_text.is_some_and(|r| ENDPOINT_FAILURES.contains(&r)) {
                    lane.set("state", Value::string("endpoint unavailable"));
                    lane.set("completeness", Value::string("complete"));
                } else {
                    lane.set(
                        "reason",
                        fallback(reason, &Value::string("identity_not_measured")).clone(),
                    );
                    if reason_text.is_some_and(|r| ANSWERED_WITHOUT_IDENTITY.contains(&r)) {
                        evidence(&mut lane).set("endpointAnswered", Bool(true));
                    }
                }
            }
            _ => unreachable!("known freshness"),
        }
        evidence(&mut lane).set(
            "healthScope",
            Value::string("endpoint identity only; host, hardware and inference activity unknown"),
        );
        lanes.push(lane);
    }
    Ok(lanes)
}

// fleet_state.py: def _build_machine_facts(snapshot, roots, lanes, by_id, peer_reports, local_id, now)
fn reconcile_local(snapshot: &Value, row: &mut Value, local_id: &PyStr) -> Outcome<()> {
    let mut hosts = vec![
        Value::string(local_id),
        field(snapshot, "host").clone(),
        field(row, "host").clone(),
    ];
    for host in &hosts {
        hashable(host)?;
    }
    match text(field(row, "platform")) {
        Some("mac" | "macos") => hosts.push(Value::string("mac")),
        Some("windows") => hosts.extend([Value::string("windows"), Value::string("pc")]),
        _ => (),
    }
    let mut contradiction = field(snapshot, "inventoryComplete") == &Bool(false);
    if let Some(Array(models)) = snapshot.get("models") {
        let mut found = false;
        for model in models.iter().filter(|v| matches!(v, Object(_))) {
            let host = field(model, "host");
            hashable(host)?;
            if hosts.iter().any(|h| equal(h, host)) {
                found = true;
                contradiction |= !matches!(model.get("loaded"), Some(Bool(_)))
                    || field(model, "inventoryComplete") == &Bool(false);
            }
        }
        contradiction |= !found
            && matches!(row.get("loadedCount"), Some(Value::Integer(n)) if n != "0" && !n.starts_with('-'));
    }
    if contradiction {
        row.set("modelsComplete", Bool(false));
        row.set("loadedCount", Null);
        row.set("busyCount", Null);
    }
    if field(snapshot, "activityKnown") == &Bool(false) {
        row.set("busyCount", Null);
    }
    Ok(())
}

// fleet_state.py: def _build_machine_facts(snapshot, roots, lanes, by_id, peer_reports, local_id, now)
fn build_machine_facts(
    snapshot: &Value,
    roots: &Value,
    lanes: &[Value],
    reports: &Reports<'_>,
    local_id: &PyStr,
    now: f64,
) -> Outcome<Vec<Value>> {
    let Object(roots) = roots else {
        unreachable!("machine roots")
    };
    let mut facts = Vec::with_capacity(roots.len() + lanes.len());
    for (id, root) in roots {
        let local = id == local_id;
        let registry = text(field(root, "observationSource")) == Some("registry");
        let empty = Object(Vec::new());
        let row = reports.by_id.get(id).copied().unwrap_or(&empty);
        let mut adjusted;
        let row = if local && row.truthy() {
            adjusted = row.clone();
            reconcile_local(snapshot, &mut adjusted, local_id)?;
            &adjusted
        } else {
            row
        };
        let children = coverage(
            lanes
                .iter()
                .filter(|lane| field(lane, "parentId").as_pystr() == Some(id)),
        );
        let source = if !row.truthy() {
            "configured membership"
        } else if local {
            "local report"
        } else {
            "peer report"
        };
        let root_label = field(root, "label");
        let label = if registry && root_label.truthy() {
            root_label
        } else {
            fallback(field(row, "label"), root_label)
        };
        let (mut machine, freshness) = fact(
            id,
            "machine",
            label,
            source,
            row,
            now,
            if local { 3.0 } else { 30.0 },
        )?;
        machine_state(&mut machine, row, freshness, now);
        let extra = evidence(&mut machine);
        let unmatched = row.truthy() && !local && !registry && !field(&children, "lanes").truthy();
        extra.set("endpointCounts", children);
        extra.set("configured", root.clone());
        extra.set("unmatchedPeer", Bool(unmatched));
        if let Some(peers) = reports.peer_reports.get(id) {
            let mut nested = Vec::with_capacity(peers.len());
            for &(report_id, report) in peers {
                let label = fallback(field(report, "label"), field(report, "host"));
                let (mut peer, freshness) = fact(
                    report_id,
                    "machine",
                    label,
                    "peer report",
                    report,
                    now,
                    30.0,
                )?;
                machine_state(&mut peer, report, freshness, now);
                nested.push(peer);
            }
            extra.set("peerReports", Array(nested));
        }
        facts.push(machine);
    }
    Ok(facts)
}

// fleet_state.py: def _build_registry(status, document, now)
pub fn build_registry(status: &Value, document: &Value, now: f64) -> Outcome<Option<Value>> {
    if !matches!(status, Object(_)) {
        return Ok(None);
    }
    let mut row = status.clone();
    row.set("observedAt", field(document, "observedAt").clone());
    let (mut registry, freshness) = fact(
        &PyStr::from("remote-machines"),
        "registry",
        &Value::string("Remote machine registry"),
        "registry configuration",
        &row,
        now,
        3.0,
    )?;
    let reason = match text(field(status, "state")) {
        Some("invalid") => "registry_invalid",
        Some("configured") if freshness == "fresh" => {
            registry.set("state", Value::string("reported"));
            registry.set("completeness", Value::string("complete"));
            "registry_configured"
        }
        _ => "registry_unknown",
    };
    registry.set("reason", Value::string(reason));
    Ok(Some(registry))
}

// fleet_state.py: def _compose_summary(lanes, counts, registry_partial, registry)
fn compose_summary(lanes: &[Value], counts: &Value, partial_registry: Option<&Value>) -> PyStr {
    let summary = if lanes.is_empty() {
        "Endpoint coverage unknown; no lane evidence".into()
    } else if field(counts, "answering") == &Null {
        format!("Answering count unknown; {} lanes configured", lanes.len())
    } else {
        format!(
            "{} of {} lanes answering",
            py_str(counts.get("answering")),
            lanes.len()
        )
    };
    let mut summary = PyStr::from(summary);
    for (state, key) in [
        ("endpoint unavailable", "unavailable"),
        ("stale", "stale"),
        ("unknown", "unknown"),
    ] {
        let mut names = Vec::new();
        for lane in lanes
            .iter()
            .filter(|v| text(field(v, "state")) == Some(state))
        {
            let mut name = py_unicode(lane.get("label")) + " (" + &py_unicode(lane.get("id")) + ")";
            if state == "stale" {
                if let Some(Float(age)) = lane.get("ageSeconds") {
                    name.push_str(&format!(", {:.0} s ago", (age + 0.5).floor()));
                }
            }
            if state == "unknown"
                && field(field(lane, "evidence"), "endpointAnswered") == &Bool(true)
            {
                name.push_str(", answered, identity unknown");
            }
            names.push(name);
        }
        if !names.is_empty() {
            summary.push_str(&format!("; {} {key}: ", names.len()));
            summary.append(&PyStr::join(&names, ", "));
        }
    }
    if let Some(registry) = partial_registry {
        let reason = text(field(registry, "reason"))
            .expect("registry reason")
            .replace('_', " ");
        summary = PyStr::from(format!("Partial coverage; {reason}; ")) + &summary;
    }
    summary
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn total(machines: &[Value], key: &str) -> Value {
    let mut sum = PyInt::from_i128(0);
    for machine in machines {
        let row = field(machine, "evidence");
        let Some(Value::Integer(n)) = row.get(key) else {
            return Null;
        };
        if text(field(machine, "state")) != Some("reported")
            || text(field(machine, "completeness")) != Some("complete")
            || text(field(row, "state")) != Some("up")
            || n.starts_with('-')
        {
            return Null;
        }
        sum = sum.add(&PyInt::from_digits(false, n));
    }
    Value::Integer(sum.lexeme())
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
pub fn build_fleet_state(snapshot: &Value, inference: &Value, now: &Value) -> Outcome<Value> {
    let document = if matches!(inference, Object(_)) {
        inference
    } else {
        field(snapshot, "inference")
    };
    let current;
    let now = if matches!(now, Null) {
        current = Float(match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => elapsed.as_secs_f64(),
            Err(before) => -before.duration().as_secs_f64(),
        });
        &current
    } else {
        now
    };
    if !finite_number(now) {
        return Err(FleetError {
            code: "VALUEERROR",
            message: "now must be finite epoch seconds".into(),
        });
    }
    let seconds = number(Some(now)).expect("finite now");
    let rows = records(field(snapshot, "machines"))?;
    let nodes = records(field(document, "nodes"))?;
    let mut roots = build_roots(&nodes);
    let local_id = local_identity(snapshot, &rows, &mut roots);
    let (metadata, legacy_peer_id) = prepare_reports(snapshot, &rows, &roots)?;
    let reports = merge_root_rows(&rows, &mut roots, &metadata, &local_id, legacy_peer_id);
    let lanes = build_lane_facts(&nodes, seconds)?;
    let mut facts = build_machine_facts(snapshot, &roots, &lanes, &reports, &local_id, seconds)?;
    let mut counts = coverage(&lanes);
    let registry = build_registry(field(document, "remoteMachines"), document, seconds)?;
    let partial = registry
        .as_ref()
        .filter(|r| text(field(r, "completeness")) != Some("complete"));
    if partial.is_some() && !field(&counts, "answering").truthy() {
        counts.set("answering", Null);
    }
    counts.set("machines", Value::integer(facts.len() as i128));
    for (output, key) in [("loaded", "loadedCount"), ("busy", "busyCount")] {
        counts.set(
            output,
            if partial.is_some() {
                Null
            } else {
                total(&facts, key)
            },
        );
    }
    let summary = compose_summary(&lanes, &counts, partial);
    let complete = !lanes.is_empty()
        && !field(&counts, "unknown").truthy()
        && !field(&counts, "stale").truthy()
        && partial.is_none();
    let state = if lanes.is_empty() {
        "unknown"
    } else {
        "coverage"
    };
    facts.extend(lanes);
    let mut result = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("observedAt", iso(now)?),
        ("facts", Array(facts)),
        ("counts", counts),
    ]);
    if let Some(registry) = registry {
        result.set("registry", registry);
    }
    result.set(
        "completeness",
        Value::string(if complete { "complete" } else { "partial" }),
    );
    result.set("state", Value::string(state));
    result.set("summary", Value::string(summary));
    Ok(result)
}
