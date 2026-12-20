use crate::json::Value;
use crate::telemetry_records::finite;
use crate::telemetry_windows_probe::{ProbeObserved, ProbeSignal};

const WINDOWS_WORKER_MAX_AGE: f64 = 60.0;
const WINDOWS_WORKER_POLL_SECONDS: f64 = 10.0;
const WINDOWS_WORKER_FAILURE_BACKOFF_SECONDS: f64 = 60.0;
const WINDOWS_LANES_MALFORMED: &str = "malformed lane detail";

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
pub enum RefreshOutcome {
    Observed(Option<ProbeObserved>),
    Signal(ProbeSignal),
    Busy,
    Failed,
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub struct PollDecision {
    pub start_probe: bool,
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn cache_set(cache: &mut Value, key: &str, value: Value) {
    if matches!(cache, Value::Object(_)) {
        cache.set(key, value);
    }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Float(number) => Some(*number),
        Value::Integer(lexeme) => lexeme.parse::<i128>().ok().map(|number| number as f64),
        _ => None,
    }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn is_true(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn stuck_count(value: Option<&Value>) -> Option<i128> {
    let Value::Integer(lexeme) = value? else {
        return None;
    };
    let number = lexeme.parse::<i128>().ok()?;
    if (0..=10000).contains(&number) {
        Some(number)
    } else {
        None
    }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn copy_object_rows(value: &Value) -> Value {
    let Value::Object(pairs) = value else {
        return Value::Null;
    };
    let mut out = Value::Object(Vec::new());
    for (name, row) in pairs {
        let copied = match row {
            Value::Object(inner) => Value::Object(inner.clone()),
            other => other.clone(),
        };
        out.set(name.clone(), copied);
    }
    out
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn copy_row_list(value: &Value) -> Value {
    let Value::Array(rows) = value else {
        return Value::Null;
    };
    Value::Array(
        rows.iter()
            .map(|row| match row {
                Value::Object(inner) => Value::Object(inner.clone()),
                other => other.clone(),
            })
            .collect(),
    )
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub fn worker_cache() -> Value {
    Value::object(vec![
        ("checkedMonotonic", Value::Float(f64::NEG_INFINITY)),
        ("heartbeatUnix", Value::Null),
        ("modelsAdvertised", Value::Array(Vec::new())),
        ("modelCount", Value::integer(0)),
        ("probeRunning", Value::Bool(false)),
        ("probeError", Value::Bool(false)),
        ("probePaused", Value::Bool(false)),
        ("probeBusy", Value::Bool(false)),
        ("retryAfterMonotonic", Value::Float(0.0)),
    ])
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
pub fn windows_worker_refresh(
    cache: &mut Value,
    outcome: RefreshOutcome,
    monotonic: f64,
    wall: f64,
) {
    apply_probe_result(cache, outcome, || monotonic, || wall);
    cache_set(cache, "probeRunning", Value::Bool(false));
}

// telemetry.py: def _windows_worker_refresh(cache)
pub(crate) fn apply_probe_result(
    cache: &mut Value,
    outcome: RefreshOutcome,
    monotonic: impl FnOnce() -> f64,
    wall: impl FnOnce() -> f64,
) {
    match outcome {
        RefreshOutcome::Observed(observed) => {
            let missing = observed.is_none();
            cache_set(cache, "probeError", Value::Bool(missing));
            cache_set(cache, "probePaused", Value::Bool(false));
            cache_set(cache, "probeBusy", Value::Bool(false));
            cache_set(cache, "stuckReaders", Value::integer(0));
            cache_set(
                cache,
                "retryAfterMonotonic",
                Value::Float(if missing {
                    monotonic() + WINDOWS_WORKER_FAILURE_BACKOFF_SECONDS
                } else {
                    0.0
                }),
            );
            if let Some(observed) = observed {
                cache_set(
                    cache,
                    "heartbeatUnix",
                    Value::Float(observed.heartbeat_unix),
                );
                cache_set(
                    cache,
                    "modelsAdvertised",
                    Value::Array(
                        observed
                            .models_advertised
                            .into_iter()
                            .map(Value::string)
                            .collect(),
                    ),
                );
                cache_set(
                    cache,
                    "modelCount",
                    Value::integer(observed.model_count as i128),
                );
                cache_set(cache, "lanes", observed.lanes.unwrap_or(Value::Null));
                cache_set(cache, "hardware", observed.hardware);
                cache_set(cache, "workerCondition", Value::Null);
            }
        }
        RefreshOutcome::Signal(ProbeSignal::Condition {
            kind,
            age,
            lanes,
            hardware,
        }) => {
            cache_set(cache, "probeError", Value::Bool(false));
            cache_set(cache, "probePaused", Value::Bool(false));
            cache_set(cache, "probeBusy", Value::Bool(false));
            cache_set(cache, "stuckReaders", Value::integer(0));
            cache_set(cache, "retryAfterMonotonic", Value::Float(0.0));
            cache_set(cache, "heartbeatUnix", Value::Float(wall() - age));
            cache_set(cache, "modelsAdvertised", Value::Array(Vec::new()));
            cache_set(cache, "modelCount", Value::integer(0));
            cache_set(cache, "workerCondition", Value::string(kind));
            cache_set(cache, "lanes", lanes.unwrap_or(Value::Null));
            cache_set(cache, "hardware", hardware);
        }
        RefreshOutcome::Signal(ProbeSignal::Paused(reason)) => {
            cache_set(cache, "probeError", Value::Bool(false));
            cache_set(cache, "probePaused", Value::Bool(true));
            cache_set(cache, "probeBusy", Value::Bool(false));
            cache_set(
                cache,
                "stuckReaders",
                reason
                    .map(|count| Value::integer(count as i128))
                    .unwrap_or(Value::Null),
            );
        }
        RefreshOutcome::Busy => {
            cache_set(cache, "probeBusy", Value::Bool(true));
        }
        RefreshOutcome::Signal(ProbeSignal::Unexpected) | RefreshOutcome::Failed => {
            cache_set(cache, "probeError", Value::Bool(true));
            cache_set(cache, "probePaused", Value::Bool(false));
            cache_set(cache, "probeBusy", Value::Bool(false));
            cache_set(
                cache,
                "retryAfterMonotonic",
                Value::Float(monotonic() + WINDOWS_WORKER_FAILURE_BACKOFF_SECONDS),
            );
        }
    }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub fn windows_worker_poll(
    cache: &mut Value,
    cancel: bool,
    hold: bool,
    monotonic: f64,
) -> PollDecision {
    let running = cache.get("probeRunning").is_some_and(Value::truthy);
    let due = cache
        .get("checkedMonotonic")
        .and_then(as_f64)
        .is_some_and(|checked| monotonic - checked >= WINDOWS_WORKER_POLL_SECONDS);
    let retry_clear = match cache.get("retryAfterMonotonic") {
        Some(value) => as_f64(value).is_some_and(|retry| monotonic >= retry),
        None => monotonic >= 0.0,
    };
    let start_probe = !cancel && !hold && !running && due && retry_clear;
    if start_probe {
        cache_set(cache, "checkedMonotonic", Value::Float(monotonic));
        cache_set(cache, "probeRunning", Value::Bool(true));
    }
    PollDecision { start_probe }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub fn windows_worker_start_failed(cache: &mut Value) {
    cache_set(cache, "probeRunning", Value::Bool(false));
    cache_set(cache, "probeError", Value::Bool(true));
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
pub fn windows_worker_projection(cache: &Value, hold: bool, now: f64) -> (Value, Value) {
    let absent = Value::Null;
    let heartbeat = cache.get("heartbeatUnix").unwrap_or(&absent);
    let age = if finite(heartbeat) {
        match heartbeat {
            Value::Float(number) if *number <= now => Some(now - *number),
            Value::Integer(lexeme) => lexeme.parse::<i128>().ok().and_then(|number| {
                let number = number as f64;
                if number <= now {
                    Some(now - number)
                } else {
                    None
                }
            }),
            _ => None,
        }
    } else {
        None
    };
    let available = age.is_some_and(|age| age <= WINDOWS_WORKER_MAX_AGE);
    let probe_error = is_true(cache.get("probeError"));
    let probe_paused = is_true(cache.get("probePaused"));
    let probe_busy = is_true(cache.get("probeBusy")) || hold;
    let stuck = stuck_count(cache.get("stuckReaders"));
    let hint = if probe_paused && stuck.is_some_and(|count| count != 0) {
        let count = stuck.unwrap_or(0);
        format!(
            "; {count} stuck SharedChami reader{}: open Model Tuning Tool > Check and repair inference > Run check to recover the share",
            if count != 1 { "s" } else { "" }
        )
    } else {
        String::new()
    };
    let mut detail = if available {
        let mut text = String::from(
            "Recent registered Windows worker heartbeat; inventory only, inference unknown",
        );
        if probe_paused {
            text.push_str(
                "; current refresh paused because a SharedChami reader is uninterruptible or cannot be ruled out",
            );
            text.push_str(&hint);
        } else if probe_busy {
            text.push_str(
                "; current heartbeat refresh deferred while another monitor owner check is reading SharedChami",
            );
        } else if probe_error {
            text.push_str("; current heartbeat probe inconclusive");
        }
        text
    } else if probe_paused {
        let mut text = String::from(
            "Passive queue reads paused because a SharedChami reader is uninterruptible or cannot be ruled out",
        );
        text.push_str(&hint);
        text.push_str("; heartbeat availability unknown");
        text
    } else if probe_busy {
        String::from(
            "Heartbeat check deferred while another monitor owner check is reading SharedChami; heartbeat availability unknown",
        )
    } else if probe_error {
        String::from("Windows worker probe inconclusive; heartbeat availability unknown")
    } else if cache.get("probeRunning").is_some_and(Value::truthy) {
        String::from("Checking registered Windows worker heartbeat; availability unknown")
    } else {
        String::from("Windows worker heartbeat not yet verified")
    };
    let condition = if available {
        cache.get("workerCondition").and_then(Value::as_str)
    } else {
        None
    };
    if condition == Some("degraded") {
        detail = String::from(
            "Windows worker heartbeat is fresh, but no model lane answers (worker reports degraded); check the PC worker's configured lanes and start their model servers",
        );
    } else if condition == Some("stopped") {
        detail = String::from("Windows worker reports it has stopped; start the worker on the PC");
    }
    let state = match condition {
        Some("degraded") => "degraded",
        Some("stopped") => "stopped",
        _ if available => "advertised",
        _ => "unknown",
    };
    let hardware = if available {
        match cache.get("hardware") {
            Some(value @ Value::Object(_)) => Some(value),
            _ => None,
        }
    } else {
        None
    };
    let models = if available {
        match cache.get("modelsAdvertised") {
            Some(Value::Array(items)) => Value::Array(items.clone()),
            _ => Value::Array(Vec::new()),
        }
    } else {
        Value::Array(Vec::new())
    };
    let model_count = if available {
        cache.get("modelCount").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let lanes_raw = cache.get("lanes");
    let lanes = if available && lanes_raw.is_some_and(Value::truthy) {
        copy_object_rows(lanes_raw.unwrap_or(&absent))
    } else {
        Value::Null
    };
    let lanes_error = if available && lanes_raw == Some(&Value::Object(Vec::new())) {
        Value::string(WINDOWS_LANES_MALFORMED)
    } else {
        Value::Null
    };
    let gpus = match hardware {
        Some(hardware) if hardware.get("gpus").is_some_and(Value::truthy) => {
            let rows = copy_row_list(hardware.get("gpus").unwrap_or(&absent));
            if matches!(rows, Value::Array(_)) {
                rows
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    };
    let worker_version = hardware
        .and_then(|hardware| hardware.get("workerVersion"))
        .cloned()
        .unwrap_or(Value::Null);
    let worker = Value::object(vec![
        ("state", Value::string(state)),
        ("ageSeconds", age.map(Value::Float).unwrap_or(Value::Null)),
        ("modelsAdvertised", models),
        ("modelCount", model_count),
        ("detail", Value::string(detail.clone())),
        (
            "stuckReaders",
            if probe_paused {
                stuck.map(Value::integer).unwrap_or(Value::Null)
            } else {
                Value::integer(0)
            },
        ),
        ("lanes", lanes),
        ("lanesError", lanes_error),
        ("workerVersion", worker_version),
        ("gpus", gpus),
    ]);
    let source_state = if probe_paused || probe_error || state == "degraded" || state == "stopped" {
        "error"
    } else if available {
        "recorded"
    } else {
        "unavailable"
    };
    let source = Value::object(vec![
        ("id", Value::string("windows-worker")),
        ("label", Value::string("Windows worker")),
        ("state", Value::string(source_state)),
        ("ageSeconds", age.map(Value::Float).unwrap_or(Value::Null)),
        ("detail", Value::string(detail)),
    ]);
    (worker, source)
}
