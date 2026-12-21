use crate::inference_stats::{record, records, type_name, StatsError};
use crate::json::{self, PyStr, Value};
use crate::machine_state::{finite_number, machine_summary, platform_name, utc_iso};
use crate::mem_guard_common::{int_in, number};
use crate::python_str::text_isprintable;
use std::collections::HashSet;

pub const PROTOCOL: &str = "agiw-peer/2";
pub const CONTRACT: &str = "machine-state/1";
pub const PLATFORMS: [&str; 2] = ["mac", "windows"];
pub const REMOTE_FRESH_SECONDS: f64 = 30.0;
const MAX_MODELS: usize = 32;

// agiw/contract.py: def _text(value, fallback)
fn field<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc.get(name).unwrap_or(const { &Value::Null })
}

// agiw/contract.py: def _text(value, fallback)
pub fn text(value: &Value, fallback: impl Into<PyStr>) -> PyStr {
    match value {
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => fallback.into(),
    }
}

// agiw/contract.py: def _host(value, fallback)
pub fn host(value: &Value, fallback: impl Into<PyStr>) -> PyStr {
    match value.as_str() {
        Some(s) if crate::peer_feed::valid_host(s) => s.into(),
        _ => fallback.into(),
    }
}

// agiw/contract.py: def producer_table(producer)
pub fn producer_table(producer: &Value) -> &'static str {
    match producer.as_pystr() {
        Some(p) if p == "agiw-linux-observer" => "linux_observer",
        Some(p) if p.starts_with("agiw-win-observer ") => "windows_observer",
        _ => "cli_peer_link",
    }
}

// agiw/contract.py: def _platform(document)
pub fn platform(document: &Value) -> &Value {
    field(
        document,
        if field(document, "kind").as_str() == Some("agiw-peer") {
            "platform"
        } else {
            "host"
        },
    )
}

// agiw/contract.py: def _accepted(document)
pub fn accepted(document: &Value) -> Option<&Value> {
    let Value::Array(models) = field(document, "models") else {
        return None;
    };
    (!document.contains_key("error")
        && *field(document, "schemaVersion") == Value::integer(1)
        && matches!(field(document, "observedAt"), Value::String(_))
        && models.len() <= MAX_MODELS
        && models.iter().all(|model| {
            field(model, "id")
                .as_pystr()
                .is_some_and(|id| !id.is_empty())
                && matches!(
                    field(model, "loadedState").as_str(),
                    Some("loaded" | "inactive" | "unknown")
                )
        }))
    .then_some(document)
}

// agiw/contract.py: def _report(document)
pub fn report(document: &Value) -> (Value, Value) {
    let models = field(document, "models");
    let complete = *field(document, "loadedListComplete") == Value::Bool(true)
        && match models {
            Value::Array(list) => {
                list.iter().all(|model| {
                    matches!(
                        field(model, "loadedState").as_str(),
                        Some("loaded" | "inactive")
                    )
                }) && document
                    .get("modelsTotal")
                    .is_none_or(|total| *total == Value::integer(list.len() as i128))
            }
            _ => false,
        };
    let mut health = field(document, "health").clone();
    let producer = producer_table(field(document, "producer"));
    let reason = match (producer, health.as_str()) {
        ("linux_observer", Some("up")) => {
            health = Value::string("ok");
            Value::Null
        }
        (_, Some("unknown")) => Value::string("unavailable"),
        (_, Some("down")) => Value::Null,
        ("linux_observer", _) => Value::string("schema_invalid"),
        (_, Some("ok" | "degraded")) => Value::Null,
        _ => Value::string("schema_invalid"),
    };
    (
        Value::object(vec![
            ("observedAt", field(document, "observedAt").clone()),
            ("health", health),
            ("models", models.clone()),
            ("modelsComplete", Value::Bool(complete)),
            ("handsOff", field(document, "handsOff").clone()),
        ]),
        reason,
    )
}

