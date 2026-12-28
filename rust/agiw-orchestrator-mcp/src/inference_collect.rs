mod transport;
pub use transport::*;

use crate::eci_fast_check::values::{get as field, int};
use crate::inference_stats::{
    self as stats, record, records, required, type_name, StatsError, MAP_SCHEMA,
};
use crate::json::{self, PyStr, Value};
use crate::machine_state::{finite_number, observed_timestamp, utc_iso, utc_parts};
use crate::mem_guard_common::{number, py_unicode};
use crate::py_int::PyInt;
use crate::python_str::{float_from_str, isspace, repr};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use Value::{Array, Bool, Float, Integer, Null, Object, String as Text};

const COUNTERS: [&str; 4] = [
    "prompt_tokens_total",
    "tokens_predicted_total",
    "prompt_seconds_total",
    "tokens_predicted_seconds_total",
];
const GAUGES: [&str; 3] = ["requests_deferred", "requests_processing", "n_busy_slots"];
const STUDIO: &str = "127.0.0.1:1234";
pub const PC_LANES: &[Value] = &[];
pub type Outcome<T> = Result<T, ProbeError>;

impl From<StatsError> for ProbeError {
    // inference_collect.py: def _blank(node_id, machine, role, label, observed, *, health, reason, endpoint=None, **extra)
    fn from(error: StatsError) -> Self {
        let code = error.code();
        let message = match error {
            StatsError::ValueError(s)
            | StatsError::TypeError(s)
            | StatsError::AttributeError(s) => s.into(),
            StatsError::KeyError(key) => repr(key).into(),
            StatsError::UnexpectedKeyword(msg) => msg,
            StatsError::OverflowError => "int too large to convert to float".into(),
        };
        Self { code, message }
    }
}

// inference_collect.py: def _snapshot_lmstudio(snapshot)
fn text(value: &Value) -> Option<&str> {
    value.as_str()
}

// inference_collect.py: def collector_diagnostic(stage, error, *, now=None, last_success=None)
fn wall_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |t| t.as_secs_f64())
}

