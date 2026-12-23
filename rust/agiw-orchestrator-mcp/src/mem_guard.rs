use crate::json::{self, Parsed, PyStr, Value};
use crate::mem_guard_common::{checked_number_in, gb, number, py_unicode, Error};
use crate::mem_guard_consumers::{describe_consumer, suggestions};
use crate::mem_guard_hooks::{hook_match, hook_needs};
use crate::mem_guard_policy::{admit, classify, Decision};
use crate::mem_guard_probes::STATE_KEYS;

pub const HOOK_MAX: usize = 1 << 20;
pub const EXIT_REFUSED: i32 = 75;
pub const SWAP_CONFIRM_SECONDS: f64 = 5.1;

// mem_guard.py: def check(need_bytes, kind=None, *, probes=None, cfg=None, models=None)
pub fn check(
    need_bytes: &Value,
    kind: Option<&str>,
    state: Option<&Value>,
    cfg: Option<&Value>,
    consumers: &[Value],
    models: Option<&[Value]>,
) -> Decision {
    let mut decision = admit(need_bytes, kind, state.unwrap_or(&Value::Null), cfg, None);
    if !decision.allowed && state.is_some() {
        decision.suggestion = suggestions(consumers, models, 0, None, false)
            .into_iter()
            .next();
    }
    decision
}

// mem_guard.py: def memory_block(state, cfg=None, *, consumers=None, paused=None, models=None, route_pair=None, route_live=False)
pub fn memory_block(
    state: &Value,
    cfg: Option<&Value>,
    consumers: &[Value],
    paused: &[Value],
    models: Option<&[Value]>,
    route_pair: Option<&Value>,
    route_live: bool,
) -> Result<Value, Error> {
    let (level, reasons) = classify(state, cfg, None)?;
    let mut block = Value::object(vec![
        ("level", Value::string(level)),
        (
            "reasons",
            Value::Array(reasons.into_iter().map(Value::string).collect()),
        ),
    ]);
    for key in STATE_KEYS {
        block.set(key, state.get(key).cloned().unwrap_or(Value::Null));
    }
    let tips = suggestions(consumers, models, paused.len(), route_pair, route_live);
    block.set("consumers", Value::Array(consumers.to_vec()));
    block.set("paused", Value::Array(paused.to_vec()));
    block.set(
        "suggestions",
        Value::Array(tips.into_iter().map(Value::string).collect()),
    );
    block.set(
        "sampledAt",
        state.get("sampledAt").cloned().unwrap_or(Value::Null),
    );
    Ok(block)
}

// mem_guard.py: def unknown_block(now=None, reason="memory probes failed")
pub fn unknown_block(now: f64, reason: &str) -> Value {
    let mut block = Value::object(vec![
        ("level", Value::string("unknown")),
        ("reasons", Value::Array(vec![Value::string(reason)])),
    ]);
    for key in STATE_KEYS {
        block.set(key, Value::Null);
    }
    for key in ["consumers", "paused", "suggestions"] {
        block.set(key, Value::Array(Vec::new()));
    }
    block.set("sampledAt", Value::Float(now));
    block
}

// mem_guard.py: def _source(state, detail)
pub fn source(state: &str, detail: impl Into<PyStr>) -> Value {
    Value::object(vec![
        ("id", Value::string("mem-guard")),
        ("label", Value::string("Memory guard")),
        ("state", Value::string(state)),
        (
            "ageSeconds",
            if state == "live" {
                Value::Float(0.0)
            } else {
                Value::Null
            },
        ),
        ("detail", Value::string(detail)),
    ])
}

// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
pub fn sample_source(block: Option<&Value>) -> Value {
    match block.and_then(|v| v.get("level")) {
        Some(Value::String(s)) if s == "unknown" => {
            source("unavailable", "macOS memory pressure is unreadable")
        }
        Some(Value::String(s)) => source("live", PyStr::from("Memory ") + s),
        None => source("unavailable", "Memory probes failed"),
        _ => panic!("invalid memory level"),
    }
}

// mem_guard.py: def _cmd_hook(ctx)
pub fn hook_payload(raw: &[u8]) -> Result<Value, &'static str> {
    if raw.len() > HOOK_MAX {
        return Err("VALUEERROR");
    }
    let text = std::str::from_utf8(raw).map_err(|_| "UNICODEDECODEERROR")?;
    let payload = match json::loads(text, json::LOADS) {
        Parsed::Value(v) => v,
        Parsed::Invalid => return Err("JSONDECODEERROR"),
        Parsed::TooDeep => return Err("RECURSIONERROR"),
    };
    let Some(Value::String(name)) = payload.get("tool_name") else {
        return Err("VALUEERROR");
    };
    if name.is_empty()
        || (name == "Bash"
            && !matches!(payload.get("tool_input").and_then(|v| v.get("command")), Some(Value::String(s)) if !s.strip().is_empty()))
    {
        return Err("VALUEERROR");
    }
    Ok(payload)
}

