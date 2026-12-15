use crate::json::Value;
use std::collections::{HashMap, HashSet};

pub const ENDPOINT_FAILURES: &[&str] = &[
    "refused",
    "timeout",
    "unavailable",
    "upstream_error",
    "tunnel_down",
];
pub const ANSWERED_WITHOUT_IDENTITY: &[&str] = &[
    "load_state_unreported",
    "identity_unknown",
    "multiple_loaded",
    "model_unreported",
    "model_id_too_long",
    "models_unreadable",
    "model_not_loaded",
    "no_models",
];
pub type ReportMetadata = (Option<String>, bool, bool);
pub type ReportMap = HashMap<String, Vec<(String, Value)>>;

fn obj(v: &Value) -> bool {
    matches!(v, Value::Object(_))
}
fn arr(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    }
}
fn strv(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn truth(v: Option<&Value>) -> bool {
    v.is_some_and(Value::truthy)
}
fn copy(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}
fn dict(p: Vec<(&str, Value)>) -> Value {
    Value::object(p)
}
fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Float(x)) => Some(*x),
        Some(Value::Integer(x)) => x.parse().ok(),
        _ => None,
    }
}
fn pystr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(x) => if *x { "True" } else { "False" }.into(),
        Value::String(x) => x.clone(),
        Value::Integer(x) => x.clone(),
        Value::Float(x) => x.to_string(),
        Value::Array(_) => "[]".into(),
        Value::Object(_) => "{}".into(),
    }
}

// fleet_state.py: def _stamp(value)
pub fn stamp(value: &Value) -> Option<f64> {
    let s = strv(Some(value))?;
    let row = dict(vec![
        ("observedAt", Value::string(s)),
        ("ageSeconds", Value::Float(0.0)),
    ]);
    let age = crate::machine_state::observation_age(&row, 0.0)?;
    let n = num(Some(&age))?;
    Some(-n)
}

// fleet_state.py: def _clock(row, now, default)
pub fn clock(row: &Value, now: f64, default: f64) -> (Value, &'static str) {
    let observed_age = crate::machine_state::observation_age(row, now);
    let observed = observed_age
        .as_ref()
        .and_then(|v| num(Some(v)))
        .map(|age| now - age);
    let window = row
        .get("freshForSeconds")
        .filter(|v| crate::machine_state::finite_number(v))
        .and_then(|v| num(Some(v)))
        .filter(|v| *v > 0.0)
        .or_else(|| {
            row.get("probeIntervalSeconds")
                .filter(|v| crate::machine_state::finite_number(v))
                .and_then(|v| num(Some(v)))
                .filter(|v| *v > 0.0)
                .map(|v| 2.0 * v)
        })
        .unwrap_or(default);
    let expires = row.get("expiresAt").and_then(stamp);
    let invalid = expires.zip(observed).is_some_and(|(e, o)| e < o);
    let expires = expires.or_else(|| observed.map(|o| o + window));
    let age = observed.map(|o| (now - o).max(0.0));
    let freshness = if invalid {
        "invalid_expiry"
    } else if observed.is_none() || observed.is_some_and(|o| now - o < -2.0) {
        "unknown"
    } else if expires.is_some_and(|e| now > e) {
        "stale"
    } else {
        "fresh"
    };
    (
        dict(vec![
            (
                "observedAt",
                observed.map_or(Value::Null, |v| {
                    Value::string(&crate::machine_state::utc_iso(v))
                }),
            ),
            (
                "expiresAt",
                expires.map_or(Value::Null, |v| {
                    Value::string(&crate::machine_state::utc_iso(v))
                }),
            ),
            ("ageSeconds", age.map_or(Value::Null, Value::Float)),
        ]),
        freshness,
    )
}