// inference_collect.py: def collector_diagnostic(stage, error, *, now=None, last_success=None)
pub fn collector_diagnostic(
    stage: &Value,
    error: &ProbeError,
    now: &Value,
    last_success: &Value,
    clock: fn() -> f64,
) -> Value {
    let stage = text(stage)
        .filter(|s| {
            s.len() <= 48
                && s.starts_with(|c: char| c.is_ascii_lowercase())
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
        .unwrap_or("collector");
    let code = match error.code {
        "TIMEOUTERROR" => "timeout",
        "PERMISSIONERROR" => "permission_denied",
        "OSERROR"
        | "FILENOTFOUNDERROR"
        | "CONNECTIONERROR"
        | "CONNECTIONREFUSEDERROR"
        | "ISADIRECTORYERROR"
        | "NOTADIRECTORYERROR"
        | "BROKENPIPEERROR"
        | "CONNECTIONRESETERROR"
        | "CONNECTIONABORTEDERROR"
        | "FILEEXISTSERROR"
        | "BLOCKINGIOERROR"
        | "CHILDPROCESSERROR"
        | "INTERRUPTEDERROR"
        | "PROCESSLOOKUPERROR" => "io_error",
        "KEYERROR" => "missing_field",
        "VALUEERROR" | "JSONDECODEERROR" | "UNICODEDECODEERROR" | "UNICODEENCODEERROR" => {
            "invalid_value"
        }
        "TYPEERROR" => "invalid_type",
        _ => "collector_failed",
    };
    Value::object(vec![
        ("stage", Value::string(stage)),
        ("code", Value::string(code)),
        (
            "failedAt",
            if finite_number(now) {
                now.clone()
            } else {
                Float(clock())
            },
        ),
        (
            "lastSuccessfulSampleAt",
            if finite_number(last_success) {
                last_success.clone()
            } else {
                Null
            },
        ),
    ])
}

#[derive(Default)]
pub struct RateMemory {
    previous: Mutex<HashMap<PyStr, Value>>,
}

impl RateMemory {
    // inference_collect.py: def __init__(self)
    pub fn new() -> Self {
        Self::default()
    }

    // inference_collect.py: def update(self, key, counters, now)
    pub fn update(&self, key: impl Into<PyStr>, counters: &Value, now: f64) -> (Value, Value) {
        let mut sample = counters.clone();
        if !sample.contains_key("at") {
            sample.set("at", Float(now));
        }
        let previous = self
            .previous
            .lock()
            .expect("rates")
            .insert(key.into(), sample);
        let Some(previous) = previous else {
            return (Null, Null);
        };
        let elapsed = now - number(previous.get("at")).expect("timestamp");
        if !elapsed.is_finite() || elapsed < 0.5 {
            return (Null, Null);
        }
        (
            speed(&previous, counters, elapsed, COUNTERS[0], COUNTERS[2]),
            speed(&previous, counters, elapsed, COUNTERS[1], COUNTERS[3]),
        )
    }
}

// inference_collect.py: def _speed(prev, counters, elapsed, tokens, seconds)
pub fn speed(prev: &Value, counters: &Value, elapsed: f64, tokens: &str, seconds: &str) -> Value {
    let delta = |name| {
        let (after, before) = (counters.get(name)?, prev.get(name)?);
        if matches!((after, before), (Integer(_), Integer(_))) {
            return int(after).sub(&int(before)).lexeme().parse::<f64>().ok();
        }
        Some(number(Some(after))? - number(Some(before))?)
    };
    let Some(count) = delta(tokens) else {
        return Null;
    };
    let spent = delta(seconds).filter(|s| *s >= 0.01).unwrap_or(elapsed);
    let rate = count / spent;
    if count >= 0.0 && rate.is_finite() && rate >= 0.0 {
        Float(rate)
    } else {
        Null
    }
}

// inference_collect.py: def _whole(value)
pub fn whole(value: &Value) -> Value {
    match value {
        Integer(n) if !n.starts_with('-') => value.clone(),
        Float(n) if *n >= 0.0 && n.fract() == 0.0 => Integer(PyInt::from_f64(*n).lexeme()),
        _ => Null,
    }
}

// inference_collect.py: def _ms(elapsed)
pub fn ms(elapsed: &Value) -> Value {
    match number(Some(elapsed)) {
        Some(n) if n.is_finite() && n >= 0.0 => {
            Float(format!("{n:.1}").parse().expect("rounded milliseconds"))
        }
        _ => Null,
    }
}

// inference_collect.py: def _iso(when: float) -> str
pub fn iso(when: &Value) -> Outcome<Value> {
    utc_iso(when).map(Value::string).map_err(|code| ProbeError {
        code,
        message: match code {
            "TYPEERROR" => format!(
                "'{}' object cannot be interpreted as an integer",
                type_name(when)
            ),
            "VALUEERROR" if matches!(when, Float(n) if n.is_nan()) => {
                "Invalid value NaN (not a number)".into()
            }
            "VALUEERROR" => format!(
                "year {} is out of range",
                utc_parts(when).expect("date").0.year
            ),
            "OVERFLOWERROR" => "timestamp out of range for platform time_t".into(),
            "OSERROR" => {
                let errno = if cfg!(target_os = "macos") { 84 } else { 75 };
                format!("[Errno {errno}] {}", agiw_posix_sys::strerror(errno))
            }
            _ => panic!("unexpected timestamp refusal"),
        }
        .into(),
    })
}

pub type Reply = (Value, Value, Value);
pub type Fetch<'a, S = str> = dyn Fn(&S) -> Outcome<Reply> + Sync + 'a;
pub type TimedFetch<'a, S = str> = dyn Fn(&S, f64) -> Outcome<Reply> + Sync + 'a;

// inference_collect.py: def _request(fetch, url)
pub fn request(fetch: &Fetch<'_, PyStr>, url: &PyStr) -> Outcome<Result<Reply, PyStr>> {
    match fetch(url) {
        Ok(reply @ (Integer(_), Text(_), _)) => Ok(Ok(reply)),
        Ok(_) => Ok(Err("unavailable".into())),
        Err(e) if e.code == "PROBEERROR" => Ok(Err(e.message)),
        Err(e) => Err(e),
    }
}

// inference_collect.py: def parse_metrics(text)
pub fn parse_metrics(input: impl Into<PyStr>) -> Value {
    let mut found = Object(vec![]);
    let space = |point: &u32| char::from_u32(*point).is_some_and(isspace);
    for line in input.into().splitlines() {
        let mut codes = line.codepoints().peekable();
        let mut name = String::new();
        while let Some(c) = codes.next_if(|&c| {
            char::from_u32(c).is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_'))
        }) {
            name.push(c as u8 as char);
        }
        let name = name
            .strip_prefix("llamacpp:")
            .or_else(|| name.strip_prefix("llamacpp_"))
            .unwrap_or(&name);
        if !COUNTERS.contains(&name) && !GAUGES.contains(&name) {
            continue;
        }
        if codes.next_if_eq(&u32::from('{')).is_some() {
            codes.find(|&c| c == u32::from('}'));
        }
        if codes.next_if(space).is_none() {
            continue;
        }
        let token: PyStr = codes.skip_while(space).take_while(|c| !space(c)).collect();
        if let Some(value) = token
            .as_str()
            .and_then(float_from_str)
            .filter(|f| f.is_finite() && *f >= 0.0)
        {
            found.set(name, Float(value));
        }
    }
    found
}

// inference_collect.py: def parse_slots(text)
fn decoded(input: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    match json::decode(input, json::LOADS) {
        Ok(v) => Ok(v),
        Err("JSONDECODEERROR") => Ok(Null),
        Err(code @ ("VALUEERROR" | "RECURSIONERROR")) => Err(ProbeError {
            code,
            message: json::loads_with_message(input)
                .expect_err("decode failed")
                .into(),
        }),
        Err(_) => panic!("unexpected JSON refusal"),
    }
}

// inference_collect.py: def parse_slots(text)
pub fn parse_slots(input: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    let Array(data) = &decoded(input)? else {
        return Ok(Null);
    };
    let slots: Vec<_> = data.iter().filter(|v| matches!(v, Object(_))).collect();
    if slots.is_empty() {
        return Ok(Null);
    }
    let busy = slots
        .iter()
        .filter(|slot| field(slot, "is_processing") == &Bool(true))
        .count();
    let max = |name| {
        slots
            .iter()
            .filter_map(|slot| match &mut whole(field(slot, name)) {
                Integer(n) => Some(std::mem::take(n)),
                _ => None,
            })
            .max_by(|a, b| (a.len(), a).cmp(&(b.len(), b)))
            .map_or(Null, Integer)
    };
    Ok(Value::object(vec![
        ("busy", Value::integer(busy as i128)),
        ("total", Value::integer(slots.len() as i128)),
        ("limit", max("n_ctx")),
        ("used", max("n_past")),
    ]))
}

// inference_collect.py: def parse_props(text)
pub fn parse_props(input: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    let data = decoded(input)?;
    if !matches!(data, Object(_)) {
        return Ok(Null);
    }
    let model = ["model_alias", "model", "model_path"]
        .into_iter()
        .filter_map(|key| field(&data, key).as_pystr().map(PyStr::strip))
        .find(|s| !s.is_empty());
    let ctx = whole(field(field(&data, "default_generation_settings"), "n_ctx"));
    Ok(Value::object(vec![
        ("model", model.map_or(Null, Value::string)),
        ("context", ctx),
    ]))
}

// inference_collect.py: def _loopback_upstream(item)
pub fn loopback_upstream(item: &Value) -> Value {
    for source in [item, field(item, "meta")] {
        for key in ["upstream", "upstream_url", "url"] {
            let value = field(source, key);
            if value.as_pystr().is_some_and(|s| {
                s.starts_with("http://127.0.0.1:") && json::text::codepoints(s).count() <= 200
            }) {
                return value.clone();
            }
        }
    }
    Null
}

// inference_collect.py: def parse_router_models(text)
fn valid_id(value: &Value) -> bool {
    value
        .as_pystr()
        .is_some_and(|s| !s.is_empty() && json::text::codepoints(s).count() <= 1024)
}

// inference_collect.py: def parse_router_models(text)
pub fn parse_router_models(input: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    let data = decoded(input)?;
    let Array(rows) = field(&data, "data") else {
        return Ok(Null);
    };
    Ok(Array(
        rows.iter()
            .take(16)
            .filter(|item| valid_id(field(item, "id")))
            .map(|item| {
                Value::object(vec![
                    ("id", field(item, "id").clone()),
                    ("upstream", loopback_upstream(item)),
                ])
            })
            .collect(),
    ))
}

// inference_collect.py: def _lmstudio_loaded(text)
pub fn lmstudio_loaded(input: &(impl json::text::Text + ?Sized)) -> Outcome<Value> {
    let data = decoded(input)?;
    let Array(rows) = field(&data, "data") else {
        return Ok(Null);
    };
    let mut loaded = vec![];
    for item in rows {
        match text(field(item, "state")) {
            Some("loaded") => {}
            Some("not-loaded") => continue,
            _ => return Ok(Null),
        }
        let id = field(item, "id");
        if valid_id(id) {
            loaded.push(Value::object(vec![
                ("id", id.clone()),
                ("context", whole(field(item, "max_context_length"))),
            ]));
        }
    }
    Ok(Array(loaded))
}

// inference_collect.py: def _model_fields(model, expected)
pub fn model_fields(model: &Value, expected: &Value) -> Outcome<(Value, &'static str, Value)> {
    let length = match model {
        Null => 0,
        Text(id) => json::text::codepoints(id).count(),
        Array(rows) => rows.len(),
        Object(fields) => fields.len(),
        _ => {
            return Err(StatsError::TypeError(format!(
                "object of type '{}' has no len()",
                type_name(model)
            ))
            .into())
        }
    };
    if length > 1024 {
        return Ok((Null, "degraded", Value::string("model_id_too_long")));
    }
    if length == 0 {
        return Ok((Null, "ok", Value::string("model_unreported")));
    }
    if expected.truthy() {
        let found = match model {
            Text(id) => id.contains(expected.as_pystr().ok_or_else(|| {
                StatsError::TypeError(format!(
                    "'in <string>' requires string as left operand, not {}",
                    type_name(expected)
                ))
            })?),
            Array(items) => items.contains(expected),
            Object(_) if matches!(expected, Array(_) | Object(_)) => {
                return Err(StatsError::TypeError(format!(
                    "unhashable type: '{}'",
                    type_name(expected)
                ))
                .into())
            }
            Object(_) => expected
                .as_pystr()
                .is_some_and(|name| model.contains_key(name)),
            _ => unreachable!(),
        };
        if !found {
            return Ok((model.clone(), "degraded", Value::string("model_mismatch")));
        }
    }
    Ok((model.clone(), "ok", Null))
}

// inference_collect.py: def _blank(node_id, machine, role, label, observed, *, health, reason, endpoint=None, **extra)
pub fn blank(
    spec: &Value,
    observed: &Value,
    endpoint: &Value,
    health: &str,
    reason: Value,
    extra: Vec<(&str, Value)>,
) -> Outcome<Value> {
    let mut fields = Value::object(vec![
        ("id", required(spec, "id")?.clone()),
        (
            "machine",
            spec.get("machine")
                .cloned()
                .unwrap_or_else(|| Value::string("pc")),
        ),
        ("role", required(spec, "role")?.clone()),
        ("label", required(spec, "label")?.clone()),
        ("observedAt", observed.clone()),
        ("endpoint", endpoint.clone()),
        ("health", Value::string(health)),
        ("reason", reason),
    ]);
    for (name, value) in extra {
        fields.set(name, value);
    }
    Ok(stats::make_node(&fields)?)
}

// inference_collect.py: def _transport_failure(spec, endpoint, observed, reason)
pub fn transport_failure(
    spec: &Value,
    endpoint: &Value,
    observed: &Value,
    reason: impl Into<PyStr>,
) -> Outcome<Value> {
    let reason = reason.into();
    blank(
        spec,
        observed,
        endpoint,
        if reason == "refused" {
            "down"
        } else {
            "not_measured"
        },
        Value::string(reason),
        vec![],
    )
}

// inference_collect.py: def direct_targets()
pub fn direct_targets(lanes: &[Value]) -> Outcome<Vec<Value>> {
    lanes
        .iter()
        .map(|lane| {
            let id = required(lane, "id")?;
            let service = PyStr::from("127.0.0.1:") + &py_unicode(Some(required(lane, "port")?));
            let base = PyStr::from("http://") + &service;
            Ok(Value::object(vec![
                ("id", id.clone()),
                ("service", Value::string(service)),
                ("base", Value::string(base)),
            ]))
        })
        .collect()
}

// inference_collect.py: def closed_targets()
pub fn closed_targets(lanes: &[Value]) -> Outcome<Vec<Value>> {
    let mut targets = direct_targets(lanes)?;
    for target in &mut targets {
        target.set("base", Null);
    }
    Ok(targets)
}

// inference_collect.py: def _read_llama(spec, base, fetch, rates, now, observed, endpoint)
fn success(status: &Value) -> bool {
    matches!(status, Integer(n) if n.len()==3 && n.starts_with('2'))
}

// inference_collect.py: def _read_llama(spec, base, fetch, rates, now, observed, endpoint)
pub fn read_llama(
    spec: &Value,
    base: &PyStr,
    fetch: &Fetch<'_, PyStr>,
    rates: &RateMemory,
    now: f64,
    observed: &Value,
    endpoint: &Value,
) -> Outcome<Value> {
    let (mut metrics, mut slots, mut props, mut latency) = (Null, Null, Null, Null);
    let node = |health: &str, reason, extra| {
        let mut local = spec.clone();
        local.set("machine", Value::string("pc"));
        local.set("role", Value::string("llama"));
        blank(&local, observed, endpoint, health, reason, extra)
    };
    for path in ["/metrics", "/slots", "/props"] {
        match request(fetch, &(base.clone() + path))? {
            Err(reason)
                if matches!(reason.as_str(), Some("refused" | "timeout"))
                    && metrics == Null
                    && slots == Null
                    && props == Null =>
            {
                return transport_failure(spec, endpoint, observed, &reason)
            }
            Ok((status, Text(ref body), elapsed)) if status == Value::integer(200) => {
                if latency == Null {
                    latency = ms(&elapsed);
                }
                match path {
                    "/metrics" => metrics = parse_metrics(body),
                    "/slots" => slots = parse_slots(body)?,
                    _ => props = parse_props(body)?,
                }
            }
            _ => {}
        }
    }
    if metrics == Null && slots == Null && props == Null {
        return match request(fetch, &(base.clone() + "/health"))? {
            Err(reason) => transport_failure(spec, endpoint, observed, &reason),
            Ok((status, _, elapsed)) if success(&status) => node(
                "ok",
                Null,
                vec![
                    ("latencyMs", ms(&elapsed)),
                    ("detail", Value::string("Timed health probe")),
                ],
            ),
            Ok((_, _, elapsed)) => node(
                "down",
                Value::string("upstream_error"),
                vec![("latencyMs", ms(&elapsed))],
            ),
        };
    }
    let (prompt, generation) = if metrics == Null {
        (Null, Null)
    } else {
        let counters = Value::object(
            COUNTERS
                .into_iter()
                .filter_map(|key| metrics.get(key).map(|v| (key, v.clone())))
                .collect(),
        );
        rates.update(py_unicode(spec.get("id")), &counters, now)
    };
    let context = slots
        .get("limit")
        .filter(|v| **v != Null)
        .unwrap_or_else(|| field(&props, "context"));
    let (model, health, reason) =
        model_fields(field(&props, "model"), field(spec, "expectedModel"))?;
    let busy = slots.get("busy").cloned().unwrap_or_else(|| {
        whole(
            metrics
                .get("n_busy_slots")
                .unwrap_or_else(|| field(&metrics, "requests_processing")),
        )
    });
    node(
        health,
        reason,
        vec![
            ("modelId", model),
            ("latencyMs", latency),
            ("promptTokensPerSecond", prompt),
            ("generationTokensPerSecond", generation),
            ("queueDepth", whole(field(&metrics, "requests_deferred"))),
            ("slotsBusy", busy),
            ("slotsTotal", field(&slots, "total").clone()),
            ("contextUsed", field(&slots, "used").clone()),
            ("contextLimit", context.clone()),
        ],
    )
}

// inference_collect.py: def _read_router(spec, base, fetch, observed, endpoint)
pub fn read_router(
    spec: &Value,
    base: &PyStr,
    fetch: &Fetch<'_, PyStr>,
    observed: &Value,
    endpoint: &Value,
) -> Outcome<Value> {
    let mut local = spec.clone();
    local.set("machine", Value::string("pc"));
    let (status, body, elapsed) = match request(fetch, &(base.clone() + "/v1/models"))? {
        Err(reason) => return transport_failure(&local, endpoint, observed, &reason),
        Ok(result) => result,
    };
    let mut extra = vec![("latencyMs", ms(&elapsed))];
    let (health, reason) = if status != Value::integer(200) {
        ("down", Value::string("upstream_error"))
    } else {
        let models = parse_router_models(body.as_pystr().expect("string body"))?;
        if models == Null {
            ("degraded", Value::string("models_unreadable"))
        } else {
            let any = models.truthy();
            extra.push(("models", models));
            if any {
                ("ok", Null)
            } else {
                ("degraded", Value::string("no_models"))
            }
        }
    };
    local.set("role", Value::string("router"));
    blank(&local, observed, endpoint, health, reason, extra)
}

// inference_collect.py: def _read_pc(target, fetch, rates, now, observed, *, unconfigured=False)
pub fn read_pc(
    target: &Value,
    lanes: &[Value],
    fetch: &Fetch<'_, PyStr>,
    rates: &RateMemory,
    now: f64,
    observed: &Value,
    unconfigured: bool,
) -> Outcome<Value> {
    record(target)?;
    let id = field(target, "id");
    if matches!(id, Array(_) | Object(_)) {
        return Err(StatsError::TypeError(format!("unhashable type: '{}'", type_name(id))).into());
    }
    let endpoint = field(target, "base");
    let Some(spec) = lanes.iter().rfind(|s| field(s, "id") == id) else {
        let spec = Value::object(vec![
            (
                "id",
                if id.truthy() {
                    Value::string(py_unicode(Some(id)))
                } else {
                    Value::string("pc:unknown")
                },
            ),
            ("role", Value::string("llama")),
            ("label", Value::string("Unknown lane")),
        ]);
        return blank(
            &spec,
            observed,
            endpoint,
            "not_measured",
            Value::string("unknown_lane"),
            vec![],
        );
    };
    if !endpoint.truthy() {
        let reason = if unconfigured {
            "not_configured"
        } else {
            "tunnel_down"
        };
        return blank(
            spec,
            observed,
            endpoint,
            "not_measured",
            Value::string(reason),
            vec![],
        );
    }
    let base = endpoint.as_pystr().ok_or_else(|| {
        StatsError::TypeError(format!(
            "unsupported operand type(s) for +: '{}' and 'str'",
            type_name(endpoint)
        ))
    })?;
    if text(required(spec, "role")?) == Some("router") {
        return read_router(spec, base, fetch, observed, endpoint);
    }
    let mut node = read_llama(spec, base, fetch, rates, now, observed, endpoint)?;
    if let Some(service) = target.get("service").filter(|v| v.truthy()) {
        let name = service.as_pystr().ok_or_else(|| {
            StatsError::TypeError(format!(
                "can only concatenate str (not \"{}\") to str",
                type_name(service)
            ))
        })?;
        let upstream = PyStr::from("http://") + name;
        if base != &upstream {
            node.set("upstream", Value::string(upstream));
        }
    }
    Ok(node)
}

// inference_collect.py: def _mac_absent(observed)
fn mac_spec(role: &str) -> Value {
    Value::object(vec![
        ("id", Value::string(format!("mac:{role}"))),
        ("machine", Value::string("mac")),
        ("role", Value::string(role)),
        (
            "label",
            Value::string(if role == "lmstudio" {
                "LM Studio"
            } else {
                "Veritas reviewer"
            }),
        ),
    ])
}

// inference_collect.py: def _read_lmstudio(fetch, observed)
pub fn read_lmstudio(fetch: &Fetch<'_, PyStr>, observed: &Value) -> Outcome<Value> {
    let spec = mac_spec("lmstudio");
    let endpoint = Value::string(STUDIO);
    let node =
        |health: &str, reason, extra| blank(&spec, observed, &endpoint, health, reason, extra);
    let failure = |reason: &PyStr| transport_failure(&spec, &endpoint, observed, reason);
    let (loaded, latency) = match request(
        fetch,
        &PyStr::from(format!("http://{STUDIO}/api/v0/models")),
    )? {
        Err(reason) if matches!(reason.as_str(), Some("refused" | "timeout")) => {
            return failure(&reason)
        }
        Ok((status, Text(ref body), elapsed)) if status == Value::integer(200) => {
            (lmstudio_loaded(body)?, ms(&elapsed))
        }
        _ => (Null, Null),
    };
    let Array(rows) = &loaded else {
        return match request(fetch, &PyStr::from(format!("http://{STUDIO}/v1/models")))? {
            Err(reason) => failure(&reason),
            Ok((status, _, elapsed)) if status == Value::integer(200) => node(
                "not_measured",
                Value::string("load_state_unreported"),
                vec![("latencyMs", ms(&elapsed))],
            ),
            Ok(_) => node("down", Value::string("upstream_error"), vec![]),
        };
    };
    let mut extra = vec![("latencyMs", latency)];
    match rows.as_slice() {
        [row] => {
            let (model, health, reason) = model_fields(field(row, "id"), &Null)?;
            extra.push(("modelId", model));
            extra.push(("contextLimit", field(row, "context").clone()));
            node(health, reason, extra)
        }
        [] => node("degraded", Value::string("model_not_loaded"), extra),
        _ => node("ok", Value::string("multiple_loaded"), extra),
    }
}

// inference_collect.py: def _read_veritas(fetch, observed, url)
pub fn read_veritas(fetch: &Fetch<'_, PyStr>, observed: &Value, url: &PyStr) -> Outcome<Value> {
    let spec = mac_spec("veritas");
    let absent = |reason: &str| {
        blank(
            &spec,
            observed,
            &Null,
            "not_measured",
            Value::string(reason),
            vec![],
        )
    };
    if url.is_empty() {
        return absent("not_configured");
    }
    let Ok(Some(port)) = transport::veritas_port(url) else {
        return absent("url_not_loopback");
    };
    let endpoint = Value::string(format!("127.0.0.1:{port}"));
    let (status, body, elapsed) = match request(fetch, url)? {
        Err(reason) => return transport_failure(&spec, &endpoint, observed, &reason),
        Ok(result) => result,
    };
    let mut extra = vec![("latencyMs", ms(&elapsed))];
    if !success(&status) {
        return blank(
            &spec,
            observed,
            &endpoint,
            "down",
            Value::string("upstream_error"),
            extra,
        );
    }
    let body = decoded(body.as_pystr().expect("string body"))?;
    if let Some(model) = ["model", "model_id", "modelId"]
        .iter()
        .map(|key| field(&body, key))
        .find(|v| valid_id(v))
    {
        extra.push(("modelId", model.clone()));
    }
    blank(&spec, observed, &endpoint, "ok", Null, extra)
}

// inference_collect.py: def _mac_absent(observed)
pub fn mac_absent(observed: &Value) -> Outcome<Vec<Value>> {
    [("lmstudio", Value::string(STUDIO)), ("veritas", Null)]
        .into_iter()
        .map(|(role, endpoint)| {
            blank(
                &mac_spec(role),
                observed,
                &endpoint,
                "not_measured",
                Value::string("not_observed"),
                vec![],
            )
        })
        .collect()
}

// inference_collect.py: def _snapshot_lmstudio(snapshot)
fn rows<'a>(snapshot: &'a Value, key: &str) -> Outcome<&'a [Value]> {
    let Some(value) = snapshot.get(key) else {
        return Ok(&[]);
    };
    let rows = records(value)?;
    for row in rows {
        record(row)?;
    }
    Ok(rows)
}