// mem_guard.py: def hook_decide(payload, probes, cfg=None, gpu=None, publish=None)
pub fn hook_decide(
    payload: &Value,
    state: &Value,
    cfg: Option<&Value>,
) -> Result<Option<(Decision, String)>, &'static str> {
    let Some((what, category)) = hook_match(payload)? else {
        return Ok(None);
    };
    let (need, kind) = hook_needs(category);
    let mut decision = admit(&Value::integer(need), Some(kind), state, cfg, None);
    if decision.level == "unknown" {
        decision.allowed = false;
        decision.reason = "memory state unknown; guarded work refused".into();
    }
    Ok((!decision.allowed).then_some((decision, what)))
}

// mem_guard.py: def hook_message(decision, what, consumers)
pub fn hook_message(decision: &Decision, what: &str, consumers: &[Value]) -> PyStr {
    let mut tops = PyStr::join(
        &consumers
            .iter()
            .take(3)
            .map(describe_consumer)
            .collect::<Vec<_>>(),
        ", ",
    );
    if tops.is_empty() {
        tops = "unknown (process list unreadable)".into();
    }
    let tips = suggestions(consumers, None, 0, None, false);
    let todo = tips.first().map_or(
        "quit or shut down something large you are not using",
        String::as_str,
    );
    PyStr::from(format!("mem-guard refused `{what}` because {}. Top consumers: ",decision.reason)) + &tops + format!(". What to do: {todo}, then retry; `mem-guard status` shows the details. Nothing was stopped or killed.").as_str()
}

// mem_guard.py: def _status_text(block)
pub(crate) fn list<'a>(block: &'a Value, key: &str) -> &'a [Value] {
    match block.get(key) {
        Some(Value::Array(items)) => items,
        _ => &[],
    }
}

// mem_guard.py: def _status_text(block)
pub fn status_text(block: &Value) -> PyStr {
    let mut lines =
        vec![PyStr::from("Memory: ") + &py_unicode(block.get("level")).map_utf8(str::to_uppercase)];
    let bullets = |v: &Value| PyStr::from("  - ") + &py_unicode(Some(v));
    lines.extend(list(block, "reasons").iter().map(bullets));
    let size = |key| gb(number(block.get(key)));
    let pressure = match number(block.get("pressure")) {
        Some(1.0) => "normal",
        Some(2.0) => "warning",
        Some(4.0) => "critical",
        _ if matches!(block.get("pressure"), Some(Value::Bool(true))) => "normal",
        _ => "?",
    };
    let available = match block.get("availablePercent") {
        None | Some(Value::Null) => "?".into(),
        value => py_unicode(value) + "%",
    };
    let mut numbers = vec![
        format!("RAM {}", size("ramBytes")).into(),
        format!("pressure {pressure}").into(),
        PyStr::from("available ") + &available,
        format!(
            "swap {} of {}",
            size("swapUsedBytes"),
            size("swapTotalBytes")
        )
        .into(),
        format!("compressor {}", size("compressedBytes")).into(),
        format!("wired {}", size("wiredBytes")).into(),
        format!("VM volume free {}", size("vmFreeBytes")).into(),
    ];
    if !matches!(block.get("gpuAllocBytes"), None | Some(Value::Null)) {
        numbers.push(format!("GPU allocation {}", size("gpuAllocBytes")).into());
    }
    lines.push(PyStr::join(&numbers, " | "));
    let consumers = list(block, "consumers");
    if !consumers.is_empty() {
        lines.push("Consumers (approximate: shared pages count once per process):".into());
        lines.extend(consumers.iter().map(|row| {
            PyStr::from("  ")
                + &describe_consumer(row)
                + " in "
                + &py_unicode(row.get("processCount"))
                + " processes"
        }));
    }
    let paused = list(block, "paused");
    let jobs = if paused.is_empty() {
        PyStr::from("none")
    } else {
        let jobs = paused
            .iter()
            .map(|job| py_unicode(job.get("label")) + " (pid " + &py_unicode(job.get("pid")) + ")")
            .collect::<Vec<_>>();
        PyStr::join(&jobs, ", ")
    };
    lines.push(PyStr::from("Paused jobs: ") + &jobs);
    let tips = list(block, "suggestions");
    if !tips.is_empty() {
        lines.push("Suggestions:".into());
        lines.extend(tips.iter().map(bullets));
    }
    PyStr::join(&lines, "\n")
}

// mem_guard.py: def _cmd_status(ctx, as_json)
pub fn status_exit(level: &str) -> i32 {
    match level {
        "ok" | "watch" => 0,
        "tight" => 10,
        "critical" => 11,
        _ => 3,
    }
}

// mem_guard.py: def _source_note(state)
pub fn source_note(state: &Value) -> Result<String, Error> {
    Ok(match state.get("levelSource") {
        Some(Value::String(s)) if s == "level-file" => {
            let age = checked_number_in(state.get("levelAgeSeconds"), 0.0, 86400.0)?.map(|v|format!(", {v:.0} s old")).unwrap_or_default();
            format!(" [level from level.json{age}; the sysctls are refused here]")
        }
        Some(Value::String(s)) if s == "memory_pressure" => " [availability from memory_pressure -Q only; the sysctls are refused here and level.json is not fresh]".into(),
        _ => String::new(),
    })
}