// agiw/contract.py: def _row(node, name, platform, document, *, now, trust, reason=None)
pub fn row(
    node: impl Into<PyStr>,
    name: &Value,
    platform: &Value,
    document: Option<&Value>,
    now: &Value,
    trust: &str,
    reason: Option<&str>,
) -> Result<Value, &'static str> {
    let node = node.into();
    let host = document
        .filter(|d| field(d, "kind").as_str() == Some("agiw-peer"))
        .map_or_else(|| node.clone(), |d| host(field(d, "host"), &node));
    let (report, reason) = document.map_or_else(
        || (Value::Null, reason.map_or(Value::Null, Value::string)),
        report,
    );
    let fresh = if trust == "local" {
        Value::Null
    } else {
        Value::Float(REMOTE_FRESH_SECONDS)
    };
    let mut item = machine_summary(
        &Value::string(host),
        platform,
        &report,
        now,
        &Value::string(trust),
        &reason,
        &fresh,
    )?;
    item.set("id", Value::string(node));
    if name.as_pystr().is_some_and(|s| !s.is_empty()) {
        item.set("label", name.clone())
    }
    Ok(item)
}

// peer_link.py: def _scalar(value, kind, limit=128)
fn string_field(src: &Value, dst: &mut Value, key: &str, limit: usize) {
    if let Some(Value::String(s)) = src.get(key) {
        if text_isprintable(s) {
            dst.set(key, Value::String(json::text::take(s, limit)))
        }
    }
}

// peer_link.py: def _scalar(value, kind, limit=128)
fn numeric_fields(src: &Value, dst: &mut Value, keys: &[&str], positive: bool) {
    for key in keys {
        let v = field(src, key);
        if finite_number(v) && (!positive || number(Some(v)) >= Some(0.0)) {
            dst.set(key, v.clone());
        }
    }
}

// peer_link.py: def _project_models(doc, out)
fn project_models(doc: &Value, out: &mut Value) {
    let Value::Array(list) = field(doc, "models") else {
        unreachable!()
    };
    if int_in(doc.get("modelsTotal"), 0, 1 << 16).is_some() {
        out.set("modelsTotal", field(doc, "modelsTotal").clone());
    }
    if let Some(Value::Bool(complete)) = doc.get("loadedListComplete") {
        out.set(
            "loadedListComplete",
            Value::Bool(*complete && list.len() <= MAX_MODELS),
        );
    }
    let rows = list
        .iter()
        .take(MAX_MODELS)
        .map(|model| {
            let mut row = Value::object(vec![
                (
                    "id",
                    Value::string(json::text::take(
                        field(model, "id").as_pystr().expect("model id"),
                        256,
                    )),
                ),
                ("loadedState", field(model, "loadedState").clone()),
            ]);
            for key in ["host", "activity", "lane", "servedModel"] {
                string_field(model, &mut row, key, 64)
            }
            numeric_fields(
                model,
                &mut row,
                &["slotsBusy", "slotsTotal", "liveTokensPerSecond"],
                true,
            );
            row
        })
        .collect();
    out.set("models", Value::Array(rows));
}

// peer_link.py: def _project_gpus(doc, out)
fn project_gpus(doc: &Value, out: &mut Value) {
    let mut rows = vec![];
    if let Some(Value::Array(gpus)) = doc.get("gpus") {
        for gpu in gpus
            .iter()
            .take(4)
            .filter(|g| matches!(g, Value::Object(_)))
        {
            let mut row = Value::object(vec![]);
            if matches!(gpu.get("name"), Some(Value::String(s)) if text_isprintable(s)) {
                row.set("name", field(gpu, "name").clone())
            }
            numeric_fields(
                gpu,
                &mut row,
                &[
                    "utilizationPercent",
                    "memoryUsedMiB",
                    "memoryTotalMiB",
                    "temperatureC",
                ],
                false,
            );
            rows.push(row);
        }
    }
    out.set("gpus", Value::Array(rows));
}

// peer_link.py: def _project_memory(doc, out)
fn project_memory(doc: &Value, out: &mut Value) {
    let memory = field(doc, "memory");
    let mut row = Value::object(vec![]);
    if matches!(memory.get("level"), Some(Value::String(s)) if text_isprintable(s)) {
        row.set("level", field(memory, "level").clone())
    }
    numeric_fields(memory, &mut row, &["availablePercent"], false);
    out.set("memory", row);
}