// inference_collect.py: def _snapshot_lmstudio(snapshot)
pub fn snapshot_lmstudio(snapshot: &Value, clock: fn() -> f64) -> Outcome<Value> {
    record(snapshot)?;
    let sampled = snapshot
        .get("fullSampledAt")
        .unwrap_or_else(|| field(snapshot, "sampledAt"));
    let observed = if finite_number(sampled) {
        iso(sampled)?
    } else {
        Null
    };
    let mut node = blank(
        &mac_spec("lmstudio"),
        &observed,
        &Null,
        "not_measured",
        Value::string("inventory_unverified"),
        vec![],
    )?;
    let mut sources = rows(snapshot, "sources")?
        .iter()
        .filter(|s| text(field(s, "id")) == Some("lmstudio-api"));
    let Some(source) = sources.next() else {
        return Ok(node);
    };
    if sources.next().is_some()
        || text(field(source, "state")) != Some("live")
        || text(field(source, "route")) != Some("direct")
        || field(source, "modelsComplete") != &Bool(true)
    {
        return Ok(node);
    }
    let owner = field(source, "verifiedListener");
    if owner.truthy() {
        record(owner)?;
    }
    if text(field(owner, "kind")) != Some("lmstudio")
        || !matches!(field(owner,"pid"),Integer(n) if n!="0" && !n.starts_with('-'))
        || !field(owner, "executable").truthy()
    {
        return Ok(node);
    }
    let Some(endpoint) = text(field(source, "endpoint")) else {
        return Ok(node);
    };
    let valid = endpoint.strip_prefix("127.0.0.1:").is_some_and(|port| {
        !port.starts_with('0')
            && port.bytes().all(|c| c.is_ascii_digit())
            && port.parse::<u16>().is_ok()
    });
    if !valid {
        return Ok(node);
    }
    node.set("endpoint", Value::string(format!("http://{endpoint}")));
    let models = rows(snapshot, "models")?
        .iter()
        .filter(|row| text(field(row, "host")) == Some("mac"));
    let observations = rows(snapshot, "localInstanceObservations")?
        .iter()
        .filter(|row| text(field(row, "host")) == Some("mac"));
    if !finite_number(sampled)
        || !(-2.0..=3.0).contains(&(clock() - number(Some(sampled)).expect("sample time")))
    {
        return Ok(node);
    }
    let mut known = vec![];
    let mut unknown = false;
    for row in models.chain(observations) {
        if let Bool(loaded) = field(row, "loaded") {
            if !number(row.get("ageSeconds")).is_some_and(|age| (0.0..=3.0).contains(&age)) {
                return Ok(node);
            }
            if *loaded {
                known.push(row);
            }
        } else {
            unknown = true;
        }
    }
    let mut loaded = HashMap::new();
    for row in known {
        let model = match row.get("modelKey").filter(|v| v.truthy()) {
            Some(key) => key,
            None => required(row, "id")?,
        };
        let key = crate::machine_state::key(model).map_err(|_| {
            StatsError::TypeError(format!("unhashable type: '{}'", type_name(model)))
        })?;
        loaded
            .entry(key)
            .and_modify(|pair: &mut (&Value, &Value)| pair.1 = row)
            .or_insert((model, row));
    }
    if unknown && loaded.is_empty() {
        node.set("reason", Value::string("load_state_unreported"));
        return Ok(node);
    }
    node.set(
        "health",
        Value::string(if loaded.is_empty() { "degraded" } else { "ok" }),
    );
    let reason = match loaded.len() {
        0 => Value::string("model_not_loaded"),
        1 => {
            let (model, row) = loaded.into_values().next().expect("one loaded model");
            node.set("modelId", model.clone());
            node.set("contextLimit", whole(field(row, "context")));
            Null
        }
        _ => Value::string("multiple_loaded"),
    };
    node.set("reason", reason);
    Ok(node)
}

