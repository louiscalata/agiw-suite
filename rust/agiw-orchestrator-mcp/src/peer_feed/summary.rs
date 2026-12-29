use super::*;
use crate::machine_state::{observed_timestamp, platform_name, PEER_FUTURE_SKEW};
use crate::python_str::text_isprintable;
use crate::python_sum::integer_float;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use Value::{Array, Bool, Float, Null, Object};

pub const MAX_FEED_DIAGNOSTICS: usize = PEER_MAX_FILES + 1;
const STATUS_MAX_AGE: f64 = 60.0;

// peer_feed.py: def _number(value, low, high)
pub fn number(value: &Value, low: f64, high: f64) -> FeedResult<Option<f64>> {
    let n = match value {
        Value::Integer(digits) => {
            integer_float(digits).map_err(|error| FeedError::new("OverflowError", error.message))?
        }
        Float(n) => *n,
        _ => return Ok(None),
    };
    Ok((n.is_finite() && (low..=high).contains(&n)).then_some(n))
}

// peer_feed.py: def _text(value, limit)
pub fn text(value: &Value, limit: usize) -> Option<String> {
    let s = string(value)?;
    text_isprintable(s).then(|| json::text::take(s, limit))
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
pub fn rounded(value: f64) -> f64 {
    format!("{value:.1}").parse().expect("rounded decimal")
}

// peer_link.py: def _parse_iso(text)
pub fn parse_iso(value: &Value) -> FeedResult<f64> {
    value
        .as_pystr()
        .and_then(PyStr::isoformat_text)
        .as_deref()
        .and_then(observed_timestamp)
        .ok_or_else(|| FeedError::new("ValueError", "status observedAt is not a time"))
}

// peer_link.py: def validate_status(doc, host, now=None)
fn platform_key(doc: &Value) -> &'static str {
    if string(field(doc, "kind")) == Some("agiw-peer") {
        "platform"
    } else {
        "host"
    }
}

// peer_link.py: def validate_status(doc, host, now=None)
fn validate_observation(doc: &Value, host: &str, now: f64) -> FeedResult<f64> {
    let stamp = field(doc, "observedAt");
    if field(doc, "schemaVersion") != &Value::integer(1)
        || string(field(doc, platform_key(doc))) != Some(host)
        || !matches!(stamp, Value::String(_))
    {
        return Err(FeedError::new("ValueError", "status document invalid"));
    }
    let observed = parse_iso(stamp)?;
    if !observed.is_finite() || (now - observed).abs() > STATUS_MAX_AGE {
        return Err(FeedError::new("ValueError", "status is not fresh"));
    }
    Ok(observed)
}

// peer_link.py: def validate_status(doc, host, now=None)
fn model_id(model: &Value) -> Option<&PyStr> {
    let id = field(model, "id").as_pystr()?;
    let state = string(field(model, "loadedState"))?;
    (!id.is_empty() && LOADED_STATES.contains(&state)).then_some(id)
}