// fleet_state.py: def _fact(identity, scope, label, source, row, now, default, parent=None)
#[allow(clippy::too_many_arguments)]
pub fn fact(
    identity: &str,
    scope: &str,
    label: Option<&Value>,
    source: &str,
    row: &Value,
    now: f64,
    default: f64,
    parent: Option<&Value>,
) -> (Value, &'static str) {
    let (c, freshness) = clock(row, now, default);
    let reason = row
        .get("reason")
        .filter(|v| truth(Some(v)))
        .or_else(|| row.get("reasonCode"));
    (
        dict(vec![
            ("id", Value::string(identity)),
            ("scope", Value::string(scope)),
            (
                "label",
                label
                    .filter(|v| truth(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| Value::string(identity)),
            ),
            ("parentId", parent.cloned().unwrap_or(Value::Null)),
            ("source", Value::string(source)),
            ("observedAt", copy(c.get("observedAt"))),
            ("expiresAt", copy(c.get("expiresAt"))),
            ("ageSeconds", copy(c.get("ageSeconds"))),
            ("completeness", Value::string("unknown")),
            ("reason", reason.cloned().unwrap_or(Value::Null)),
            ("state", Value::string("unknown")),
            ("evidence", row.clone()),
        ]),
        freshness,
    )
}

// fleet_state.py: def _identity_only(row)
pub fn identity_only(row: &Value) -> bool {
    strv(row.get("observationSource")) == Some("registry")
        || strv(row.get("inventoryScope")) == Some("configured-lanes")
}

// fleet_state.py: def _machine_state(fact, row, freshness)
pub fn machine_state(fact: &mut Value, row: Option<&Value>, freshness: &str) {
    let Some(row) = row.filter(|r| obj(r)) else {
        fact.set("reason", Value::string("host_not_measured"));
        return;
    };
    if identity_only(row) {
        fact.set("reason", Value::string("host_not_measured"));
    } else if freshness == "invalid_expiry" {
        fact.set("reason", Value::string("invalid_expiry"));
    } else if freshness == "unknown" {
        fact.set(
            "reason",
            Value::string(
                if fact
                    .get("observedAt")
                    .is_some_and(|v| !matches!(v, Value::Null))
                {
                    "clock_skew"
                } else {
                    "not_observed"
                },
            ),
        );
    } else if freshness == "stale" || strv(row.get("reasonCode")) == Some("stale") {
        fact.set("state", Value::string("stale"));
        fact.set("reason", Value::string("stale"));
    } else if matches!(strv(row.get("state")), Some("up" | "down")) {
        fact.set("state", Value::string("reported"));
        fact.set(
            "completeness",
            Value::string(
                if matches!(row.get("modelsComplete"), Some(Value::Bool(true))) {
                    "complete"
                } else {
                    "partial"
                },
            ),
        );
        fact.set(
            "reason",
            row.get("reasonCode")
                .filter(|v| truth(Some(v)))
                .cloned()
                .unwrap_or_else(|| Value::string("reported")),
        );
    } else {
        fact.set(
            "reason",
            row.get("reasonCode")
                .filter(|v| truth(Some(v)))
                .cloned()
                .unwrap_or_else(|| Value::string("host_not_measured")),
        );
    }
}

// fleet_state.py: def _report_metadata(row, sources)
pub fn report_metadata(row: &Value, sources: &[Value]) -> (Option<String>, bool, bool) {
    let identity = row
        .get("id")
        .filter(|v| truth(Some(v)))
        .or_else(|| row.get("host"));
    let related: Vec<&Value> = sources
        .iter()
        .filter(|s| {
            s.get("node") == identity
                || truth(s.get("host")) && s.get("host") == row.get("host")
                || truth(s.get("id")) && s.get("id") == row.get("sourceId")
        })
        .collect();
    let mut carriers = vec![row];
    if let Some(src) = row.get("source").filter(|v| obj(v)) {
        carriers.push(src)
    }
    let collect = |items: &[&Value]| -> HashSet<String> {
        items
            .iter()
            .flat_map(|i| {
                ["attributedMachineId", "registryMachineId", "machineId"]
                    .iter()
                    .filter_map(|k| strv(i.get(k)).filter(|s| !s.is_empty()).map(str::to_string))
            })
            .collect()
    };
    let attrs = collect(&carriers);
    let attrs = if attrs.is_empty() {
        collect(&related)
    } else {
        attrs
    };
    let declared = if attrs.len() == 1 {
        attrs.iter().next().cloned()
    } else {
        None
    };
    let marked = carriers.iter().chain(related.iter()).any(|i| {
        matches!(i.get("legacy"), Some(Value::Bool(true)))
            || strv(i.get("id")) == Some("legacy-pc")
            || strv(i.get("sourceId")) == Some("legacy-pc")
            || strv(i.get("source")) == Some("legacy-pc")
    });
    (declared, !attrs.is_empty(), marked)
}

// fleet_state.py: def _coverage(lanes)
pub fn coverage(lanes: &[Value]) -> Value {
    let count = |state: &str| {
        lanes
            .iter()
            .filter(|f| strv(f.get("state")) == Some(state))
            .count()
    };
    let a = count("endpoint answering");
    let stale = count("stale");
    let unknown = count("unknown");
    dict(vec![
        ("lanes", Value::integer(lanes.len() as i128)),
        (
            "answering",
            if a == 0 && (lanes.is_empty() || stale > 0 || unknown > 0) {
                Value::Null
            } else {
                Value::integer(a as i128)
            },
        ),
        (
            "unavailable",
            Value::integer(count("endpoint unavailable") as i128),
        ),
        ("stale", Value::integer(stale as i128)),
        ("unknown", Value::integer(unknown as i128)),
    ])
}

// fleet_state.py: def _build_roots(nodes)
pub fn build_roots(nodes: &[Value]) -> Value {
    let mut roots = Value::Object(Vec::new());
    for n in nodes {
        if strv(n.get("id")).is_some() && strv(n.get("role")) == Some("machine") {
            roots.set(strv(n.get("id")).unwrap(), n.clone());
        }
    }
    for n in nodes {
        let role = strv(n.get("role"));
        if !matches!(role, Some("machine" | "client")) {
            if let Some(p) = strv(n.get("machine")) {
                if !roots.contains_key(p) {
                    roots.set(
                        p,
                        dict(vec![
                            ("id", Value::string(p)),
                            ("label", Value::string(p)),
                            ("role", Value::string("machine")),
                        ]),
                    );
                }
            }
        }
    }
    roots
}

// fleet_state.py: def _local_identity(snapshot, rows, roots)
pub fn local_identity(snapshot: &Value, rows: &[Value], roots: &mut Value) -> String {
    let local = rows.iter().find(|r| {
        strv(r.get("trust")) == Some("local")
            || strv(r.get("role")) == Some("this-machine")
            || strv(r.get("source")) == Some("local")
    });
    let default = if matches!(strv(snapshot.get("host")), Some("pc" | "windows"))
        || strv(snapshot.get("platform")) == Some("windows")
    {
        "pc"
    } else {
        "mac"
    };
    let id = local
        .map(|r| {
            r.get("id")
                .filter(|v| truth(Some(v)))
                .or_else(|| r.get("host"))
                .map(pystr)
                .unwrap_or(default.into())
        })
        .unwrap_or(default.into());
    if !roots.contains_key(&id) {
        roots.set(
            &id,
            dict(vec![
                ("id", Value::string(&id)),
                (
                    "label",
                    Value::string(if id == "mac" {
                        "This Mac"
                    } else {
                        "This machine"
                    }),
                ),
            ]),
        );
    }
    id
}

// fleet_state.py: def _prepare_reports(snapshot, rows, roots)
pub fn prepare_reports(
    snapshot: &Value,
    rows: &[Value],
    roots: &Value,
) -> (Vec<ReportMetadata>, Option<String>) {
    let sources: Vec<Value> = arr(snapshot.get("sources"))
        .into_iter()
        .filter(|s| obj(s))
        .cloned()
        .collect();
    let metadata: Vec<_> = rows.iter().map(|r| report_metadata(r, &sources)).collect();
    let eligible: Vec<String> = rows
        .iter()
        .zip(&metadata)
        .filter_map(|(r, m)| {
            let id = r
                .get("id")
                .filter(|v| truth(Some(v)))
                .or_else(|| r.get("host"));
            (strv(r.get("platform")) == Some("windows")
                && id
                    .and_then(|v| strv(Some(v)))
                    .is_some_and(|s| !roots.contains_key(s))
                && strv(r.get("observationSource")) != Some("registry")
                && !m.1)
                .then(|| id.map(pystr))
                .flatten()
        })
        .collect();
    let marked: Vec<String> = rows
        .iter()
        .zip(&metadata)
        .filter_map(|(r, m)| {
            let id = r
                .get("id")
                .filter(|v| truth(Some(v)))
                .or_else(|| r.get("host"));
            (strv(r.get("platform")) == Some("windows")
                && id
                    .and_then(|v| strv(Some(v)))
                    .is_some_and(|s| !roots.contains_key(s))
                && strv(r.get("observationSource")) != Some("registry")
                && !m.1
                && m.2)
                .then(|| id.map(pystr))
                .flatten()
        })
        .collect();
    let candidates = if marked.is_empty() { eligible } else { marked };
    let ids: HashSet<_> = candidates.into_iter().collect();
    (
        metadata,
        if ids.len() == 1 {
            ids.into_iter().next()
        } else {
            None
        },
    )
}

// fleet_state.py: def _merge_root_rows(snapshot, rows, roots, metadata, local_id, legacy_peer_id)
pub fn merge_root_rows(
    rows: &[Value],
    roots: &mut Value,
    metadata: &[(Option<String>, bool, bool)],
    local_id: &str,
    legacy_peer_id: Option<&str>,
) -> (HashMap<String, Value>, ReportMap) {
    let replacements: Vec<String> = match roots {
        Value::Object(p) => p
            .iter()
            .filter(|(_, v)| strv(v.get("replaces")) == Some("legacy-pc"))
            .map(|(k, _)| k.clone())
            .collect(),
        _ => Vec::new(),
    };
    let replacement = if replacements.len() == 1 {
        replacements.first().map(String::as_str)
    } else {
        None
    };
    let mut by = HashMap::new();
    let mut peers: HashMap<String, Vec<(String, Value)>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let raw = row
            .get("id")
            .filter(|v| truth(Some(v)))
            .or_else(|| row.get("host"));
        let Some(report_id) = raw.and_then(|v| strv(Some(v))) else {
            continue;
        };
        let (attributed, has, _) = &metadata[i];
        let id = if let Some(a) = attributed.as_ref().filter(|a| roots.contains_key(a)) {
            a.clone()
        } else if let Some(replacement_id) = replacement.filter(|_| {
            !*has && !roots.contains_key(report_id) && Some(report_id) == legacy_peer_id
        }) {
            replacement_id.to_string()
        } else {
            report_id.to_string()
        };
        if strv(row.get("observationSource")) == Some("registry") {
            if !roots.contains_key(&id) {
                roots.set(
                    &id,
                    dict(vec![
                        ("id", Value::string(&id)),
                        ("label", copy(row.get("label"))),
                        ("observationSource", Value::string("registry")),
                    ]),
                );
            }
            continue;
        }
        if replacement.is_some()
            && strv(row.get("platform")) == Some("windows")
            && report_id != local_id
            && matches!(report_id, "pc" | "windows")
            && matches!(row.get("observedAt"), None | Some(Value::Null))
            && strv(row.get("trust")).unwrap_or("unverified") == "unverified"
            && strv(row.get("reasonCode")).unwrap_or("not_observed") == "not_observed"
        {
            continue;
        }
        by.entry(id.clone()).or_insert_with(|| row.clone());
        if id != report_id {
            peers
                .entry(id.clone())
                .or_default()
                .push((report_id.into(), row.clone()));
        }
        if !roots.contains_key(&id) {
            roots.set(
                &id,
                dict(vec![
                    ("id", Value::string(&id)),
                    (
                        "label",
                        row.get("label")
                            .filter(|v| truth(Some(v)))
                            .or_else(|| row.get("host"))
                            .cloned()
                            .unwrap_or(Value::string(&id)),
                    ),
                ]),
            );
        }
    }
    (by, peers)
}