// inference_collect.py: def vram_from_reading(used_bytes, total_bytes)
fn vram(used: &Value, total: &Value, bytes: bool) -> Value {
    let (Integer(a), Integer(b)) = (used, total) else {
        return Null;
    };
    if a.starts_with('-') || b.starts_with('-') || (a.len(), a) > (b.len(), b) {
        return Null;
    }
    let mib = |n: &str| {
        if bytes {
            Integer(
                PyInt::from_digits(false, n)
                    .divmod(&PyInt::from_i128(1 << 20))
                    .0
                    .lexeme(),
            )
        } else {
            Integer(n.to_string())
        }
    };
    Value::object(vec![("usedMiB", mib(a)), ("totalMiB", mib(b))])
}

// inference_collect.py: def vram_from_reading(used_bytes, total_bytes)
pub fn vram_from_reading(used: &Value, total: &Value) -> Value {
    vram(used, total, true)
}

// inference_collect.py: def vram_from_gpus(gpus)
pub fn vram_from_gpus(gpus: &Value) -> Value {
    let Array(rows) = gpus else { return Null };
    let [gpu] = rows.as_slice() else { return Null };
    vram(
        field(gpu, "memoryUsedMiB"),
        field(gpu, "memoryTotalMiB"),
        false,
    )
}