// peer_link.py: def validate_status(doc, host, now=None)
pub fn validate_status(doc: &Value, host: &str, now: f64) -> FeedResult<()> {
    let models = match field(doc, "models") {
        Array(items) if items.len() <= MAX_MODELS => items,
        _ => return Err(FeedError::new("ValueError", "status document invalid")),
    };
    validate_observation(doc, host, now)?;
    if models.iter().any(|model| model_id(model).is_none()) {
        return Err(FeedError::new("ValueError", "status model invalid"));
    }
    Ok(())
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn summarize_models(doc: &Value, now: f64) -> FeedResult<(Value, bool)> {
    let Array(raw) = field(doc, "models") else {
        return Ok((Array(Vec::new()), false));
    };
    let mut ids = PublicIds::default();
    let mut rows = Vec::new();
    for model in raw.iter().take(MAX_MODELS) {
        if model_id(model).is_some() {
            if let Some(id) = ids.read(field(model, "id")) {
                rows.push((id, model));
            }
        }
    }
    let lanes = !ids.collision
        && field(doc, "modelsComplete") != &Bool(false)
        && field(doc, "loadedListComplete") != &Bool(false);
    let mut seen = HashMap::new();
    let mut valid = Vec::new();
    for (id, model) in rows {
        let lane = if lanes {
            text(field(model, "lane"), 64).unwrap_or_default()
        } else {
            String::new()
        };
        let (index, previous) = seen
            .entry((id.clone(), lane))
            .or_insert((valid.len(), model));
        if *index == valid.len() {
            valid.push(Some((id, model)));
        } else if field(previous, "loadedState") != field(model, "loadedState")
            || text(field(previous, "activity"), 64) != text(field(model, "activity"), 64)
        {
            valid[*index] = None;
        }
    }
    let mut models = Vec::new();
    for (id, model) in valid.into_iter().flatten() {
        let mut row = Value::object(vec![
            ("id", Value::string(id)),
            ("loadedState", field(model, "loadedState").clone()),
        ]);
        for key in ["activity", "lane"] {
            if let Some(value) = text(field(model, key), 64) {
                row.set(key, Value::string(value));
            }
        }
        if let Some(served) = served_model(field(model, "servedModel")) {
            row.set("servedModel", Value::string(json::text::take(&served, 64)));
        }
        if !crate::machine_state::slot_current(model, now) {
            row.set("activity", Value::string("unknown"));
            models.push(row);
            continue;
        }
        if let Some(at) = model.get("slotObservedUnix") {
            row.set("slotObservedUnix", at.clone());
        }
        for key in ["slotsBusy", "slotsTotal"] {
            let value = field(model, key);
            if number(value, 0.0, 256.0)?.is_some() && matches!(value, Value::Integer(_)) {
                row.set(key, value.clone());
            }
        }
        if let Some(rate) = number(field(model, "liveTokensPerSecond"), 0.0, 100_000.0)? {
            row.set("liveTokensPerSecond", Float(rounded(rate)));
        }
        models.push(row);
    }
    let complete = doc
        .get("modelsComplete")
        .map_or(platform_key(doc) == "platform", |v| v == &Bool(true))
        && doc
            .get("loadedListComplete")
            .is_none_or(|v| v == &Bool(true))
        && !ids.collision
        && models.len() == raw.len()
        && (platform_key(doc) != "platform"
            || field(doc, "modelsTotal") == &Value::integer(models.len() as i128));
    Ok((Array(models), complete))
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn summarize_gpus(doc: &Value) -> FeedResult<Value> {
    let mut gpus = Vec::new();
    if let Array(raw) = field(doc, "gpus") {
        for gpu in raw.iter().take(4).filter(|row| matches!(row, Object(_))) {
            let mut row = Object(Vec::new());
            if let Some(name) = text(field(gpu, "name"), 80) {
                row.set("name", Value::string(name));
            }
            for (key, high) in [
                ("utilizationPercent", 100),
                ("memoryUsedMiB", 1 << 22),
                ("memoryTotalMiB", 1 << 22),
                ("temperatureC", 150),
            ] {
                if let Some(n) = number(field(gpu, key), 0.0, f64::from(high))? {
                    row.set(key, Float(n));
                }
            }
            gpus.push(row);
        }
    }
    Ok(Array(gpus))
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn health<'a>(doc: &'a Value, platform: &str) -> Option<&'a str> {
    string(field(doc, "health")).filter(|word| {
        matches!(*word, "ok" | "degraded" | "down") || (platform == "windows" && *word == "unknown")
    })
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
pub fn summary(doc: &Value, via: &str, now: f64, platform: &str) -> FeedResult<Value> {
    let age = now - validate_observation(doc, platform, now)?;
    if !age.is_finite() || age < -PEER_FUTURE_SKEW {
        return Err(FeedError::new(
            "ValueError",
            "PC observation is dated in the future (clock mismatch)",
        ));
    }
    let (models, complete) = summarize_models(doc, now)?;
    let gpus = summarize_gpus(doc)?;
    let memory = field(doc, "memory");
    let mut projected = Object(Vec::new());
    if let Some(level) = string(field(memory, "level")).filter(|v| MEMORY_LEVELS.contains(v)) {
        projected.set("level", Value::string(level));
    }
    if let Some(free) = number(field(memory, "availablePercent"), 0.0, 100.0)? {
        projected.set("availablePercent", Float(free));
    }
    Ok(Value::object(vec![
        ("via", Value::string(via)),
        (
            "host",
            Value::string(text(field(doc, "host"), 63).unwrap_or_default()),
        ),
        ("health", health(doc, platform).map_or(Null, Value::string)),
        ("observedAt", field(doc, "observedAt").clone()),
        ("ageSeconds", Float(rounded(age.max(0.0)))),
        ("models", models),
        ("modelsComplete", Bool(complete)),
        ("gpus", gpus),
        ("memory", if projected.truthy() { projected } else { Null }),
    ]))
}

// peer_feed.py: def normalize_platform(value)
pub fn normalize_platform(value: &Value) -> Option<&'static str> {
    platform_name(value)
}

// peer_feed.py: def _feed_failure(platform, host, reason, age=None)
pub fn feed_failure(platform: &str, host: &str, reason: &str, age: Option<f64>) -> Value {
    let source = Value::object(vec![
        ("id", Value::string(format!("{platform}:{host}-telemetry"))),
        ("label", Value::string(host)),
        ("host", Value::string(host)),
        ("platform", Value::string(platform)),
        ("state", Value::string("unavailable")),
        ("trust", Value::string("unverified")),
        ("reasonCode", Value::string(reason)),
        ("ageSeconds", age.map_or(Null, Float)),
        ("detail", Value::string(reason.replace('_', " "))),
    ]);
    Value::object(vec![("feed", Null), ("source", source)])
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
pub(super) fn mutable_field<'a>(row: &'a mut Value, key: &str) -> &'a mut Value {
    let Object(pairs) = row else {
        panic!("expected object")
    };
    &mut pairs
        .iter_mut()
        .find(|(name, _)| name == key)
        .expect("required field")
        .1
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
pub fn summarize_bytes(
    raw: &[u8],
    via: &str,
    now: f64,
    platform: Option<&str>,
    host: Option<&str>,
) -> Value {
    let reason = if raw.len() > MAX_FILE {
        "oversize"
    } else if let Ok(doc) = strict_json(raw) {
        return project_document(&doc, via, now, platform, host);
    } else {
        "non_json"
    };
    bad_report(platform, host, reason)
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
fn bad_report(platform: Option<&str>, host: Option<&str>, reason: &str) -> Value {
    let expected = platform
        .and_then(|p| normalize_platform(&Value::string(p)))
        .unwrap_or("unknown");
    feed_failure(
        expected,
        host.filter(|h| !h.is_empty()).unwrap_or(expected),
        reason,
        None,
    )
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
pub fn summarize_document(
    doc: &Value,
    via: &str,
    now: f64,
    platform: Option<&str>,
    host: Option<&str>,
) -> Value {
    if let Value::String(raw) = doc {
        return match raw.as_str() {
            Some(text) => summarize_bytes(text.as_bytes(), via, now, platform, host),
            None => bad_report(platform, host, "non_json"),
        };
    }
    project_document(doc, via, now, platform, host)
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
fn project_document(
    doc: &Value,
    via: &str,
    now: f64,
    platform: Option<&str>,
    host: Option<&str>,
) -> Value {
    let expected = platform.and_then(|p| normalize_platform(&Value::string(p)));
    let fallback = expected.unwrap_or("unknown");
    let identity = host.filter(|h| !h.is_empty()).unwrap_or(fallback);
    let raw_platform = field(doc, platform_key(doc));
    let actual = normalize_platform(raw_platform);
    let Some(actual) = actual.filter(|_| platform.is_none() || expected.is_some()) else {
        return feed_failure(fallback, identity, "schema_invalid", None);
    };
    if expected.is_some_and(|p| p != actual) {
        return feed_failure(fallback, identity, "host_key_mismatch", None);
    }
    let Some(reported) = string(field(doc, "host")).filter(|name| valid_host(name)) else {
        return feed_failure(actual, identity, "schema_invalid", None);
    };
    if host.is_some_and(|h| h != reported) {
        return feed_failure(actual, identity, "host_key_mismatch", None);
    }
    let stamp = field(doc, "observedAt");
    let Ok(age) = parse_iso(stamp).map(|observed| now - observed) else {
        return feed_failure(actual, reported, "schema_invalid", None);
    };
    if !age.is_finite() {
        return feed_failure(actual, reported, "schema_invalid", None);
    }
    if age < -PEER_FUTURE_SKEW {
        return feed_failure(actual, reported, "clock_skew", None);
    }
    if age > FRESH_SECONDS {
        let mut row = feed_failure(actual, reported, "stale", Some(rounded(age)));
        mutable_field(&mut row, "source").set("observedAt", stamp.clone());
        return row;
    }
    if health(doc, actual).is_none() {
        return feed_failure(actual, reported, "schema_invalid", None);
    }
    let Ok(mut feed) = summary(
        doc,
        via,
        now,
        string(raw_platform).expect("normalized platform"),
    ) else {
        return feed_failure(actual, reported, "schema_invalid", None);
    };
    if via == "share" && actual != "windows" {
        let mut row = feed_failure(actual, reported, "unverified", Some(rounded(age.max(0.0))));
        let source = mutable_field(&mut row, "source");
        source.set("via", Value::string(via));
        source.set("observedAt", stamp.clone());
        let label = if actual == "mac" { "Mac" } else { "Linux" };
        source.set(
            "detail",
            Value::string(format!(
                "{label} share hint; authenticated transport required"
            )),
        );
        return row;
    }
    let (trust, state, detail) = match via {
        "lan" | "ssh" => ("authenticated", "live", "Authenticated peer report"),
        "share" => ("share-reported", "recorded", "Unsigned report via share"),
        _ => ("unverified", "recorded", "Unverified report"),
    };
    feed.set("host", Value::string(reported));
    feed.set("platform", Value::string(actual));
    feed.set("trust", Value::string(trust));
    feed.set("reasonCode", Value::string("ok"));
    let hands_off = field(doc, "handsOff");
    if let Bool(flag) = hands_off.get("active").unwrap_or(hands_off) {
        feed.set("handsOff", Bool(*flag));
    }
    let source = Value::object(vec![
        (
            "id",
            Value::string(format!("{actual}:{reported}-telemetry")),
        ),
        ("label", Value::string(reported)),
        ("host", Value::string(reported)),
        ("platform", Value::string(actual)),
        ("state", Value::string(state)),
        ("trust", Value::string(trust)),
        ("reasonCode", Value::string("ok")),
        ("ageSeconds", field(&feed, "ageSeconds").clone()),
        ("detail", Value::string(detail)),
    ]);
    Value::object(vec![("feed", feed), ("source", source)])
}

#[derive(Default)]
struct PairedLabels {
    scope: Option<PathBuf>,
    labels: HashMap<String, (&'static str, String)>,
}

static PAIRED_LABELS: std::sync::LazyLock<Mutex<PairedLabels>> =
    std::sync::LazyLock::new(Mutex::default);

// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
fn valid_uuid(node: &str) -> bool {
    node.len() == 36
        && node.bytes().enumerate().all(|(index, b)| match index {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
pub fn paired_hosts(
    now: f64,
    state_dir: &Path,
    status: u16,
    listing: &Value,
) -> FeedResult<Vec<Value>> {
    if status != 200 {
        return Err(FeedError::unavailable("refused"));
    }
    let peers = match field(listing, "peers") {
        Array(peers) if peers.len() <= MAX_PEERS => peers,
        _ => return Err(FeedError::unavailable("schema_invalid")),
    };
    let mut cache = PAIRED_LABELS.lock().expect("paired labels");
    if cache.scope.as_deref() != Some(state_dir) {
        cache.labels.clear();
        cache.scope = Some(state_dir.to_owned());
    }
    let paired = peers.iter().filter(|p| field(p, "paired") == &Bool(true));
    let active: HashSet<_> = paired
        .clone()
        .filter_map(|p| string(field(p, "node")))
        .collect();
    cache
        .labels
        .retain(|node, _| active.contains(node.as_str()));
    let mut rows = Vec::new();
    for peer in paired {
        let Some(platform) = normalize_platform(field(peer, "host")) else {
            continue;
        };
        let Some(node) = string(field(peer, "node")).filter(|s| valid_uuid(s)) else {
            rows.push(feed_failure(platform, platform, "schema_invalid", None));
            continue;
        };
        let known = cache.labels.get(node);
        let mut host = known
            .filter(|(p, _)| *p == platform)
            .map_or(node, |(_, name)| name)
            .to_owned();
        let state = string(field(peer, "state"));
        let report = field(peer, "status");
        let mut row = if state == Some("connected") && report != &Null {
            let mut result = summarize_document(
                report,
                "lan",
                now,
                Some(platform),
                known.map(|(_, name)| name.as_str()),
            );
            if let Some(claimed) = string(field(field(&result, "feed"), "host")) {
                if known.is_some_and(|(p, _)| *p != platform) {
                    result = feed_failure(platform, &host, "host_key_mismatch", None);
                } else {
                    host = claimed.to_owned();
                    cache
                        .labels
                        .insert(node.to_owned(), (platform, host.clone()));
                }
            }
            result
        } else {
            let never = peer.get("lastHello") == Some(&Null) || state == Some("connecting");
            let reason = if never {
                "not_observed"
            } else {
                "not_connected"
            };
            feed_failure(platform, &host, reason, None)
        };
        let source = mutable_field(&mut row, "source");
        source.set("node", Value::string(node));
        source.set("host", Value::string(node));
        source.set("id", Value::string(format!("{platform}:{node}-telemetry")));
        if host == node {
            source.set("label", Value::string(node));
        } else {
            source.set("label", Value::string(format!("{host} (reported)")));
            source.set("reportedHost", Value::string(&host));
        }
        let feed = mutable_field(&mut row, "feed");
        if feed.truthy() {
            feed.set("node", Value::string(node));
            feed.set("host", Value::string(node));
            feed.set("reportedHost", Value::string(host));
        }
        rows.push(row);
    }
    Ok(rows)
}

// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
pub fn attach_diagnostic(
    target: &mut Value,
    observation: &Value,
    candidate_nodes: &[String],
) -> FeedResult<()> {
    let source = observation
        .get("source")
        .ok_or_else(|| FeedError::new("KeyError", "'source'"))?;
    let mut diagnostic = Object(Vec::new());
    for key in [
        "host",
        "platform",
        "reasonCode",
        "ageSeconds",
        "observedAt",
        "legacy",
    ] {
        if let Some(value) = source.get(key) {
            diagnostic.set(key, value.clone());
        }
    }
    diagnostic.set("correlation", Value::string("unverified"));
    diagnostic.set("trust", Value::string("share-reported"));
    diagnostic.set(
        "detail",
        Value::string("Uncorrelated share observation; not machine identity or health evidence"),
    );
    if !candidate_nodes.is_empty() {
        let mut nodes = candidate_nodes.to_vec();
        nodes.sort();
        diagnostic.set(
            "candidateNodes",
            Array(
                nodes
                    .into_iter()
                    .take(MAX_PEERS)
                    .map(Value::string)
                    .collect(),
            ),
        );
    }
    let feed = field(observation, "feed");
    if feed.truthy() {
        diagnostic.set("observedAt", field(feed, "observedAt").clone());
        diagnostic.set("reportedHealth", field(feed, "health").clone());
    }
    match target.get("source") {
        None => return Err(FeedError::new("KeyError", "'source'")),
        Some(Object(_)) => (),
        Some(value) => {
            return Err(FeedError::new(
                "AttributeError",
                format!(
                    "'{}' object has no attribute 'setdefault'",
                    crate::inference_stats::type_name(value)
                ),
            ))
        }
    }
    let target = mutable_field(target, "source");
    if !target.contains_key("diagnostics") {
        target.set("diagnostics", Array(Vec::new()));
    }
    let Array(diagnostics) = mutable_field(target, "diagnostics") else {
        return Err(FeedError::new("TypeError", "diagnostics must be a list"));
    };
    let previous: &[Value] = match source.get("diagnostics") {
        None => &[],
        Some(Array(rows)) => rows,
        Some(Value::String(s)) if s.is_empty() => &[],
        Some(text @ Value::String(_)) => std::slice::from_ref(text),
        Some(value) => return Err(presence::slice_error(value, MAX_FEED_DIAGNOSTICS)),
    };
    for item in std::iter::once(&diagnostic).chain(previous.iter().take(MAX_FEED_DIAGNOSTICS)) {
        if diagnostics.len() >= MAX_FEED_DIAGNOSTICS {
            target.set("diagnosticsTruncated", Bool(true));
            break;
        }
        diagnostics.push(match item {
            Value::String(s) if s.is_empty() => Object(Vec::new()),
            Value::String(_) => {
                return Err(FeedError::new(
                    "ValueError",
                    "dictionary update sequence element #0 has length 1; 2 is required",
                ))
            }
            _ => item.clone(),
        });
    }
    Ok(())
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn prefer_feed(previous: &Value, row: &Value) -> FeedResult<bool> {
    let new = field(row, "feed");
    let old = field(previous, "feed");
    Ok(new.truthy()
        && (!old.truthy()
            || (crate::fleet_state::equal(
                field(field(previous, "source"), "trust"),
                field(field(row, "source"), "trust"),
            ) && parse_iso(field(new, "observedAt"))? > parse_iso(field(old, "observedAt"))?)))
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn legacy(row: &Value) -> bool {
    field(field(row, "source"), "legacy") == &Bool(true)
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
pub fn merge_feeds(
    local_host: &str,
    peer: FeedResult<Vec<Value>>,
    share: FeedResult<Vec<Value>>,
) -> FeedResult<Vec<Value>> {
    let mut merged = BTreeMap::new();
    let mut failures = Vec::new();
    let mut paired: HashMap<String, Vec<String>> = HashMap::new();
    let mut unknown = Vec::new();
    for (reader, response) in [peer, share].into_iter().enumerate() {
        let rows = match response {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(failure_reason(&error).to_owned());
                continue;
            }
        };
        for mut row in rows {
            let source = row
                .get("source")
                .ok_or_else(|| FeedError::new("KeyError", "'source'"))?;
            let platform = string(field(source, "platform"))
                .ok_or_else(|| FeedError::new("KeyError", "'platform'"))?;
            let host = string(field(source, "host"))
                .ok_or_else(|| FeedError::new("KeyError", "'host'"))?;
            if platform == "mac" && host == local_host {
                continue;
            }
            let node = string(field(source, "node")).filter(|s| reader == 0 && !s.is_empty());
            let key = (platform.to_owned(), node.unwrap_or(host).to_owned());
            if let Some(id) = node {
                paired
                    .entry(platform.to_owned())
                    .or_default()
                    .push(id.to_owned());
            }
            if reader == 1 {
                if let Some(nodes) = paired.get(platform) {
                    for candidate in nodes {
                        let target = merged
                            .get_mut(&(platform.to_owned(), candidate.clone()))
                            .expect("paired host");
                        attach_diagnostic(target, &row, nodes)?;
                    }
                    continue;
                }
                if let Some(previous) = merged.get_mut(&key) {
                    if string(field(field(previous, "source"), "reasonCode"))
                        == Some("host_key_mismatch")
                    {
                        attach_diagnostic(previous, &row, &[])?;
                        continue;
                    }
                    if platform == "linux" {
                        continue;
                    }
                } else if platform == "linux" {
                    if let Some(reason) = failures.first() {
                        row = feed_failure("linux", host, reason, None);
                    }
                }
            }
            if let Some(previous) = merged.get(&key) {
                if !prefer_feed(previous, &row)? {
                    continue;
                }
            } else if key.0 == "unknown" {
                unknown.push(key.clone());
            }
            merged.insert(key, row);
        }
    }
    let mut modern = merged
        .iter()
        .filter(|((p, _), row)| p == "windows" && !legacy(row))
        .peekable();
    if modern.peek().is_some() {
        let seen = modern.any(|(_, row)| field(row, "feed").truthy());
        merged.retain(|(platform, _), row| {
            !(platform == "windows" && legacy(row) && (seen || !field(row, "feed").truthy()))
        });
    }
    if !merged.keys().any(|(p, _)| p == "windows") {
        let unattributed = unknown
            .iter()
            .map(|k| &merged[k])
            .find(|row| field(row, "feed") == &Null)
            .and_then(|row| string(field(field(row, "source"), "reasonCode")));
        let reason = unattributed
            .or_else(|| failures.last().map(String::as_str))
            .unwrap_or("not_configured");
        let mut missing = feed_failure("windows", "windows", reason, None);
        if unattributed.is_some() {
            let detail = format!(
                "Peer document could not be attributed: {}",
                reason.replace('_', " ")
            );
            mutable_field(&mut missing, "source").set("detail", Value::string(detail));
        }
        merged.insert(("windows".to_owned(), "windows".to_owned()), missing);
    }
    Ok(merged.into_values().collect())
}
