use super::*;
use crate::fleet_state::equal;
use crate::inference_stats::{self, type_name, StatsError};
use crate::machine_state::{finite_number, PEER_FUTURE_SKEW};
use crate::mem_guard_common::{int_in, schema_one};
use crate::python_str::{float_from_str, fsdecode, repr, strip, text_isprintable};
use crate::python_sum::integer_float;
use std::collections::{HashMap, HashSet};
use Value::{Array, Bool, Float, Null, Object};

mod plist;
pub use plist::app_version;

pub const SHARE_PLATFORM: &str = "macos";
pub const PRESENCE_READS: [&str; 2] = ["agiw-peers", "windows-status.json"];
const MODEL_FILE_SUFFIXES: [&str; 11] = [
    "gguf",
    "safetensors",
    "bin",
    "mlx",
    "npz",
    "pt",
    "pth",
    "ckpt",
    "onnx",
    "mlmodel",
    "mlpackage",
];
const HOME_ROOTS: [&str; 2] = ["users", "home"];
const SYSTEM_ROOTS: [&str; 12] = [
    "private",
    "var",
    "tmp",
    "volumes",
    "opt",
    "usr",
    "etc",
    "library",
    "system",
    "applications",
    "root",
    "mnt",
];
const URI_SCHEMES: [&str; 12] = [
    "file", "http", "https", "ftp", "sftp", "s3", "gs", "hf", "smb", "afp", "nfs", "data",
];

// peer_feed.py: def _strip_model_suffix(name)
pub fn strip_model_suffix(name: &PyStr) -> PyStr {
    let mut pieces = name.split('.');
    let mut end = pieces.next().expect("first piece").len();
    for piece in pieces {
        if piece
            .as_str()
            .is_some_and(|s| MODEL_FILE_SUFFIXES.contains(&s.to_lowercase().as_str()))
        {
            return json::text::take(name, end);
        }
        end += piece.len() + 1;
    }
    name.clone()
}

// peer_feed.py: def _final_name(text)
fn last_part(mut parts: impl DoubleEndedIterator<Item = PyStr>) -> Option<PyStr> {
    let usable = |s: &PyStr| !matches!(s.as_str(), Some("" | "." | ".."));
    let name = parts.rfind(usable)?;
    if name.starts_with("~")
        || parts.next_back().is_some_and(|s| {
            s.as_str()
                .is_some_and(|part| HOME_ROOTS.contains(&part.to_lowercase().as_str()))
        })
    {
        return None;
    }
    let stem = strip_model_suffix(&name).strip();
    (usable(&stem) && !stem.contains("%")).then(|| json::text::take(&stem, 120))
}

// peer_feed.py: def _final_name(text)
pub fn final_name(text: &PyStr) -> Option<PyStr> {
    let unified: PyStr = text
        .codepoints()
        .map(|point| match char::from_u32(point) {
            Some('\\' | ':') => u32::from('/'),
            _ => point,
        })
        .collect();
    last_part(unified.split('/'))
}

// CPython 3.13, Lib/urllib/parse.py: def unquote(string, encoding='utf-8', errors='replace')
fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'%' && cursor + 2 < bytes.len() {
            let high = char::from(bytes[cursor + 1]).to_digit(16);
            let low = char::from(bytes[cursor + 2]).to_digit(16);
            if let (Some(a), Some(b)) = (high, low) {
                out.push((a * 16 + b) as u8);
                cursor += 3;
                continue;
            }
        }
        out.push(bytes[cursor]);
        cursor += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// peer_feed.py: def public_id(value)
fn registry_part(part: &str, tag: bool) -> bool {
    (tag || part.len() <= 120)
        && part
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && part.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"._-".contains(&b) || !tag && b"@:+".contains(&b)
        })
}

#[derive(Default)]
pub(crate) struct PublicIds {
    sources: HashMap<String, String>,
    pub(crate) collision: bool,
}

impl PublicIds {
    pub(crate) fn project(&mut self, source: &Value) -> Option<String> {
        self.record(source, public_id(source)?)
    }

    pub(crate) fn read(&mut self, source: &Value) -> Option<String> {
        self.record(source, published_id(source)?)
    }

    fn record(&mut self, source: &Value, name: String) -> Option<String> {
        let raw = string(source)?;
        self.collision |= self
            .sources
            .entry(name.clone())
            .or_insert_with(|| raw.to_owned())
            != raw;
        Some(name)
    }
}