pub trait RemoteMachines {
    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    fn replaces_legacy_pc(&self, config: &Value) -> Outcome<bool>;
    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    fn snapshot(&self, config: &Value, now: &Value) -> Outcome<Vec<Value>>;
    // inference_collect.py: def attach(snapshot, host, *, previous=None, **kwargs)
    fn unavailable_nodes(&self, config: &Value, now: &Value) -> Outcome<Vec<Value>>;
}

// remote_machines.py: def extend_map(document, config, nodes)
pub(crate) fn extend_map(
    document: &mut Value,
    config: &Value,
    remote: Vec<Value>,
    replace: bool,
) -> Outcome<()> {
    let mut nodes = records(required(document, "nodes")?)?.to_vec();
    if replace {
        nodes.retain(|node| text(field(node, "machine")) != Some("pc"));
        document.set("tunnel", Null);
    }
    nodes.extend(remote);
    document.set("edges", Array(stats::edges_for(&nodes)?));
    document.set("nodes", Array(nodes));
    document.set(
        "remoteMachines",
        Value::object(vec![
            ("schemaVersion", Value::integer(1)),
            (
                "state",
                Value::string(if field(config, "error").truthy() {
                    "invalid"
                } else {
                    "configured"
                }),
            ),
            ("replacesLegacyPc", Bool(replace)),
        ]),
    );
    Ok(())
}

