use crate::json::{self, Value};
use crate::python_str::{decimal_value, splitlines};
use crate::telemetry_records::{finite, TelemetryError};
use std::collections::HashSet;
use std::path::Path;

const NON_DECIMAL_DIGIT_RANGES: [(u32, u32); 20] = [
    (0xB2, 0xB3),
    (0xB9, 0xB9),
    (0x1369, 0x1371),
    (0x19DA, 0x19DA),
    (0x2070, 0x2070),
    (0x2074, 0x2079),
    (0x2080, 0x2089),
    (0x2460, 0x2468),
    (0x2474, 0x247C),
    (0x2488, 0x2490),
    (0x24EA, 0x24EA),
    (0x24F5, 0x24FD),
    (0x24FF, 0x24FF),
    (0x2776, 0x277E),
    (0x2780, 0x2788),
    (0x278A, 0x2792),
    (0x10A40, 0x10A43),
    (0x10E60, 0x10E68),
    (0x11052, 0x1105A),
    (0x1F100, 0x1F10A),
];

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False) -> tuple[str, float, float] | None
pub fn valid_active_route(active: &Value, per_run: bool) -> Option<(String, f64, f64)> {
    let Value::Object(pairs) = active else {
        panic!("active route annotation violated")
    };
    let keys: HashSet<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    let mut base: HashSet<&str> = [
        "schemaVersion",
        "runId",
        "inputSha256",
        "stage",
        "checkpoint",
        "startedUnix",
    ]
    .into_iter()
    .collect();
    if per_run {
        let Some(Value::Object(lock)) = active.get("runLock") else {
            return None;
        };
        let lock_keys: HashSet<&str> = lock.iter().map(|(key, _)| key.as_str()).collect();
        if lock_keys != HashSet::from(["dev", "ino"])
            || ["dev", "ino"].into_iter().any(|key| {
                !matches!(active.get("runLock").and_then(|value| value.get(key)), Some(Value::Integer(lexeme)) if !lexeme.starts_with('-'))
            })
        {
            return None;
        }
        base.insert("runLock");
    }
    if active.get("schemaVersion") != Some(&Value::integer(1)) {
        return None;
    }
    let Some(Value::String(run_id)) = active.get("runId") else {
        return None;
    };
    let run_bytes = run_id.as_bytes();
    if !(1..=80).contains(&run_bytes.len())
        || !run_bytes[0].is_ascii_alphanumeric()
        || !run_bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    {
        return None;
    }
    let Some(Value::String(digest)) = active.get("inputSha256") else {
        return None;
    };
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let Some(Value::String(stage)) = active.get("stage") else {
        return None;
    };
    let stage_bytes = stage.as_bytes();
    if !(1..=64).contains(&stage_bytes.len())
        || !stage_bytes[0].is_ascii_alphabetic()
        || !stage_bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    {
        return None;
    }
    let started_value = active.get("startedUnix")?;
    if !finite(started_value) {
        return None;
    }
    let started = match started_value {
        Value::Float(number) => *number,
        Value::Integer(lexeme) => lexeme.parse::<i128>().expect("finite integer") as f64,
        _ => unreachable!("finite accepts only numbers"),
    };
    match active.get("checkpoint") {
        Some(Value::Null) => {
            if keys != base || stage != "started" {
                return None;
            }
            Some((run_id.clone(), started, started))
        }
        Some(checkpoint @ Value::Object(checkpoint_pairs)) => {
            let mut expected = base;
            expected.insert("sequence");
            if keys != expected {
                return None;
            }
            let Some(sequence @ Value::Integer(sequence_lexeme)) = active.get("sequence") else {
                return None;
            };
            if sequence_lexeme.starts_with('-') || sequence_lexeme == "0" {
                return None;
            }
            let checkpoint_keys: HashSet<&str> = checkpoint_pairs
                .iter()
                .map(|(key, _)| key.as_str())
                .collect();
            if checkpoint_keys
                != HashSet::from([
                    "schemaVersion",
                    "runId",
                    "inputSha256",
                    "sequence",
                    "stage",
                    "evidence",
                    "recordedUnix",
                ])
                || checkpoint.get("schemaVersion") != Some(&Value::integer(1))
                || checkpoint.get("runId") != active.get("runId")
                || checkpoint.get("inputSha256") != active.get("inputSha256")
                || checkpoint.get("stage") != active.get("stage")
                || checkpoint.get("sequence") != Some(sequence)
                || !matches!(checkpoint.get("evidence"), Some(Value::Object(_)))
            {
                return None;
            }
            let recorded_value = checkpoint.get("recordedUnix")?;
            if !finite(recorded_value) {
                return None;
            }
            let recorded = match recorded_value {
                Value::Float(number) => *number,
                Value::Integer(lexeme) => lexeme.parse::<i128>().expect("finite integer") as f64,
                _ => unreachable!("finite accepts only numbers"),
            };
            Some((run_id.clone(), started, recorded))
        }
        Some(_) | None => None,
    }
}

