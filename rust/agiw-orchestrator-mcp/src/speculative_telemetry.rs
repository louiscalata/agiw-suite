use crate::eci_fast_check::values::{at, get, s};
use crate::json::Value;
use crate::mem_guard_common::{int_in, number_in};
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
pub fn with_draft_rate(mut fields: Value) -> Value {
    let drafted = at(&fields, "draftN");
    let accepted = at(&fields, "draftNAccepted");
    let rate = match (
        int_in(Some(drafted), 1, i128::from(i32::MAX)),
        int_in(Some(accepted), 0, i128::from(i32::MAX)),
    ) {
        (Some(n), Some(m)) if m <= n => Float(m as f64 / n as f64),
        _ => Null,
    };
    fields.set("draftAcceptanceRate", rate);
    fields
}

// speculative_telemetry.py: def parse_llama_timings(timings)
pub fn parse_llama_timings(timings: &Value) -> Value {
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
    with_draft_rate(fields)
}

// speculative_telemetry.py: def parse_slot_speculative(raw_slot)
pub fn parse_slot_speculative(raw_slot: &Value) -> Value {
    let mut fields = draft_counts(get(raw_slot, "speculative"));
    let counts = draft_counts(raw_slot);
    for key in ["draftN", "draftNAccepted"] {
        if at(&fields, key) == &Null {
            fields.set(key, at(&counts, key).clone());
        }
    }
    with_draft_rate(fields)
}

// speculative_telemetry.py: def normalize_fallback_reason(value)
pub fn normalize_fallback_reason(value: &Value) -> Value {
    match value {
        Value::String(reason) if FALLBACK_REASONS.contains(&reason.as_str()) => s(reason),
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
    let mut fields = with_draft_rate(fields);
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