// remote_machines.py: def placeholder(row)
fn placeholder(row: &Value) -> bool {
    field(row, "observedAt") == &Null
        && row
            .get("trust")
            .is_none_or(|v| text(v) == Some("unverified"))
        && row
            .get("reasonCode")
            .is_none_or(|v| text(v) == Some("not_observed"))
        && matches!(
            text(
                row.get("id")
                    .filter(|id| id.truthy())
                    .unwrap_or_else(|| field(row, "host"))
            ),
            Some("pc" | "windows")
        )
}

// remote_machines.py: def project_snapshot(snapshot)
pub(crate) fn project_snapshot(snapshot: &mut Value, nodes: &[Value]) -> Outcome<()> {
    let roots: Vec<_> = nodes
        .iter()
        .filter(|n| {
            text(field(n, "role")) == Some("machine")
                && text(field(n, "observationSource")) == Some("registry")
        })
        .collect();
    if roots.is_empty() {
        return Ok(());
    }
    let replaces = roots
        .iter()
        .any(|root| text(field(root, "replaces")) == Some("legacy-pc"));
    let mut machines: Vec<_> = rows(snapshot, "machines")?
        .iter()
        .filter(|row| {
            text(field(row, "observationSource")) != Some("registry")
                && !(replaces
                    && text(field(row, "platform")) == Some("windows")
                    && placeholder(row))
        })
        .cloned()
        .collect();
    for root in roots {
        let id = required(root, "id")?;
        let interval = number(root.get("probeIntervalSeconds")).unwrap_or(3.0);
        let lanes: Vec<_> = nodes
            .iter()
            .filter(|n| {
                crate::fleet_state::equal(field(n, "machine"), id)
                    && !matches!(text(field(n, "role")), Some("machine" | "client"))
            })
            .cloned()
            .collect();
        let answers = lanes
            .iter()
            .filter(|lane| {
                text(field(lane, "health")) == Some("ok")
                    && field(lane, "modelId")
                        .as_pystr()
                        .is_some_and(|s| !s.is_empty())
            })
            .count();
        let answering = !lanes.is_empty() && answers == lanes.len();
        let mut row = Value::object(vec![
            ("id", id.clone()),
            ("host", id.clone()),
            ("platform", Value::string("remote")),
            ("label", required(root, "label")?.clone()),
            ("observationSource", Value::string("registry")),
            ("inventoryScope", Value::string("configured-lanes")),
            ("state", Value::string("unknown")),
            ("health", Value::string("not_measured")),
            ("reasonCode", Value::string("host_not_measured")),
            ("reason", field(root, "reason").clone()),
            ("trust", Value::string("registry")),
            (
                "laneIdentity",
                Value::string(if answering { "answering" } else { "unknown" }),
            ),
            ("lanesAnswering", Value::integer(answers as i128)),
            ("laneCount", Value::integer(lanes.len() as i128)),
            ("observedAt", field(root, "observedAt").clone()),
            ("ageSeconds", field(root, "ageSeconds").clone()),
            ("freshForSeconds", Float(2.0 * interval)),
            ("modelsComplete", Bool(false)),
            ("loadedCount", Null),
            ("busyCount", Null),
            ("promptTokensPerSecond", Null),
            ("generationTokensPerSecond", Null),
            ("handsOff", Null),
            ("lanes", Array(lanes)),
        ]);
        if text(field(root, "replaces")) == Some("legacy-pc") {
            row.set("replaces", Value::string("legacy-pc"));
        }
        machines.push(row);
    }
    snapshot.set("machines", Array(machines));
    Ok(())
}