pub(crate) fn published_id(value: &Value) -> Option<String> {
    if strip(string(value)?).is_empty() {
        return None;
    }
    served_model(value)
}

pub(crate) fn has_path_separator(raw: &PyStr) -> bool {
    ["/", "\\", "%2f", "%2F", "%5c", "%5C"]
        .iter()
        .any(|part| raw.contains(*part))
}

pub(crate) fn served_model(value: &Value) -> Option<String> {
    let raw = string(value)?;
    if !text_isprintable(raw) {
        return None;
    }
    if value.as_pystr().is_some_and(has_path_separator) {
        return public_id(value);
    }
    Some(json::text::take(raw, 120))
}

// peer_feed.py: def public_id(value)
pub fn public_id(value: &Value) -> Option<String> {
    let raw = string(value)?;
    if !text_isprintable(raw) {
        return None;
    }
    let id = strip(raw);
    if id.is_empty() {
        return None;
    }
    if id.contains('%') {
        let decoded = unquote(id);
        return text_isprintable(&decoded)
            .then(|| final_name(&PyStr::from(decoded)).and_then(|s| s.into_string().ok()))
            .flatten();
    }
    if let Some((prefix, tag)) = id.split_once(':') {
        let (owner, name) = prefix
            .split_once('/')
            .map_or((None, prefix), |(o, n)| (Some(o), n));
        if owner.is_some_and(|o| !registry_part(o, true))
            || !registry_part(name, true)
            || !registry_part(tag, true)
            || URI_SCHEMES.contains(&name.to_lowercase().as_str())
        {
            return final_name(&PyStr::from(id))?.into_string().ok();
        }
    }
    let parts: Vec<_> = id.split(['/', '\\']).collect();
    if id.contains('\\')
        || id.starts_with(['/', '~'])
        || parts.len() > 2
        || parts
            .iter()
            .any(|&s| matches!(s, "" | "." | "..") || strip_model_suffix(&PyStr::from(s)) != s)
        || parts.len() == 2
            && (HOME_ROOTS.contains(&parts[0].to_lowercase().as_str())
                || SYSTEM_ROOTS.contains(&parts[0].to_lowercase().as_str())
                || !parts.iter().all(|part| registry_part(part, false)))
    {
        return last_part(parts.into_iter().map(PyStr::from))?
            .into_string()
            .ok();
    }
    Some(json::text::take(id, 120))
}

// peer_feed.py: def host_id()
pub fn host_id_from(hostname: &PyStr) -> String {
    let name = hostname
        .split('.')
        .next()
        .expect("short hostname")
        .to_lowercase();
    name.into_string()
        .ok()
        .filter(|s| valid_host(s))
        .unwrap_or_else(|| "mac".into())
}

// peer_feed.py: def host_id()
pub fn host_id() -> FeedResult<String> {
    let name = agiw_posix_sys::peer_feed::hostname().map_err(|e| FeedError::io(e, None))?;
    Ok(host_id_from(&fsdecode(&name)))
}

