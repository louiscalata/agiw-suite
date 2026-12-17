use super::*;
use crate::py_int::PyInt;
use std::cmp::Ordering;

// auto_unload.py: def _valid_journal_row(row: Any) -> bool
pub(super) fn timestamp_order(attempt: &Value, ts: &Value) -> Ordering {
    let left = number(attempt).expect("finite attemptTs");
    let right = number(ts).expect("finite ts");
    if left != right || left.abs() < 9_007_199_254_740_992.0 {
        return left.partial_cmp(&right).expect("finite timestamps");
    }
    let exact = |value: &Value| match value {
        Value::Integer(s) => PyInt::from_digits(s.starts_with('-'), s.trim_start_matches('-')),
        Value::Float(f) => PyInt::from_f64(*f),
        _ => unreachable!(),
    };
    exact(attempt).cmp(&exact(ts))
}

// auto_unload.py: def _valid_journal_row(row: Any) -> bool
pub fn valid_journal_row(row: &Value) -> Result<bool, Error> {
    let Value::Object(pairs) = row else {
        return Ok(false);
    };
    if pairs.len() != JOURNAL_KEYS.len() || !JOURNAL_KEYS.iter().all(|key| row.contains_key(key)) {
        return Ok(false);
    }
    let ts = field(row, "ts");
    let attempt = field(row, "attemptTs");
    if !finite_number(ts)
        || !finite_number(attempt)
        || timestamp_order(attempt, ts).is_gt()
        || model_id(field(row, "model")).is_none()
        || model_id(field(row, "instanceId")).is_none()
        || !nonnegative(field(row, "idleSeconds"))
    {
        return Ok(false);
    }
    let reason = field(row, "reason");
    hashable(reason)?;
    if !string(reason).is_some_and(|s| REASONS.contains(&s)) {
        return Ok(false);
    }
    let level = field(row, "memoryLevel");
    hashable(level)?;
    if !string(level).is_some_and(|s| MEMORY_LEVELS.contains(&s)) {
        return Ok(false);
    }
    let result = field(row, "result");
    hashable(result)?;
    Ok(
        string(result)
            .is_some_and(|s| ATTEMPT_RESULTS.contains(&s) || OUTCOME_RESULTS.contains(&s))
            && matches!(field(row, "message"), Value::Null | Value::String(_))
            && matches!(field(row, "operationId"), Value::Null | Value::String(_)),
    )
}

// auto_unload.py: def _names_embedding(value: Any) -> bool
pub fn names_embedding(value: &Value) -> bool {
    string(value).is_some_and(|name| casefold(name).contains("embed"))
}

// auto_unload.py: def _source_live(snapshot: dict, source_id: str) -> bool
pub fn source_live(snapshot: &Value, source_id: impl Into<json::PyStr>) -> Result<bool, Error> {
    let source_id = Value::string(source_id);
    if !matches!(snapshot, Value::Object(_)) {
        return Err(Error::attribute(snapshot));
    }
    Ok(array(field(snapshot, "sources")).is_some_and(|sources| {
        sources.iter().any(|source| {
            field(source, "id") == &source_id && string(field(source, "state")) == Some("live")
        })
    }))
}

// auto_unload.py: def _memory_level(snapshot: Any, wall: float) -> str
pub fn memory_level(snapshot: &Value, wall: f64) -> Result<&'static str, Error> {
    let Some(sampled) = number(field(snapshot, "sampledAt")) else {
        return Ok("unknown");
    };
    if !(-FUTURE_TOLERANCE_SECONDS..=FRESH_SECONDS).contains(&(wall - sampled))
        || !source_live(snapshot, "mem-guard")?
    {
        return Ok("unknown");
    }
    let level = field(field(snapshot, "memory"), "level");
    hashable(level)?;
    Ok(MEMORY_LEVELS
        .iter()
        .copied()
        .find(|s| Some(*s) == string(level))
        .unwrap_or("unknown"))
}

// auto_unload.py: def feed_problem(snapshot: Any, wall: float) -> Optional[str]
pub fn feed_problem(snapshot: &Value, wall: f64) -> Option<&'static str> {
    if !matches!(snapshot, Value::Object(_)) {
        return Some("no snapshot yet");
    }
    let Some(sampled) = number(field(snapshot, "sampledAt")) else {
        return Some("snapshot has no valid sample time");
    };
    let age = wall - sampled;
    if !age.is_nan() && !(-FUTURE_TOLERANCE_SECONDS..=FRESH_SECONDS).contains(&age) {
        return Some("model feed is stale");
    }
    if !source_live(snapshot, "lms-ps").expect("snapshot is a dict") {
        return Some("LM Studio activity (lms ps) is not live");
    }
    if !source_live(snapshot, "lmstudio-api").expect("snapshot is a dict") {
        return Some("LM Studio inventory is not live");
    }
    if array(field(snapshot, "models")).is_none() {
        return Some("model inventory is unavailable");
    }
    None
}