pub enum Requests<'a> {
    Callback(&'a Fetch<'a, PyStr>),
    Timed(&'a TimedFetch<'a, PyStr>),
}

pub struct Collector<'a> {
    pub requests: Requests<'a>,
    pub rates: Option<&'a RateMemory>,
    pub lanes: &'a [Value],
    pub remote: Option<&'a dyn RemoteMachines>,
    pub clock: fn() -> f64,
}

impl<'a> Collector<'a> {
    // inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
    pub fn new(fetch: &'a Fetch<'a, PyStr>) -> Self {
        Self {
            requests: Requests::Callback(fetch),
            rates: None,
            lanes: PC_LANES,
            remote: None,
            clock: wall_time,
        }
    }
}

// inference_collect.py: def collect_map(host, *, fetch=None, rates=None, now=None, **kwargs)
pub fn collect_map(host: &str, options: &Value, collector: &Collector<'_>) -> Outcome<Value> {
    if !matches!(host, "pc" | "mac") {
        return Err(StatsError::ValueError(host.to_owned()).into());
    }
    let start = Instant::now();
    let requests = &collector.requests;
    let fetch = |url: &PyStr| match requests {
        Requests::Callback(fetch) => fetch(url),
        Requests::Timed(fetch) => {
            let remaining = 0.8 - start.elapsed().as_secs_f64();
            if remaining <= 0.0 {
                return Err(ProbeError::new("timeout"));
            }
            fetch(url, remaining.min(0.4))
        }
    };
    let local_rates = RateMemory::new();
    let rates = collector.rates.unwrap_or(&local_rates);
    let mac = host == "mac";
    let now = options
        .get("now")
        .filter(|n| **n != Null)
        .cloned()
        .unwrap_or_else(|| Float((collector.clock)()));
    let observed = iso(&now)?;
    let at = number(Some(&now)).unwrap_or_else(|| f64::from(now == Bool(true)));
    let lanes = collector.lanes;
    let config = field(options, "remote_config");
    let registry = mac && *config != Null;
    let replace = if registry && !field(config, "error").truthy() {
        collector
            .remote
            .ok_or_else(|| StatsError::ValueError("registry provider required".into()))?
            .replaces_legacy_pc(config)?
    } else {
        false
    };
    let targets = match field(options, "targets") {
        _ if replace => vec![],
        Null if mac => closed_targets(lanes)?,
        t if !mac && !t.truthy() => direct_targets(lanes)?,
        t => records(t)?.to_vec(),
    };
    let remote = match collector.remote {
        Some(provider) if mac => provider.snapshot(config, &now)?,
        _ => vec![],
    };
    let tunnel = if mac { field(options, "tunnel") } else { &Null };
    let unconfigured = text(field(tunnel, "reason")) == Some("host_unconfigured");
    let studio = field(options, "lmstudio");
    let veritas = if mac && *field(options, "veritas_url") == Null {
        std::env::var_os("VERITAS_REVIEWER_URL")
            .as_deref()
            .map(crate::python_str::fsdecode)
            .unwrap_or_default()
    } else {
        field(options, "veritas_url")
            .as_pystr()
            .cloned()
            .unwrap_or_default()
    };
    let mut mac_reads = [None, None];
    let mut pc_reads = vec![None; targets.len()];
    std::thread::scope(|scope| -> Outcome<()> {
        if mac {
            let [studio_read, veritas_read] = &mut mac_reads;
            if *studio == Null {
                std::thread::Builder::new().spawn_scoped(scope, || {
                    *studio_read = Some(read_lmstudio(&fetch, &observed))
                })?;
            } else {
                *studio_read = Some(Ok(studio.clone()));
            }
            std::thread::Builder::new().spawn_scoped(scope, || {
                *veritas_read = Some(read_veritas(&fetch, &observed, &veritas))
            })?;
        }
        for (target, result) in targets.iter().zip(&mut pc_reads) {
            std::thread::Builder::new().spawn_scoped(scope, || {
                *result = Some(read_pc(
                    target,
                    lanes,
                    &fetch,
                    rates,
                    at,
                    &observed,
                    unconfigured,
                ))
            })?;
        }
        Ok(())
    })?;
    let take = |answer: Option<Outcome<Value>>| answer.expect("completed lane");
    let mac_children = if mac {
        mac_reads
            .into_iter()
            .map(take)
            .collect::<Outcome<Vec<_>>>()?
    } else {
        mac_absent(&observed)?
    };
    let pc_children = pc_reads
        .into_iter()
        .map(take)
        .collect::<Outcome<Vec<_>>>()?;
    let mut nodes = vec![];
    for (machine, label, children) in [("mac", "Mac", mac_children), ("pc", "PC", pc_children)] {
        let vram = if host == machine {
            field(options, "vram")
        } else {
            &Null
        };
        nodes.push(stats::machine_node(
            &Value::string(machine),
            &Value::string(label),
            &children,
            &observed,
            vram,
            &Null,
        )?);
        nodes.extend(children);
    }
    nodes.extend(stats::client_nodes(&nodes)?);
    let edges = stats::edges_for(&nodes)?;
    let mut document = Value::object(vec![
        ("schema", Value::string(MAP_SCHEMA)),
        ("observedAt", observed),
        ("tunnel", tunnel.clone()),
        ("nodes", Array(nodes)),
        ("edges", Array(edges)),
    ]);
    if registry {
        extend_map(&mut document, config, remote, replace)?;
    }
    Ok(document)
}