// peer_link.py: def _project_components(doc, out)
fn component_detail(id: &str, state: &str) -> Option<&'static str> {
    Some(match (id, state) {
        ("nisi", "ready") => {
            "Nisi Inference route ready on this Mac (pins verified, edit pair loaded)"
        }
        ("nisi", "partial") => {
            "Nisi Inference pins verified; the Mac edit pair is not fully loaded"
        }
        ("nisi", "in-use") => "A Nisi call is in flight for a live route on this Mac",
        ("nisi", "unresolved") => "A Nisi pending marker on this Mac needs owner recovery",
        ("nisi", "needs-action") => {
            "Nisi Inference host binding drifted since activation on this Mac"
        }
        ("nisi", "unknown") => "Nisi Inference state not known on this Mac",
        ("jev", "configured") => "Jev opted in on this Mac (key never read or shared)",
        ("jev", "unavailable") => "No Jev opt-in on this Mac",
        ("jev", "unknown") => "Jev state not known on this Mac",
        _ => return None,
    })
}

// peer_link.py: def _project_components(doc, out)
fn project_components(doc: &Value, out: &mut Value) {
    let Some(Value::Array(items)) = doc.get("components") else {
        return;
    };
    let mut seen = HashSet::new();
    let mut rows = vec![];
    for item in items.iter().take(4) {
        let Some(id) = field(item, "id").as_str() else {
            continue;
        };
        let label = match id {
            "nisi" => "Nisi route adapter",
            "jev" => "Jev",
            _ => continue,
        };
        if !seen.insert(id) {
            continue;
        }
        let mut row = Value::object(vec![
            ("id", Value::string(id)),
            ("label", Value::string(label)),
        ]);
        if let Some(state) = field(item, "state").as_str().filter(|state| {
            state.len() <= 24
                && state.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && state
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        }) {
            row.set("state", Value::string(state));
            if let Some(detail) =
                component_detail(id, state).filter(|&s| field(item, "detail").as_str() == Some(s))
            {
                row.set("detail", Value::string(detail));
            }
        }
        numeric_fields(item, &mut row, &["lastJudgedAgeSeconds"], true);
        rows.push(row);
    }
    if !rows.is_empty() {
        out.set("components", Value::Array(rows))
    }
}

// peer_link.py: def project_status(doc)
fn project_status(doc: &Value) -> Value {
    let mut out = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("observedAt", field(doc, "observedAt").clone()),
        ("models", Value::Array(vec![])),
    ]);
    for key in ["kind", "host", "platform", "edition", "health", "producer"] {
        string_field(doc, &mut out, key, 64);
    }
    numeric_fields(doc, &mut out, &["observedUnix"], false);
    let hands = field(doc, "handsOff");
    if let Value::Bool(active) = hands.get("active").unwrap_or(hands) {
        out.set("handsOff", Value::Bool(*active))
    }
    project_models(doc, &mut out);
    project_gpus(doc, &mut out);
    project_memory(doc, &mut out);
    string_field(doc, &mut out, "version", 32);
    project_components(doc, &mut out);
    out
}

// agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
pub fn status_document(
    snapshot: Option<&Value>,
    now: &Value,
    full: bool,
    local: Option<&Value>,
    protocol: &str,
    link_error: Option<&str>,
) -> Result<Value, &'static str> {
    status_document_checked(snapshot, now, full, local, protocol, link_error)
        .map_err(|err| err.code)
}

#[derive(Debug, PartialEq, Eq)]
pub struct ContractError {
    pub code: &'static str,
    pub message: String,
}

impl From<StatsError> for ContractError {
    // agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
    fn from(error: StatsError) -> Self {
        let code = error.code();
        let message = match error {
            StatsError::TypeError(s) | StatsError::AttributeError(s) => s,
            _ => unreachable!("record or iterable expected"),
        };
        Self { code, message }
    }
}

// agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
fn timestamp_error(code: &'static str, now: &Value) -> ContractError {
    let message = match code {
        "TYPEERROR" => format!(
            "'{}' object cannot be interpreted as an integer",
            type_name(now)
        ),
        "OVERFLOWERROR" => "timestamp out of range for platform time_t".to_owned(),
        "OSERROR" => {
            let errno = if cfg!(target_os = "macos") { 84 } else { 75 };
            format!("[Errno {errno}] {}", agiw_posix_sys::strerror(errno))
        }
        "VALUEERROR" if matches!(now, Value::Float(v) if v.is_nan()) => {
            "Invalid value NaN (not a number)".to_owned()
        }
        "VALUEERROR" => {
            let (time, _) =
                crate::machine_state::utc_parts(now).expect("year outside datetime range");
            format!("year {} is out of range", time.year)
        }
        _ => panic!("unexpected timestamp error"),
    };
    ContractError { code, message }
}

// agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
pub fn status_document_checked(
    snapshot: Option<&Value>,
    now: &Value,
    full: bool,
    local: Option<&Value>,
    protocol: &str,
    link_error: Option<&str>,
) -> Result<Value, ContractError> {
    let clock;
    let now = if *now == Value::Null {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock is after 1970");
        clock = Value::Float(elapsed.as_secs_f64());
        &clock
    } else {
        now
    };
    let running = snapshot.is_some_and(|v| *v != Value::Null);
    let empty = Value::object(vec![]);
    let snapshot = snapshot.filter(|v| v.truthy()).unwrap_or(&empty);
    let me = snapshot
        .get("self")
        .filter(|v| v.truthy())
        .or(local.filter(|v| v.truthy()))
        .unwrap_or(&empty);
    record(snapshot)?;
    record(me)?;
    let kind = platform_name(field(me, "host"));
    let node = text(field(me, "node"), kind.unwrap_or("local"));
    let name = field(me, "name");
    let identity = Value::object(vec![
        ("node", Value::string(&node)),
        ("name", Value::string(text(name, &node))),
        ("host", field(me, "host").clone()),
    ]);
    let status = field(snapshot, "selfStatus");
    let local_doc = accepted(status);
    let reason = link_error.filter(|s| !s.is_empty()).unwrap_or(
        if status.contains_key("error") && field(status, "code").as_str() == Some("timeout") {
            "timeout"
        } else {
            "unavailable"
        },
    );
    let mut machines = vec![row(
        &node,
        name,
        &kind.map_or(Value::Null, Value::string),
        local_doc,
        now,
        "local",
        Some(reason),
    )
    .expect("local row")];
    let mut documents = Value::object(vec![]);
    if let Some(doc) = local_doc {
        documents.set(&node, project_status(doc))
    }
    let mut seen = HashSet::from([node]);
    let peers = snapshot
        .get("peers")
        .map(records)
        .transpose()?
        .unwrap_or_default();
    for peer in peers {
        record(peer)?;
        if !field(peer, "paired").truthy() {
            continue;
        }
        let name = field(peer, "name");
        let node = text(field(peer, "node"), text(name, "peer"));
        if !seen.insert(node.clone()) {
            continue;
        }
        let state = text(field(peer, "state"), "");
        let doc = if state == "connected" {
            accepted(field(peer, "status"))
        } else {
            None
        };
        let kind = doc.map_or_else(|| field(peer, "host"), platform);
        let reason = if state == "connected" {
            "unavailable"
        } else if state == "connecting" || peer.get("lastHello") == Some(&Value::Null) {
            "not_observed"
        } else {
            "not_connected"
        };
        machines.push(
            row(&node, name, kind, doc, now, "authenticated", Some(reason))
                .expect("authenticated row"),
        );
        if let Some(doc) = doc {
            documents.set(&node, project_status(doc))
        }
    }
    for expected in PLATFORMS {
        if !machines
            .iter()
            .any(|r| field(r, "platform").as_str() == Some(expected))
        {
            let value = Value::string(expected);
            machines.push(
                machine_summary(
                    &value,
                    &value,
                    &Value::Null,
                    now,
                    &Value::string("unverified"),
                    &Value::Null,
                    &Value::Null,
                )
                .expect("missing platform"),
            );
        }
    }
    let mut stamp = utc_iso(now).map_err(|code| timestamp_error(code, now))?;
    assert!(stamp.ends_with('Z'));
    stamp.pop();
    stamp.push_str("+00:00");
    let state = if running {
        "running"
    } else if link_error.is_some_and(|s| !s.is_empty()) {
        "unreachable"
    } else {
        "not_running"
    };
    let mut result = Value::object(vec![
        ("schemaVersion", Value::integer(2)),
        ("contract", Value::string(CONTRACT)),
        ("sampledAt", now.clone()),
        ("observedAt", Value::string(stamp)),
        (
            "protocol",
            snapshot
                .get("protocol")
                .cloned()
                .unwrap_or_else(|| Value::string(protocol)),
        ),
        ("linkState", Value::string(state)),
        ("self", identity),
        ("machines", Value::Array(machines)),
        ("signed", Value::Bool(true)),
        ("encrypted", Value::Bool(false)),
    ]);
    if full {
        result.set("documents", documents)
    }
    Ok(result)
}