// auto_unload.py: def router_problem(pipeline: Any, mode: Any) -> Optional[str]
pub fn router_problem(pipeline: &Value, mode: &Value) -> Result<Option<String>, Error> {
    let blocked = |message: &str| Ok(Some(message.to_owned()));
    if !matches!(pipeline, Value::Object(_)) {
        return blocked("router state is unavailable");
    }
    if field(pipeline, "pendingMarkerObserved") != &Value::Bool(false) {
        return blocked("a Nisi call is in flight or its pending marker is present");
    }
    if field(pipeline, "pendingMarkerUnreadable") != &Value::Bool(false) {
        return blocked("the Nisi pending marker is unreadable");
    }
    if field(pipeline, "recoveryRequired") != &Value::Bool(false) {
        return blocked("router recovery is required");
    }
    let status = field(pipeline, "status");
    hashable(status)?;
    match string(status) {
        Some("stale") => return blocked(UNRESOLVED_ROUTE),
        Some("idle") => {}
        _ => {
            let name = clip(status, 32).map_or_else(
                || "unknown".to_owned(),
                |s| crate::python_str::fs_text(&s, None),
            );
            return Ok(Some(format!("router status is {name}")));
        }
    }
    let Some(runs) = array(field(pipeline, "pipelines")) else {
        return blocked("router run list is unreadable");
    };
    if runs.iter().any(|run| {
        field(run, "live") != &Value::Bool(false)
            || matches!(string(field(run, "status")), Some("running" | "queued"))
    }) {
        return blocked("a router run is listed live");
    }
    if !matches!(mode, Value::Object(_)) {
        return blocked("Online Code Mode state is unavailable");
    }
    let active = field(mode, "active");
    if active == &Value::Bool(true) || string(field(mode, "state")) == Some("processing") {
        return blocked("an Online Code Mode route is processing");
    }
    if active != &Value::Bool(false) {
        return blocked("Online Code Mode activity is unknown");
    }
    let counts = field(mode, "runCounts");
    let values = ["running", "queued", "unresolved"].map(|key| field(counts, key));
    if !values.into_iter().all(nonnegative) {
        return blocked("Online Code Mode run counts are unavailable");
    }
    let [running, queued, unresolved] = values;
    if running.truthy() || queued.truthy() {
        return blocked("Online Code Mode has running or queued routes");
    }
    if unresolved.truthy() {
        return blocked(UNRESOLVED_ROUTE);
    }
    Ok(None)
}

// auto_unload.py: def route_problem(snapshot: dict) -> Optional[str]
pub fn route_problem(snapshot: &Value) -> Result<Option<String>, Error> {
    if !matches!(snapshot, Value::Object(_)) {
        return Err(Error::attribute(snapshot));
    }
    let problem = router_problem(
        field(snapshot, "pipeline"),
        field(snapshot, "onlineCodeMode"),
    )?;
    if problem.is_some() {
        return Ok(problem);
    }
    let blocked = |message: &str| Ok(Some(message.to_owned()));
    let Some(runs) = array(field(field(snapshot, "activity"), "runs")) else {
        return blocked("route activity is unavailable");
    };
    for run in runs {
        if !matches!(run, Value::Object(_)) {
            return blocked("route activity is unreadable");
        }
        if matches!(string(field(run, "activity")), Some("running" | "queued")) {
            return blocked("a route in the activity feed is running or queued");
        }
    }
    let Some(components) = array(field(snapshot, "components")) else {
        return blocked("route components are unavailable");
    };
    if components.iter().any(|component| {
        string(field(component, "id")) == Some("nisi")
            && string(field(component, "state")) == Some("in-use")
    }) {
        return blocked("Nisi reports a call in use");
    }
    Ok(None)
}

// auto_unload.py: def resident_route_pair(rows: Any) -> Optional[tuple[str, str]]
pub fn resident_route_pair(rows: &Value) -> Option<(String, String)> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for row in array(rows)? {
        if !matches!(row, Value::Object(_)) {
            return None;
        }
        if string(field(row, "source")) != Some("lms-ps") {
            continue;
        }
        if string(field(row, "host")) != Some("mac") || field(row, "loaded") != &Value::Bool(true) {
            return None;
        }
        let id = model_id(field(row, "id"))?;
        let key = model_id(field(row, "modelKey"))?;
        if !seen.insert(id) {
            return None;
        }
        match string(field(field(row, "metadata"), "type"))? {
            "llm" if id == key => ids.push(id),
            "embedding" => {}
            _ => return None,
        }
    }
    if ids.len() < 2 {
        return None;
    }
    ids.sort_unstable();
    let author = if ids.contains(&ROUTE_DEFAULT_AUTHOR) {
        ROUTE_DEFAULT_AUTHOR
    } else {
        ids[0]
    };
    let reviewer = ids.into_iter().find(|id| *id != author)?;
    Some((author.to_owned(), reviewer.to_owned()))
}