// fleet_state.py: def _build_lane_facts(nodes, now)
pub fn build_lane_facts(nodes: &[Value], now: f64) -> Vec<Value> {
    let mut lanes = Vec::new();
    for node in nodes {
        if matches!(strv(node.get("role")), Some("machine" | "client"))
            || strv(node.get("id")).is_none()
            || strv(node.get("reason")) == Some("not_configured")
        {
            continue;
        }
        let id = strv(node.get("id")).unwrap();
        if lanes.iter().any(|x: &Value| strv(x.get("id")) == Some(id)) {
            continue;
        }
        let parent = node.get("machine");
        let source = if strv(node.get("observationSource")) == Some("registry") {
            "registry /v1/models"
        } else {
            "inference endpoint"
        };
        let (mut f, fresh) = fact(
            id,
            "lane",
            node.get("label"),
            source,
            node,
            now,
            if strv(parent) == Some("pc") {
                30.0
            } else {
                3.0
            },
            parent,
        );
        if fresh == "stale" {
            f.set("state", Value::string("stale"));
            f.set("reason", Value::string("stale"));
        } else if fresh == "unknown" || fresh == "invalid_expiry" {
            f.set(
                "reason",
                Value::string(if fresh == "invalid_expiry" {
                    "invalid_expiry"
                } else if !matches!(f.get("observedAt"), Some(Value::Null)) {
                    "clock_skew"
                } else {
                    strv(node.get("reason")).unwrap_or("not_observed")
                }),
            );
        } else if matches!(strv(node.get("health")), Some("ok" | "degraded"))
            && strv(node.get("modelId")).is_some_and(|s| !s.is_empty())
        {
            f.set("state", Value::string("endpoint answering"));
            f.set("completeness", Value::string("complete"));
            f.set("reason", copy(node.get("reason")));
        } else if strv(node.get("reason")) == Some("stale") {
            f.set("state", Value::string("stale"));
            f.set("reason", Value::string("stale"));
        } else if strv(node.get("reason")).is_some_and(|s| ENDPOINT_FAILURES.contains(&s)) {
            f.set("state", Value::string("endpoint unavailable"));
            f.set("completeness", Value::string("complete"));
        } else {
            f.set(
                "reason",
                node.get("reason")
                    .filter(|v| truth(Some(v)))
                    .cloned()
                    .unwrap_or(Value::string("identity_not_measured")),
            );
        }
        if let Some(Value::Object(_)) = f.get("evidence") {
            let mut ev = copy(f.get("evidence"));
            if strv(node.get("reason")).is_some_and(|s| ANSWERED_WITHOUT_IDENTITY.contains(&s))
                && strv(f.get("state")) == Some("unknown")
            {
                ev.set("endpointAnswered", Value::Bool(true));
            }
            ev.set(
                "healthScope",
                Value::string(
                    "endpoint identity only; host, hardware and inference activity unknown",
                ),
            );
            f.set("evidence", ev);
        }
        lanes.push(f);
    }
    lanes
}