// inference_collect.py: def attach(snapshot, host, *, previous=None, **kwargs)
pub fn attach(
    snapshot: &mut Value,
    host: &str,
    previous: &Value,
    options: &Value,
    collector: &Collector<'_>,
) -> Outcome<Value> {
    if !matches!(snapshot, Object(_)) {
        return Ok(Null);
    }
    let collect = || {
        let mut args = if *options == Null {
            Object(vec![])
        } else {
            options.clone()
        };
        if host == "mac" {
            args.set("lmstudio", snapshot_lmstudio(snapshot, collector.clock)?);
        }
        collect_map(host, &args, collector)
    };
    let document = match collect() {
        Ok(result) => result,
        Err(error) => {
            let mut document = if text(field(previous, "schema")) == Some(MAP_SCHEMA) {
                previous.clone()
            } else {
                Value::object(vec![
                    ("schema", Value::string(MAP_SCHEMA)),
                    ("nodes", Array(vec![])),
                    ("edges", Array(vec![])),
                ])
            };
            let last = field(&document, "observedAt")
                .as_pystr()
                .and_then(PyStr::isoformat_text)
                .and_then(|s| observed_timestamp(&s))
                .map_or(Null, Float);
            let now = field(options, "now");
            let diagnostic = collector_diagnostic(
                &Value::string("inference"),
                &error,
                now,
                &last,
                collector.clock,
            );
            document.set("error", Value::string("collector_failed"));
            document.set("collectorDiagnostics", Array(vec![diagnostic.clone()]));
            let mut diagnostics = snapshot
                .get("collectorDiagnostics")
                .cloned()
                .unwrap_or(Array(vec![]));
            if let Array(items) = &mut diagnostics {
                items.push(diagnostic);
            } else {
                return Err(StatsError::AttributeError(format!(
                    "'{}' object has no attribute 'append'",
                    type_name(&diagnostics)
                ))
                .into());
            }
            snapshot.set("collectorDiagnostics", diagnostics);
            let config = field(options, "remote_config");
            if !required(&document, "nodes")?.truthy() && host == "mac" && *config != Null {
                let mut fallback = || {
                    if field(config, "error").truthy() {
                        return extend_map(&mut document, config, vec![], false);
                    }
                    let Some(provider) = collector.remote else {
                        return Ok(());
                    };
                    let remote = provider.unavailable_nodes(config, now)?;
                    extend_map(
                        &mut document,
                        config,
                        remote,
                        provider.replaces_legacy_pc(config)?,
                    )
                };
                if let Err(e) = fallback() {
                    if !matches!(
                        e.code,
                        "VALUEERROR" | "TYPEERROR" | "KEYERROR" | "ATTRIBUTEERROR"
                    ) {
                        return Err(e);
                    }
                }
            }
            document
        }
    };
    snapshot.set("inference", document.clone());
    let nodes = if field(&document, "nodes").truthy() {
        rows(&document, "nodes")?
    } else {
        &[]
    };
    project_snapshot(snapshot, nodes)?;
    if !nodes.is_empty() && !field(&document, "error").truthy() {
        if let Some(mut machines) = snapshot.get("machines").cloned() {
            stats::apply_rates(&mut machines, nodes)?;
            snapshot.set("machines", machines);
        }
    }
    Ok(document)
}