// peer_feed.py: def _mac_gpus(gpu)
pub fn mac_gpus(gpu: &Value) -> FeedResult<Value> {
    if !matches!(gpu, Object(_)) {
        return Ok(Array(Vec::new()));
    }
    let used = number(field(gpu, "inUseBytes"), 0.0, (1_u64 << 50) as f64)?;
    Ok(Array(vec![Value::object(vec![
        ("index", Value::integer(0)),
        (
            "name",
            text(field(gpu, "model"), 80).map_or(Null, Value::string),
        ),
        (
            "utilizationPercent",
            number(field(gpu, "utilizationPercent"), 0.0, 100.0)?.map_or(Null, Float),
        ),
        (
            "memoryUsedMiB",
            used.map_or(Null, |n| {
                Value::integer((n / 1048576.0).round_ties_even() as i128)
            }),
        ),
        ("memoryTotalMiB", Null),
        ("temperatureC", Null),
    ])]))
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn row_error(error: StatsError) -> FeedError {
    match error {
        StatsError::KeyError(key) => FeedError::new("KeyError", repr(key)),
        StatsError::AttributeError(msg) => FeedError::new("AttributeError", msg),
        StatsError::TypeError(msg) => FeedError::new("TypeError", msg),
        _ => panic!("unexpected row error"),
    }
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn hashable(value: &Value) -> FeedResult<()> {
    if matches!(value, Array(_) | Object(_)) {
        return Err(FeedError::new(
            "TypeError",
            format!("unhashable type: '{}'", type_name(value)),
        ));
    }
    Ok(())
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn rows(value: &Value) -> FeedResult<&[Value]> {
    match value {
        Array(items) => Ok(items),
        Object(_) | Value::String(_) => Ok(&[]),
        _ if !value.truthy() => Ok(&[]),
        _ => Err(FeedError::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(value)),
        )),
    }
}

// peer_feed.py: def mac_components(snapshot)
fn index_rows(items: &Value) -> FeedResult<HashMap<&str, &Value>> {
    let mut index = HashMap::new();
    for row in rows(items)? {
        let id = field(row, "id");
        hashable(id)?;
        if let Some(key) = string(id) {
            index.insert(key, row);
        }
    }
    Ok(index)
}

// peer_feed.py: def mac_components(snapshot)
pub fn mac_components(snapshot: &Value) -> FeedResult<Value> {
    inference_stats::record(snapshot).map_err(row_error)?;
    let components = index_rows(field(snapshot, "components"))?;
    let mut out = Vec::new();
    for (id, label) in [("nisi", "Nisi route adapter"), ("jev", "Jev")] {
        let row = components.get(id).copied().unwrap_or(const { &Null });
        let state = string(field(row, "state")).unwrap_or("unknown");
        let (state, detail) = match (id, state) {
            ("nisi", "ready") => (
                state,
                "Nisi Inference route ready on this Mac (pins verified, edit pair loaded)",
            ),
            ("nisi", "partial") => (
                state,
                "Nisi Inference pins verified; the Mac edit pair is not fully loaded",
            ),
            ("nisi", "in-use") => (
                state,
                "A Nisi call is in flight for a live route on this Mac",
            ),
            ("nisi", "unresolved") => (
                state,
                "A Nisi pending marker on this Mac needs owner recovery",
            ),
            ("nisi", "needs-action") => (
                state,
                "Nisi Inference host binding drifted since activation on this Mac",
            ),
            ("nisi", _) => ("unknown", "Nisi Inference state not known on this Mac"),
            ("jev", "configured") => (state, "Jev opted in on this Mac (key never read or shared)"),
            ("jev", "unavailable") => (state, "No Jev opt-in on this Mac"),
            _ => ("unknown", "Jev state not known on this Mac"),
        };
        let mut item = Value::object(vec![
            ("id", Value::string(id)),
            ("label", Value::string(label)),
            ("state", Value::string(state)),
            ("detail", Value::string(detail)),
        ]);
        if id == "jev" {
            let age = number(field(row, "lastJudgedAgeSeconds"), 0.0, 315360000.0)?;
            item.set(
                "lastJudgedAgeSeconds",
                age.map_or(Null, |n| Value::integer(n.round_ties_even() as i128)),
            );
        }
        out.push(item);
    }
    Ok(Array(out))
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn sampled_at(snapshot: &Value) -> FeedResult<f64> {
    if !snapshot.truthy() {
        return Err(FeedError::new("ValueError", "no snapshot yet"));
    }
    let sampled = inference_stats::required(snapshot, "sampledAt").map_err(row_error)?;
    let value = snapshot.get("fullSampledAt").unwrap_or(sampled);
    let seconds = match value {
        Float(n) => *n,
        Bool(b) => f64::from(*b),
        Value::Integer(d) => {
            integer_float(d).map_err(|e| FeedError::new("OverflowError", e.message))?
        }
        Value::String(s) => s.as_str().and_then(float_from_str).ok_or_else(|| {
            FeedError::new(
                "ValueError",
                format!("could not convert string to float: {}", repr(s)),
            )
        })?,
        _ => {
            return Err(FeedError::new(
                "TypeError",
                format!(
                    "float() argument must be a string or a real number, not '{}'",
                    type_name(value)
                ),
            ))
        }
    };
    if !seconds.is_finite() {
        return Err(FeedError::new(
            "ValueError",
            "snapshot time is not a number",
        ));
    }
    Ok(seconds)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn inventory_unknown(reason: &str) -> FeedError {
    FeedError::new("InventoryUnknown", reason)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn local_rows(snapshot: &Value) -> FeedResult<Vec<&Value>> {
    let mut local = Vec::new();
    for key in ["models", "localInstanceObservations"] {
        local.extend(
            rows(field(snapshot, key))?
                .iter()
                .filter(|r| string(field(r, "host")) == Some("mac")),
        );
    }
    Ok(local)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn model_groups<'a>(rows: &[&'a Value]) -> FeedResult<Vec<(&'a PyStr, Vec<&'a Value>)>> {
    let mut positions = HashMap::new();
    let mut groups: Vec<(&PyStr, Vec<&Value>)> = Vec::new();
    for row in rows {
        let metadata = field(row, "metadata");
        if let Array(instances) = field(metadata, "loadedInstances") {
            if !equal(
                field(metadata, "loadedInstanceCount"),
                &Value::integer(instances.len() as i128),
            ) {
                return Err(inventory_unknown("Mac model instance inventory incomplete"));
            }
        }
        let id = field(row, "id");
        if public_id(id).is_none() {
            return Err(inventory_unknown(
                "Mac model inventory contains an unpublishable identifier",
            ));
        }
        let key = field(row, "modelKey")
            .as_pystr()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.as_pystr().expect("publishable id"));
        let position = *positions.entry(key).or_insert_with(|| {
            groups.push((key, Vec::new()));
            groups.len() - 1
        });
        groups[position].1.push(row);
    }
    Ok(groups)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn cli_row(row: &Value) -> bool {
    string(field(row, "source")) == Some("lms-ps")
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn model_activity(loaded: &[&Value], known: bool) -> FeedResult<&'static str> {
    if !known || loaded.is_empty() {
        return Ok("unknown");
    }
    let cli: Vec<_> = loaded.iter().copied().filter(|row| cli_row(row)).collect();
    let observed = if cli.is_empty() { loaded } else { &cli };
    for word in ["generating", "busy", "queued"] {
        if observed
            .iter()
            .any(|r| string(field(r, "state")) == Some(word))
        {
            return Ok(word);
        }
    }
    if !observed
        .iter()
        .all(|r| string(field(r, "state")) == Some("idle"))
    {
        return Ok("unknown");
    }
    if !cli.is_empty() {
        let mut instances = Vec::new();
        for row in cli {
            let id = row
                .get("instanceId")
                .filter(|id| id.truthy())
                .unwrap_or_else(|| field(row, "id"));
            hashable(id)?;
            instances.push(id);
        }
        for row in loaded {
            let ids = field(row, "loadedInstanceIds");
            if cli_row(row) && ids == &Null {
                continue;
            }
            let Array(ids) = ids else {
                return Ok("unknown");
            };
            for id in ids {
                hashable(id)?;
            }
            if ids.is_empty()
                || !ids
                    .iter()
                    .all(|id| instances.iter().any(|other| equal(id, other)))
            {
                return Ok("unknown");
            }
        }
    }
    Ok("idle")
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn aliases(group: &[&Value], model_id: &str) -> FeedResult<Value> {
    let mut aliases = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |value: &Value| {
        if let Some(alias) = public_id(value) {
            if alias != model_id && seen.insert(alias.clone()) {
                aliases.push(Value::string(alias));
            }
        }
    };
    for row in group {
        for key in ["id", "modelKey", "instanceId"] {
            add(field(row, key));
        }
        match field(row, "loadedInstanceIds") {
            Array(ids) => ids.iter().for_each(&mut add),
            Object(items) => items.iter().for_each(|(key, _)| add(&Value::string(key))),
            Value::String(s) => json::text::characters(s).for_each(|c| add(&Value::String(c))),
            v if v.truthy() => {
                return Err(FeedError::new(
                    "TypeError",
                    format!("Value after * must be an iterable, not {}", type_name(v)),
                ))
            }
            _ => {}
        }
    }
    Ok(Array(aliases))
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn model(key: &PyStr, group: &[&Value], known: bool, ids: &mut PublicIds) -> FeedResult<Value> {
    let row = group
        .iter()
        .copied()
        .find(|r| {
            field(r, "id").as_pystr() == Some(key)
                || string(field(r, "source")) == Some("lmstudio-api")
        })
        .unwrap_or(group[0]);
    let id = group
        .iter()
        .all(|r| cli_row(r))
        .then(|| ids.project(&Value::string(key)))
        .flatten()
        .or_else(|| ids.project(field(row, "id")))
        .expect("validated model id");
    let loaded: Vec<_> = group
        .iter()
        .copied()
        .filter(|r| field(r, "loaded") == &Bool(true))
        .collect();
    let state = if !loaded.is_empty() {
        "loaded"
    } else if group.iter().all(|r| field(r, "loaded") == &Bool(false)) {
        "inactive"
    } else {
        return Err(inventory_unknown("Mac model loaded state unknown"));
    };
    let activity = model_activity(&loaded, known)?;
    let parallel = int_in(row.get("parallel"), 1, 256).filter(|_| !loaded.is_empty());
    Ok(Value::object(vec![
        ("id", Value::string(&id)),
        ("aliases", aliases(group, &id)?),
        ("host", Value::string("mac")),
        ("loadedState", Value::string(state)),
        ("activity", Value::string(activity)),
        ("slotsBusy", Null),
        ("slotsTotal", parallel.map_or(Null, Value::integer)),
    ]))
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn check_inventory(
    snapshot: &Value,
    known: bool,
    sources: &HashMap<&str, &Value>,
) -> FeedResult<()> {
    if let Some(machines) = snapshot.get("machines") {
        for machine in inference_stats::records(machines).map_err(row_error)? {
            inference_stats::record(machine).map_err(row_error)?;
            if string(field(machine, "platform")) == Some("mac")
                && string(field(machine, "host")) == Some("mac")
            {
                if string(field(machine, "state")) != Some("up")
                    || field(machine, "modelsComplete") != &Bool(true)
                {
                    return Err(inventory_unknown("Mac model inventory incomplete"));
                }
                break;
            }
        }
    }
    let mut live = false;
    for id in ["lmstudio-api", "lms-ps"] {
        if let Some(source) = sources.get(id) {
            if string(field(source, "state")) == Some("live") {
                live = true;
                if source
                    .get("modelsComplete")
                    .is_some_and(|value| value != &Bool(true))
                {
                    return Err(inventory_unknown("Mac model inventory incomplete"));
                }
            }
        }
    }
    if !known && !live {
        return Err(inventory_unknown(
            "Mac model inventory unknown (LM Studio inventory and activity both unavailable)",
        ));
    }
    Ok(())
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn direct_inventory(sources: &Value) -> FeedResult<bool> {
    if sources.truthy() {
        for source in inference_stats::records(sources).map_err(row_error)? {
            inference_stats::record(source).map_err(row_error)?;
            if string(field(source, "id")) == Some("lmstudio-api")
                && string(field(source, "state")) == Some("live")
                && string(field(source, "route")) == Some("direct")
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn snapshot_stamp(sampled: f64) -> FeedResult<String> {
    crate::peer_link::iso(sampled).map_err(|e| {
        FeedError::new(
            match e.code {
                "OVERFLOWERROR" => "OverflowError",
                "OSERROR" => "OSError",
                _ => "ValueError",
            },
            e.message,
        )
    })
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
pub fn mac_presence_values(
    snapshot: &Value,
    host_name: &Value,
    version: &Value,
    dashboard_port: &Value,
) -> FeedResult<Value> {
    let sampled = sampled_at(snapshot)?;
    let sources = index_rows(field(snapshot, "sources"))?;
    let known = field(snapshot, "activityKnown") == &Bool(true);
    check_inventory(snapshot, known, &sources)?;
    let rows = local_rows(snapshot)?;
    let mut models = Vec::new();
    let mut ids = PublicIds::default();
    for (key, group) in model_groups(&rows)? {
        models.push(model(key, &group, known, &mut ids)?);
    }
    let total = models.len();
    let loaded = |m: &Value| string(field(m, "loadedState")) == Some("loaded");
    models.sort_by_key(|row| !loaded(row));
    let mut mac_rows = rows
        .iter()
        .filter(|r| !field(r, "representedByInstances").truthy());
    let complete = mac_rows
        .clone()
        .all(|r| field(r, "inventoryComplete") != &Bool(false));
    let inventory_complete = complete && direct_inventory(field(snapshot, "sources"))?;
    let loaded_complete = complete
        && mac_rows.all(|r| matches!(field(r, "loaded"), Bool(_)))
        && (sources
            .get("lms-ps")
            .is_some_and(|r| string(field(r, "state")) == Some("live"))
            || inventory_complete)
        && models.iter().filter(|m| loaded(m)).count() <= MAX_MODELS;
    models.truncate(MAX_MODELS);
    let memory = field(snapshot, "memory");
    let level = string(field(memory, "level")).filter(|s| MEMORY_LEVELS.contains(s));
    let port = int_in(Some(dashboard_port), 1, 65535);
    let host = match host_name {
        Value::String(name) => Value::String(json::text::take(name, 63)),
        Array(items) => Array(items.iter().take(63).cloned().collect()),
        _ => return Err(slice_error(host_name, 63)),
    };
    let mut doc = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("agiw-peer")),
        ("host", host),
        ("platform", Value::string("mac")),
        ("edition", Value::string("mac")),
        ("version", version.as_pystr().map_or(Null, Value::string)),
        ("observedAt", Value::string(snapshot_stamp(sampled)?)),
        (
            "observedUnix",
            Float(format!("{sampled:.3}").parse().expect("finite timestamp")),
        ),
        (
            "health",
            Value::string(if known { "ok" } else { "degraded" }),
        ),
        ("models", Array(models)),
    ]);
    if inventory_complete {
        doc.set("modelsTotal", Value::integer(total as i128));
    }
    if ids.collision {
        doc.set("modelsComplete", Bool(false));
    }
    doc.set(
        "loadedListComplete",
        Bool(loaded_complete && !ids.collision),
    );
    doc.set("gpus", mac_gpus(field(snapshot, "macGpu"))?);
    doc.set(
        "memory",
        Value::object(vec![
            ("level", level.map_or(Null, Value::string)),
            (
                "availablePercent",
                number(field(memory, "availablePercent"), 0.0, 100.0)?.map_or(Null, Float),
            ),
        ]),
    );
    doc.set(
        "dashboard",
        Value::object(vec![
            ("bind", Value::string("loopback")),
            ("port", port.map_or(Null, Value::integer)),
        ]),
    );
    doc.set(
        "reads",
        Array(PRESENCE_READS.into_iter().map(Value::string).collect()),
    );
    doc.set("components", mac_components(snapshot)?);
    Ok(doc)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
pub fn mac_presence(
    snapshot: &Value,
    host_name: &str,
    version: Option<&str>,
    dashboard_port: Option<u16>,
) -> FeedResult<Value> {
    mac_presence_values(
        snapshot,
        &Value::string(host_name),
        &version.map_or(Null, Value::string),
        &dashboard_port.map_or(Null, |n| Value::integer(n.into())),
    )
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
pub(super) fn slice_error(value: &Value, end: usize) -> FeedError {
    projection_exception(crate::peer_link::slice_error(value, end))
}

// peer_feed.py: def _projection_keeps(doc)
fn projection_exception(error: crate::peer_link::Error) -> FeedError {
    let class = match error.code {
        "KEYERROR" => "KeyError",
        "VALUEERROR" => "ValueError",
        _ => "TypeError",
    };
    FeedError::new(class, error.message)
}

// peer_feed.py: def _projection_keeps(doc)
fn length_error(value: &Value) -> FeedError {
    FeedError::new(
        "TypeError",
        format!("object of type '{}' has no len()", type_name(value)),
    )
}

// peer_feed.py: def _projection_keeps(doc)
fn projection_error(place: &str, key: &str) -> FeedError {
    FeedError::new(
        "ValueError",
        format!("presence {place}{key} fails the link projection"),
    )
}

// peer_feed.py: def _projection_keeps(doc)
fn same(row: &Value, place: &str, keys: &[&str]) -> FeedResult<()> {
    inference_stats::record(row).map_err(row_error)?;
    for &key in keys {
        let value = field(row, key);
        if value == &Null {
            continue;
        }
        let kept = match (place, key) {
            ("", "schemaVersion") => schema_one(Some(value)),
            ("", "observedAt") | ("model ", "loadedState") => {
                !matches!(value, Float(n) if n.is_nan())
            }
            ("model ", "id") => published_id(value).as_deref() == value.as_str(),
            ("model ", "slotsBusy" | "slotsTotal") => {
                finite_number(value)
                    && crate::mem_guard_common::number(Some(value)).is_some_and(|n| n >= 0.0)
            }
            ("", "observedUnix") => finite_number(value),
            ("gpu ", "name") | ("memory ", "level") => string(value).is_some_and(text_isprintable),
            ("gpu " | "memory ", _) => finite_number(value),
            _ => string(value)
                .is_some_and(|s| json::text::codepoints(s).count() <= 64 && text_isprintable(s)),
        };
        if !kept {
            return Err(projection_error(place, key));
        }
    }
    Ok(())
}

// peer_feed.py: def _projection_keeps(doc)
pub fn projection_keeps(doc: &Value) -> FeedResult<()> {
    let required = |key| inference_stats::required(doc, key).map_err(row_error);
    let projected = crate::peer_link::project_status(doc).map_err(projection_exception)?;
    let bad_rows = || FeedError::new("ValueError", "presence rows fail the link projection");
    let models: &[Value] = match required("models")? {
        Array(items) => items,
        _ => &[],
    };
    same(
        doc,
        "",
        &[
            "schemaVersion",
            "observedAt",
            "kind",
            "host",
            "platform",
            "edition",
            "health",
            "observedUnix",
        ],
    )?;
    if !matches!(projected.get("models"), Some(Array(rows)) if rows.len() == models.len()) {
        return Err(bad_rows());
    }
    let gpus: &[Value] = match required("gpus")? {
        Array(items) => items,
        other @ (Object(_) | Value::String(_)) if !other.truthy() => &[],
        Object(_) | Value::String(_) => return Err(bad_rows()),
        value => return Err(length_error(value)),
    };
    if gpus.len() > 4 || !gpus.iter().all(|g| matches!(g, Object(_))) {
        return Err(bad_rows());
    }
    for row in models {
        same(
            row,
            "model ",
            &[
                "id",
                "loadedState",
                "host",
                "activity",
                "slotsBusy",
                "slotsTotal",
            ],
        )?;
    }
    for row in gpus {
        same(
            row,
            "gpu ",
            &[
                "name",
                "utilizationPercent",
                "memoryUsedMiB",
                "memoryTotalMiB",
                "temperatureC",
            ],
        )?;
    }
    same(
        required("memory")?,
        "memory ",
        &["level", "availablePercent"],
    )
}

// peer_feed.py: def pc_reader_accepts(doc, host, now)
pub fn pc_reader_accepts(doc: &Value, host: &str, now: f64) -> FeedResult<bool> {
    if field(doc, "schemaVersion") != &Value::integer(1)
        || string(field(doc, "kind")) != Some("agiw-peer")
        || string(field(doc, "host")) != Some(host)
        || !valid_host(host)
    {
        return Ok(false);
    }
    let Some(observed) = number(field(doc, "observedUnix"), f64::MIN, f64::MAX)? else {
        return Ok(false);
    };
    if observed > now + PEER_FUTURE_SKEW
        || now - observed > FRESH_SECONDS
        || string(field(doc, "platform")) != Some(SHARE_PLATFORM)
    {
        return Ok(false);
    }
    let Array(models) = field(doc, "models") else {
        return Ok(false);
    };
    Ok(models.iter().take(32).all(|model| {
        field(model, "id")
            .as_pystr()
            .is_some_and(|id| !id.strip().is_empty())
            && string(field(model, "loadedState"))
                .is_some_and(|state| LOADED_STATES.contains(&state))
    }))
}

// peer_feed.py: def share_presence(snapshot, host, *, version=None, dashboard_port=None, now=None)
pub fn share_presence_at(
    snapshot: &Value,
    host: &str,
    version: Option<&str>,
    dashboard_port: Option<u16>,
    now: f64,
) -> FeedResult<Value> {
    if !valid_host(host) {
        return Err(FeedError::new(
            "ValueError",
            "host name is not fit for a presence file",
        ));
    }
    let mut doc = mac_presence(snapshot, host, version, dashboard_port)?;
    validate_status(&doc, "mac", now)?;
    projection_keeps(&doc)?;
    doc.set("platform", Value::string(SHARE_PLATFORM));
    if !pc_reader_accepts(&doc, host, now)? {
        return Err(FeedError::new(
            "ValueError",
            "presence would not pass the PC reader",
        ));
    }
    if crate::json::dumps(&doc, crate::json::DUMPS_COMPACT).len() > MAX_FILE {
        return Err(FeedError::new("ValueError", "presence larger than 64 KB"));
    }
    Ok(doc)
}

// peer_feed.py: def share_presence(snapshot, host, *, version=None, dashboard_port=None, now=None)
pub fn share_presence(
    snapshot: &Value,
    host: &str,
    version: Option<&str>,
    dashboard_port: Option<u16>,
) -> FeedResult<Value> {
    let now = crate::peer_link::wall_time();
    share_presence_at(snapshot, host, version, dashboard_port, now)
}
