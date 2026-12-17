use crate::eci_fast_check::values::{at, get, int, number, s};
use crate::eci_tuning::{ordered, required, Error, Result};
use crate::inference_stats::type_name;
use crate::json::Value;
use crate::mem_guard_common::{int_in, number_in};
use crate::py_int::PyInt;
use std::cmp::Ordering;
use Value::{Float, Null};

pub const FALLBACK_REASONS: [&str; 4] = [
    "disabled",
    "missing_draft",
    "vocab_mismatch",
    "load_failure",
];

// speculative_telemetry.py: def _bounded_number(value, maximum)
pub fn bounded_number(value: &Value, maximum: f64) -> Value {
    number_in(Some(value), 0.0, maximum).map_or(Null, Float)
}

// speculative_telemetry.py: def _speed(value)
pub fn speed(value: &Value) -> Value {
    bounded_number(value, 1e6)
}

// speculative_telemetry.py: def _count(value)
pub fn count(value: &Value) -> Value {
    int_in(Some(value), 0, i128::from(i32::MAX)).map_or(Null, Value::integer)
}

// speculative_telemetry.py: def _first_valid(data, parse, *keys)
pub fn first_valid(data: &Value, parse: impl Fn(&Value) -> Value, keys: &[&str]) -> Value {
    assert!(
        keys.is_empty() || matches!(data, Value::Object(_)),
        "AttributeError: '{}' object has no attribute 'get'",
        type_name(data)
    );
    keys.iter()
        .map(|key| parse(get(data, key)))
        .find(|v| v != &Null)
        .unwrap_or(Null)
}

// speculative_telemetry.py: def _draft_counts(data)
pub fn draft_counts(data: &Value) -> Value {
    Value::object(vec![
        (
            "draftN",
            first_valid(data, count, &["draft_n", "n_draft", "n_drafted"]),
        ),
        (
            "draftNAccepted",
            first_valid(
                data,
                count,
                &["draft_n_accepted", "n_draft_accepted", "n_accepted"],
            ),
        ),
    ])
}

// speculative_telemetry.py: def _with_draft_rate(fields)
fn draft_rate(accepted: &Value, drafted: &Value) -> Result<Value> {
    if !drafted.truthy()
        || accepted == &Null
        || !ordered(accepted, drafted, "<=")?.is_some_and(Ordering::is_le)
    {
        return Ok(Null);
    }
    if matches!(accepted, Value::String(_) | Value::Array(_)) {
        return Err(Error::new(
            "TypeError",
            format!(
                "unsupported operand type(s) for /: '{}' and '{}'",
                type_name(accepted),
                type_name(drafted)
            ),
        ));
    }
    if matches!(accepted, Float(_)) || matches!(drafted, Float(_)) {
        let float = |value: &Value| match value {
            Value::Bool(b) => Ok(f64::from(*b)),
            _ => number(value),
        };
        return Ok(Float(float(accepted)? / float(drafted)?));
    }
    let integer = |value: &Value| match value {
        Value::Bool(b) => PyInt::from_i128(i128::from(*b)),
        _ => int(value),
    };
    integer(accepted)
        .true_divide(&integer(drafted))
        .map(Float)
        .ok_or_else(|| {
            Error::new(
                "OverflowError",
                "integer division result too large for a float",
            )
        })
}

// speculative_telemetry.py: def _with_draft_rate(fields)
pub fn with_draft_rate(mut fields: Value) -> Result<Value> {
    let drafted = required(&fields, "draftN")?;
    let accepted = required(&fields, "draftNAccepted")?;
    fields.set("draftAcceptanceRate", draft_rate(accepted, drafted)?);
    Ok(fields)
}

// speculative_telemetry.py: def parse_llama_timings(timings)
fn dict_or_empty(value: &Value) -> &Value {
    static EMPTY: Value = Value::Object(Vec::new());
    match value {
        Value::Object(_) => value,
        _ => &EMPTY,
    }
}

// speculative_telemetry.py: def parse_llama_timings(timings)
pub fn parse_llama_timings(timings: &Value) -> Value {
    let timings = dict_or_empty(timings);
    let mut fields = Value::object(vec![
        (
            "predictedPerSecond",
            first_valid(
                timings,
                speed,
                &["predicted_per_second", "predictedPerSecond"],
            ),
        ),
        (
            "promptPerSecond",
            first_valid(timings, speed, &["prompt_per_second", "promptPerSecond"]),
        ),
    ]);
    let counts = draft_counts(timings);
    for key in ["draftN", "draftNAccepted"] {
        fields.set(key, at(&counts, key).clone());
    }
    with_draft_rate(fields).expect("validated counts")
}

// speculative_telemetry.py: def parse_slot_speculative(raw_slot)
pub fn parse_slot_speculative(raw_slot: &Value) -> Value {
    let slot = dict_or_empty(raw_slot);
    let mut fields = draft_counts(dict_or_empty(get(slot, "speculative")));
    let counts = draft_counts(slot);
    for key in ["draftN", "draftNAccepted"] {
        if at(&fields, key) == &Null {
            fields.set(key, at(&counts, key).clone());
        }
    }
    with_draft_rate(fields).expect("validated counts")
}

// speculative_telemetry.py: def normalize_fallback_reason(value)
pub fn normalize_fallback_reason(value: &Value) -> Value {
    match value {
        Value::String(reason)
            if reason
                .as_str()
                .is_some_and(|s| FALLBACK_REASONS.contains(&s)) =>
        {
            s(reason)
        }
        _ => Null,
    }
}

// speculative_telemetry.py: def receipt_speculative_fields(*, timings=None, record=None, fallback_reason=None)
pub fn receipt_speculative_fields(
    timings: &Value,
    record: &Value,
    fallback_reason: &Value,
) -> Value {
    let parsed = parse_llama_timings(timings);
    let nested = parse_llama_timings(get(record, "timings"));
    let mut fields = Value::Object(vec![]);
    for key in ["predictedPerSecond", "draftN", "draftNAccepted"] {
        let validate = if key == "predictedPerSecond" {
            speed
        } else {
            count
        };
        let value = [at(&parsed, key), at(&nested, key)]
            .into_iter()
            .find(|v| *v != &Null)
            .cloned()
            .unwrap_or_else(|| validate(get(record, key)));
        fields.set(key, value);
    }
    let mut fields = with_draft_rate(fields).expect("validated counts");
    let drafted = at(&fields, "draftN");
    if drafted != &Value::integer(0) && (drafted == &Null || at(&fields, "draftNAccepted") == &Null)
    {
        fields.set(
            "draftAcceptanceRate",
            bounded_number(get(record, "draftAcceptanceRate"), 1.0),
        );
    }
    let reason = if fallback_reason == &Null {
        get(record, "fallbackReason")
    } else {
        fallback_reason
    };
    fields.set("fallbackReason", normalize_fallback_reason(reason));
    fields
}