// telemetry.py: def _parse_lsof(listing: str) -> list[tuple[int, str, str]]
pub fn parse_lsof(listing: &str) -> Result<Value, TelemetryError> {
    let mut rows = Vec::new();
    let mut pid: Option<String> = None;
    let mut access: Option<String> = None;
    for line in splitlines(listing) {
        if let Some(rest) = line.strip_prefix('p') {
            let digit_only = !rest.is_empty()
                && rest.chars().all(|character| {
                    let code = character as u32;
                    decimal_value(character).is_some()
                        || NON_DECIMAL_DIGIT_RANGES
                            .iter()
                            .any(|(low, high)| *low <= code && code <= *high)
                });
            if digit_only {
                if rest.chars().count() > json::INT_MAX_STR_DIGITS
                    || rest
                        .chars()
                        .any(|character| decimal_value(character).is_none())
                {
                    return Err(TelemetryError("VALUEERROR"));
                }
                let digits: String = rest
                    .chars()
                    .map(|character| {
                        char::from_digit(decimal_value(character).expect("decimal digit"), 10)
                            .expect("base ten digit")
                    })
                    .collect();
                let normalized = digits.trim_start_matches('0');
                pid = Some(if normalized.is_empty() {
                    "0".to_string()
                } else {
                    normalized.to_string()
                });
            } else {
                pid = None;
            }
            access = None;
        } else if line.starts_with('f') {
            access = None;
        } else if let Some(rest) = line.strip_prefix('a') {
            access = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix('n') {
            if let Some(pid) = &pid {
                rows.push(Value::Array(vec![
                    Value::Integer(pid.clone()),
                    Value::String(access.clone().unwrap_or_default()),
                    Value::String(rest.to_string()),
                ]));
            }
        }
    }
    Ok(Value::Array(rows))
}

// telemetry.py: def _router_work_argv(args: list[str]) -> bool
pub fn router_work_argv(args: &[String], router_script: &str) -> bool {
    if args.len() != 5 {
        return false;
    }
    let interpreter = &args[0];
    let path = Path::new(interpreter);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let framework = name == "Python"
        && interpreter.ends_with("/Python.app/Contents/MacOS/Python")
        && path.components().any(|component| {
            matches!(
                component.as_os_str().to_str(),
                Some("Python.framework" | "Python3.framework")
            )
        });
    let interpreter_ok = framework
        || matches!(
            name,
            "python3" | "python3.14" | "python3.13" | "python3.12" | "python3.11" | "python3.10"
        );
    interpreter_ok
        && args[1] == "-I"
        && args[2] == "-B"
        && args[3] == router_script
        && matches!(args[4].as_str(), "work" | "feedback")
}

// telemetry.py: def _afm_source(afm: dict[str, Any]) -> dict[str, Any]
pub fn afm_source(afm: &Value) -> Value {
    let Some(Value::String(state)) = afm.get("state") else {
        panic!("afm state is text")
    };
    let executable = state == "executable";
    Value::object(vec![
        ("id", Value::string("afm-executable")),
        ("label", Value::string("Apple Foundation Models adapter")),
        (
            "state",
            Value::string(if executable { "live" } else { "unavailable" }),
        ),
        ("ageSeconds", Value::Float(0.0)),
        (
            "detail",
            Value::String(if executable {
                "Adapter executable metadata sampled on this Mac; inference not tested".to_string()
            } else {
                format!("Adapter {state}; inference not tested")
            }),
        ),
    ])
}

// telemetry.py: def _windows_live_feed(peers: list[dict[str, Any]])
pub fn windows_live_feed(peers: &Value) -> Option<Value> {
    let Value::Array(peers) = peers else {
        panic!("peers annotation violated")
    };
    for entry in peers {
        let Value::Object(_) = entry else {
            panic!("peer annotation violated")
        };
        let source = entry.get("source").expect("peer source");
        let Value::Object(_) = source else {
            panic!("peer source annotation violated")
        };
        let platform = source.get("platform");
        let state = source.get("state");
        if platform == Some(&Value::string("windows"))
            && matches!(state, Some(Value::String(state)) if state == "live" || state == "recorded")
            && entry.get("feed").is_some_and(Value::truthy)
        {
            return entry.get("feed").cloned();
        }
    }
    None
}