// fleet_state.py: def _build_machine_facts(snapshot, roots, lanes, by_id, peer_reports, local_id, now)
pub fn build_machine_facts(
    snapshot: &Value,
    roots: &Value,
    lanes: &[Value],
    by: &HashMap<String, Value>,
    peers: &HashMap<String, Vec<(String, Value)>>,
    local_id: &str,
    now: f64,
) -> Vec<Value> {
    let mut facts = Vec::new();
    let Value::Object(root_pairs) = roots else {
        return facts;
    };
    for (identity, root) in root_pairs {
        let mut row = by.get(identity).cloned();
        if identity == local_id {
            if let Some(r) = row.as_mut() {
                let mut contradiction =
                    matches!(snapshot.get("inventoryComplete"), Some(Value::Bool(false)));
                let models = arr(snapshot.get("models"));
                let host = strv(snapshot.get("host"));
                let rowhost = strv(r.get("host"));
                let platform = strv(r.get("platform"));
                let includes = |h: Option<&str>| {
                    h.is_some_and(|h| {
                        h == identity
                            || Some(h) == host
                            || Some(h) == rowhost
                            || (matches!(platform, Some("mac" | "macos")) && h == "mac")
                            || (platform == Some("windows") && matches!(h, "windows" | "pc"))
                    })
                };
                let local: Vec<&Value> = models
                    .into_iter()
                    .filter(|m| includes(strv(m.get("host"))))
                    .collect();
                if snapshot
                    .get("models")
                    .is_some_and(|v| matches!(v, Value::Array(_)))
                    && (!local.is_empty()
                        || matches!(snapshot.get("models"), Some(Value::Array(_))))
                {
                    contradiction |= local.iter().any(|m| {
                        !matches!(m.get("loaded"), Some(Value::Bool(_)))
                            || matches!(m.get("inventoryComplete"), Some(Value::Bool(false)))
                    }) || local.is_empty()
                        && matches!(r.get("loadedCount"),Some(Value::Integer(n))if n.parse::<i128>().is_ok_and(|x|x>0));
                }
                if contradiction {
                    r.set("modelsComplete", Value::Bool(false));
                    r.set("loadedCount", Value::Null);
                    r.set("busyCount", Value::Null);
                }
                if matches!(snapshot.get("activityKnown"), Some(Value::Bool(false))) {
                    r.set("busyCount", Value::Null);
                }
            }
        }
        let children: Vec<Value> = lanes
            .iter()
            .filter(|l| l.get("parentId") == Some(&Value::string(identity)))
            .cloned()
            .collect();
        let source = if row.is_some() {
            if identity == local_id {
                "local report"
            } else {
                "peer report"
            }
        } else {
            "configured membership"
        };
        let label = if strv(root.get("observationSource")) == Some("registry") {
            root.get("label")
        } else {
            None
        }
        .or_else(|| row.as_ref().and_then(|r| r.get("label")))
        .or_else(|| root.get("label"));
        let empty = Value::Object(Vec::new());
        let evidence = row.as_ref().unwrap_or(&empty);
        let (mut f, fresh) = fact(
            identity,
            "machine",
            label,
            source,
            evidence,
            now,
            if identity == local_id { 3.0 } else { 30.0 },
            None,
        );
        machine_state(&mut f, row.as_ref(), fresh);
        let mut ev = copy(f.get("evidence"));
        ev.set("endpointCounts", coverage(&children));
        ev.set("configured", root.clone());
        ev.set(
            "unmatchedPeer",
            Value::Bool(
                row.is_some()
                    && identity != local_id
                    && strv(root.get("observationSource")) != Some("registry")
                    && children.is_empty(),
            ),
        );
        if let Some(reports) = peers.get(identity) {
            let mut output = Vec::new();
            for (id, report) in reports {
                let label = report
                    .get("label")
                    .filter(|v| truth(Some(v)))
                    .or_else(|| report.get("host"));
                let (mut rf, rfr) =
                    fact(id, "machine", label, "peer report", report, now, 30.0, None);
                machine_state(&mut rf, Some(report), rfr);
                output.push(rf);
            }
            ev.set("peerReports", Value::Array(output));
        }
        f.set("evidence", ev);
        facts.push(f);
    }
    facts
}

