pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_inventory_collect::{collect_lmstudio_inventory, FetchError};
use suite_oracle::{corpus, Oracle, XorShift64Star};

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn text(value: &str) -> Value {
    Value::string(value)
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn listener_value(pid: i128, kind: &str) -> Value {
    Value::Array(vec![Value::integer(pid), text(kind), text("/usr/bin/lms")])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn same_listeners(pid: i128, kind: &str) -> Value {
    Value::Array(vec![listener_value(pid, kind), listener_value(pid, kind)])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn status_value(running: Option<bool>, port: Option<i128>) -> Value {
    let mut pairs = Vec::new();
    if let Some(running) = running {
        pairs.push(("running", Value::Bool(running)));
    }
    if let Some(port) = port {
        pairs.push(("port", Value::integer(port)));
    }
    Value::object(pairs)
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn http_ok(payload: Value) -> Value {
    Value::object(vec![("ok", payload)])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn http_raise(kind: &str) -> Value {
    Value::object(vec![("raise", text(kind))])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn catalog_row(id: &str, loaded: Option<bool>) -> Value {
    let loaded_value = match loaded {
        Some(value) => Value::Bool(value),
        None => Value::Null,
    };
    Value::object(vec![
        ("id", text(id)),
        ("name", text(id)),
        ("host", text("mac")),
        ("state", text("stale")),
        ("loaded", loaded_value),
        ("source", text("lmstudio-api")),
        ("ageSeconds", Value::Float(0.0)),
        ("modelKey", text(id)),
        ("metadata", Value::Null),
        ("context", Value::Null),
        ("sizeBytes", Value::Null),
        ("loadedInstanceIds", Value::Null),
        ("inventoryComplete", Value::Bool(true)),
    ])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn listed(key: &str, ids: &[&str]) -> Value {
    Value::object(vec![(
        "models",
        Value::Array(
            ids.iter()
                .map(|id| Value::object(vec![(key, text(id)), ("id", text(id)), ("key", text(id))]))
                .collect(),
        ),
    )])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn many_listed(key: &str, count: usize, duplicate: bool) -> Value {
    let mut items = Vec::new();
    for index in 0..count {
        let id = if duplicate && index == 1 {
            "model0".to_string()
        } else {
            format!("model{index}")
        };
        items.push(Value::object(vec![(key, text(&id)), ("id", text(&id))]));
    }
    Value::object(vec![("models", Value::Array(items))])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn sample_case(models: Value, status: Value, env: Value, listeners: Value, http: Value) -> Value {
    Value::object(vec![
        ("fn", text("inventory")),
        ("sampled", Value::Float(1.5)),
        ("models", models),
        ("status", status),
        ("env", env),
        ("listeners", listeners),
        ("http", http),
    ])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn direct_case(models: Value, http: Value, listeners: Value) -> Value {
    sample_case(
        models,
        status_value(Some(true), Some(1234)),
        text("1234"),
        listeners,
        http,
    )
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn fixed_cases() -> Vec<Value> {
    let empty = Value::object(vec![]);
    let idle_http = http_ok(Value::object(vec![]));
    let none = Value::Array(vec![]);
    let direct_listeners = same_listeners(11, "lmstudio");
    let good_api = listed("id", &["modelA", "modelB"]);
    let mut cases = vec![
        sample_case(
            empty.clone(),
            Value::Null,
            text("0"),
            none.clone(),
            idle_http.clone(),
        ),
        sample_case(
            empty.clone(),
            Value::Null,
            text("abc"),
            none.clone(),
            idle_http.clone(),
        ),
        sample_case(
            empty.clone(),
            Value::Null,
            text("70000"),
            none.clone(),
            idle_http.clone(),
        ),
        sample_case(
            empty.clone(),
            Value::Null,
            text("1234"),
            direct_listeners.clone(),
            http_ok(good_api.clone()),
        ),
        direct_case(
            Value::object(vec![("modelA", catalog_row("modelA", Some(false)))]),
            http_ok(good_api.clone()),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(good_api.clone()),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(many_listed("id", 2, true)),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(many_listed("id", 257, false)),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(Value::object(vec![(
                "models",
                Value::Array(vec![
                    Value::object(vec![("id", text("modelA"))]),
                    Value::integer(1),
                ]),
            )])),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(Value::object(vec![("other", Value::integer(1))])),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(Value::Array(vec![text("nope")])),
            direct_listeners.clone(),
        ),
        direct_case(
            empty.clone(),
            http_ok(good_api.clone()),
            Value::Array(vec![
                listener_value(11, "lmstudio"),
                listener_value(12, "other"),
            ]),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(true), Some(1234)),
            text("1234"),
            same_listeners(11, "other"),
            http_ok(good_api.clone()),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(false), Some(1234)),
            text("1234"),
            direct_listeners.clone(),
            http_ok(good_api.clone()),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(true), Some(9999)),
            text("1234"),
            direct_listeners.clone(),
            http_ok(good_api.clone()),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(true), Some(4321)),
            Value::Null,
            same_listeners(8, "lmstudio"),
            http_ok(good_api.clone()),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(true), None),
            Value::Null,
            direct_listeners.clone(),
            http_ok(good_api.clone()),
        ),
        sample_case(
            empty.clone(),
            status_value(Some(true), Some(1234)),
            text("1234"),
            Value::Array(vec![Value::Null, listener_value(11, "lmstudio")]),
            http_ok(good_api),
        ),
    ];
    for kind in ["timeout", "refused", "nonjson", "oversize", "os", "other"] {
        cases.push(direct_case(
            empty.clone(),
            http_raise(kind),
            direct_listeners.clone(),
        ));
    }
    cases
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn apply_fetch(spec: &Value, calls: &mut i128) -> Result<Value, FetchError> {
    *calls += 1;
    if let Some(kind) = spec.get("raise").and_then(Value::as_str) {
        return Err(match kind {
            "timeout" => FetchError::Timeout,
            "refused" => FetchError::Refused,
            "nonjson" => FetchError::NonJson,
            "oversize" => FetchError::Oversize,
            "os" => FetchError::Os,
            _ => FetchError::Other,
        });
    }
    Ok(spec.get("ok").cloned().unwrap_or(Value::Null))
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn run_case(case: &Value) -> Value {
    let sampled = match case.get("sampled") {
        Some(Value::Float(value)) => *value,
        Some(Value::Integer(lexeme)) => lexeme.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    let mut sources = Vec::new();
    let mut models = case.get("models").cloned().unwrap_or(Value::object(vec![]));
    let status = match case.get("status") {
        Some(Value::Null) | None => None,
        Some(value) => Some(value),
    };
    let env_owned = case.get("env").and_then(Value::as_str).map(str::to_string);
    let mut pending = Vec::new();
    if let Some(Value::Array(items)) = case.get("listeners") {
        for item in items {
            pending.push(match item {
                Value::Null => None,
                other => Some(other.clone()),
            });
        }
    }
    let mut listener_calls = 0_i128;
    let mut http_calls = 0_i128;
    let mut listener = |_port: i128| {
        listener_calls += 1;
        if pending.is_empty() {
            None
        } else {
            pending.remove(0)
        }
    };
    let spec = case.get("http").cloned().unwrap_or(Value::Null);
    let mut http = |_endpoint: &Value| apply_fetch(&spec, &mut http_calls);
    collect_lmstudio_inventory(
        sampled,
        &mut sources,
        &mut models,
        status,
        env_owned.as_deref(),
        &mut listener,
        &mut http,
    );
    Value::Array(vec![
        Value::Array(sources),
        models,
        Value::Null,
        Value::integer(listener_calls),
        Value::integer(http_calls),
    ])
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn compare(oracle: &mut Oracle, case: &Value) -> Value {
    let expected = oracle.ask(case);
    let actual = run_case(case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT)
    );
    expected
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn python_marks(case: &Value, answer: &Value) -> (bool, bool, bool, bool, bool) {
    let Value::Array(parts) = answer else {
        return (false, false, false, false, false);
    };
    let mut live = false;
    let mut changed = false;
    let mut timeout = false;
    let mut incomplete = false;
    if let Some(Value::Array(rows)) = parts.first() {
        for row in rows {
            if row.get("state").and_then(Value::as_str) == Some("live") {
                live = true;
            }
            if row
                .get("detail")
                .and_then(Value::as_str)
                .is_some_and(|detail| detail.starts_with("Local listener changed"))
            {
                changed = true;
            }
            if row.get("reasonCode").and_then(Value::as_str) == Some("timeout") {
                timeout = true;
            }
            if row.get("modelsComplete") == Some(&Value::Bool(false)) {
                incomplete = true;
            }
        }
    }
    let before = case.get("models").cloned().unwrap_or(Value::object(vec![]));
    let gained = match parts.get(1) {
        Some(Value::Object(pairs)) => pairs.iter().any(|(key, _)| before.get(key).is_none()),
        _ => false,
    };
    (live, changed, timeout, incomplete, gained)
}

// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn fuzz_case(rng: &mut XorShift64Star) -> Value {
    let sampled = *rng.choice(&[0.5, 1.5, 2.25, 3.5]);
    let env = rng
        .choice(&[
            Value::Null,
            text("0"),
            text("abc"),
            text("70000"),
            text("1234"),
            text("1"),
            text("65535"),
            text("65536"),
            text(""),
        ])
        .clone();
    let endpoint_port = match env.as_str() {
        Some("1") => 1,
        Some("65535") => 65535,
        Some("1234") => 1234,
        _ => 1234,
    };
    let status = if rng.below(5) == 0 {
        Value::Null
    } else {
        let port = if rng.below(2) == 0 { endpoint_port } else { 9 };
        let running = if rng.below(2) == 0 {
            Some(true)
        } else {
            Some(false)
        };
        if rng.below(4) == 0 {
            status_value(running, None)
        } else {
            status_value(running, Some(port))
        }
    };
    let kind = *rng.choice(&["lmstudio", "other"]);
    let second = if rng.below(3) == 0 {
        Value::Null
    } else if rng.below(2) == 0 {
        listener_value(11, kind)
    } else {
        listener_value(19, "other")
    };
    let listeners = Value::Array(vec![listener_value(11, kind), second]);
    let payload = match rng.below(6) {
        0 => listed("id", &["modelA", "modelB"]),
        1 => many_listed("identifier", 2, true),
        2 => Value::object(vec![(
            "models",
            Value::Array(vec![
                Value::object(vec![("id", text("modelA"))]),
                text("bad"),
            ]),
        )]),
        3 => Value::object(vec![("note", text("missing"))]),
        4 => Value::Array(vec![text("nope")]),
        _ => many_listed("id", 257, false),
    };
    let spec = if rng.below(3) == 0 {
        http_raise(rng.choice(&["timeout", "refused", "nonjson", "oversize", "os", "other"]))
    } else {
        http_ok(payload)
    };
    let models = if rng.below(2) == 0 {
        Value::object(vec![])
    } else {
        Value::object(vec![("modelA", catalog_row("modelA", Some(true)))])
    };
    Value::object(vec![
        ("fn", text("inventory")),
        ("sampled", Value::Float(sampled)),
        ("models", models),
        ("status", status),
        ("env", env),
        ("listeners", listeners),
        ("http", spec),
    ])
}

#[test]
// telemetry.py: def _collect_lmstudio_inventory(sampled: float, sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None
fn collect_lmstudio_inventory_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_inventory_collect.pyfragment"));
    let mut live = false;
    let mut changed = false;
    let mut timeout = false;
    let mut incomplete = false;
    let mut gained = false;
    for case in fixed_cases() {
        let answer = compare(&mut oracle, &case);
        let (saw_live, saw_changed, saw_timeout, saw_incomplete, saw_gained) =
            python_marks(&case, &answer);
        live |= saw_live;
        changed |= saw_changed;
        timeout |= saw_timeout;
        incomplete |= saw_incomplete;
        gained |= saw_gained;
    }
    assert!(live);
    assert!(changed);
    assert!(timeout);
    assert!(incomplete);
    assert!(gained);
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        compare(&mut oracle, &fuzz_case(&mut rng));
    }
}