// fleet_state.py: def _build_registry(status, document, now)
pub fn build_registry(status: Option<&Value>, document: &Value, now: f64) -> Option<Value> {
    let status = status.filter(|v| obj(v))?;
    let mut row = status.clone();
    row.set("observedAt", copy(document.get("observedAt")));
    let (mut r, fresh) = fact(
        "remote-machines",
        "registry",
        Some(&Value::string("Remote machine registry")),
        "registry configuration",
        &row,
        now,
        3.0,
        None,
    );
    let reason = if strv(status.get("state")) == Some("invalid") {
        "registry_invalid"
    } else if strv(status.get("state")) == Some("configured") && fresh == "fresh" {
        "registry_configured"
    } else {
        "registry_unknown"
    };
    r.set("reason", Value::string(reason));
    if reason == "registry_configured" {
        r.set("state", Value::string("reported"));
        r.set("completeness", Value::string("complete"));
    }
    Some(r)
}

// fleet_state.py: def _compose_summary(lanes, counts, registry_partial, registry)
pub fn compose_summary(
    lanes: &[Value],
    counts: &Value,
    registry_partial: bool,
    registry: &Value,
) -> String {
    let get = |key: &str| {
        counts
            .get(key)
            .unwrap_or_else(|| panic!("missing counts.{key}"))
    };
    let mut summary = if !lanes.is_empty() && matches!(get("answering"), Value::Null) {
        format!(
            "Answering count unknown; {} lanes configured",
            pystr(get("lanes"))
        )
    } else if !lanes.is_empty() {
        format!(
            "{} of {} lanes answering",
            pystr(get("answering")),
            pystr(get("lanes"))
        )
    } else {
        "Endpoint coverage unknown; no lane evidence".into()
    };
    for (state, key) in [
        ("endpoint unavailable", "unavailable"),
        ("stale", "stale"),
        ("unknown", "unknown"),
    ] {
        let affected: Vec<&Value> = lanes
            .iter()
            .filter(|f| {
                let value = f
                    .get("state")
                    .unwrap_or_else(|| panic!("missing fact.state"));
                strv(Some(value)) == Some(state)
            })
            .collect();
        if affected.is_empty() {
            continue;
        }
        let names = affected
            .iter()
            .map(|f| {
                let label = f
                    .get("label")
                    .unwrap_or_else(|| panic!("missing fact.label"));
                let id = f.get("id").unwrap_or_else(|| panic!("missing fact.id"));
                let age = if state != "stale"
                    || matches!(f.get("ageSeconds"), None | Some(Value::Null))
                {
                    String::new()
                } else {
                    match f.get("ageSeconds").expect("ageSeconds") {
                        Value::Integer(s) => format!(", {s} s ago"),
                        Value::Float(n) => {
                            assert!(n.is_finite());
                            format!(", {:.0} s ago", (n + 0.5).floor())
                        }
                        _ => panic!("ageSeconds must be numeric"),
                    }
                };
                let answered = if state == "unknown" {
                    let ev = f
                        .get("evidence")
                        .unwrap_or_else(|| panic!("missing fact.evidence"));
                    assert!(obj(ev), "fact.evidence must be an object");
                    if matches!(ev.get("endpointAnswered"), Some(Value::Bool(true))) {
                        ", answered, identity unknown"
                    } else {
                        ""
                    }
                } else {
                    ""
                };
                format!("{} ({}){}{}", pystr(label), pystr(id), age, answered)
            })
            .collect::<Vec<_>>()
            .join(", ");
        summary.push_str(&format!("; {} {}: {}", affected.len(), key, names));
    }
    if registry_partial {
        let reason = registry
            .get("reason")
            .unwrap_or_else(|| panic!("missing registry.reason"));
        let Value::String(reason) = reason else {
            panic!("registry.reason.replace requires string")
        };
        summary = format!(
            "Partial coverage; {}; {}",
            reason.replace('_', " "),
            summary
        );
    }
    summary
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
pub fn build_fleet_state(snapshot: &Value, inference: Option<&Value>, now: Option<f64>) -> Value {
    let empty = Value::Object(Vec::new());
    let snapshot = if obj(snapshot) { snapshot } else { &empty };
    let document = inference
        .filter(|v| obj(v))
        .or_else(|| snapshot.get("inference").filter(|v| obj(v)))
        .unwrap_or(&empty);
    let now = now.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_secs_f64()
    });
    assert!(
        crate::machine_state::finite_number(&Value::Float(now)),
        "ValueError: now must be finite epoch seconds"
    );
    let rows: Vec<Value> = arr(snapshot.get("machines"))
        .into_iter()
        .filter(|v| obj(v))
        .cloned()
        .collect();
    let nodes: Vec<Value> = arr(document.get("nodes"))
        .into_iter()
        .filter(|v| obj(v))
        .cloned()
        .collect();
    let mut roots = build_roots(&nodes);
    let local = local_identity(snapshot, &rows, &mut roots);
    let (metadata, legacy) = prepare_reports(snapshot, &rows, &roots);
    let (by, peers) = merge_root_rows(&rows, &mut roots, &metadata, &local, legacy.as_deref());
    let lanes = build_lane_facts(&nodes, now);
    let mut facts = build_machine_facts(snapshot, &roots, &lanes, &by, &peers, &local, now);
    facts.extend(lanes.clone());
    let mut counts = coverage(&lanes);
    let registry = build_registry(document.get("remoteMachines"), document, now);
    let partial = registry
        .as_ref()
        .is_some_and(|r| strv(r.get("completeness")) != Some("complete"));
    if partial && !truth(counts.get("answering")) {
        counts.set("answering", Value::Null);
    }
    counts.set(
        "machines",
        Value::integer(match &roots {
            Value::Object(p) => p.len(),
            _ => 0,
        } as i128),
    );
    let machines: Vec<&Value> = facts
        .iter()
        .filter(|f| strv(f.get("scope")) == Some("machine"))
        .collect();
    for (out, field) in [("loaded", "loadedCount"), ("busy", "busyCount")] {
        let measured=machines.iter().all(|f|strv(f.get("state"))==Some("reported")&&strv(f.get("completeness"))==Some("complete")&&strv(f.get("evidence").and_then(|v|v.get("state")))==Some("up")&&matches!(f.get("evidence").and_then(|v|v.get(field)),Some(Value::Integer(n))if n.parse::<i128>().is_ok_and(|x|x>=0)));
        let sum: i128 = machines
            .iter()
            .filter_map(|f| {
                f.get("evidence").and_then(|e| e.get(field)).and_then(|v| {
                    if let Value::Integer(n) = v {
                        n.parse::<i128>().ok()
                    } else {
                        None
                    }
                })
            })
            .sum();
        counts.set(
            out,
            if measured && !partial {
                Value::integer(sum)
            } else {
                Value::Null
            },
        );
    }
    let summary = compose_summary(
        &lanes,
        &counts,
        partial,
        registry.as_ref().unwrap_or(&Value::Null),
    );
    let complete = !lanes.is_empty()
        && num(counts.get("unknown")).unwrap_or(0.0) == 0.0
        && num(counts.get("stale")).unwrap_or(0.0) == 0.0
        && !partial;
    let mut out = dict(vec![
        ("schemaVersion", Value::integer(1)),
        (
            "observedAt",
            Value::string(&crate::machine_state::utc_iso(now)),
        ),
        ("facts", Value::Array(facts)),
        ("counts", counts),
        (
            "completeness",
            Value::string(if complete { "complete" } else { "partial" }),
        ),
        (
            "state",
            Value::string(if lanes.is_empty() {
                "unknown"
            } else {
                "coverage"
            }),
        ),
        ("summary", Value::string(&summary)),
    ]);
    if let Some(r) = registry {
        out.set("registry", r);
    }
    out
}
