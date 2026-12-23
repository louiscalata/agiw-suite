use crate::json::{self, Value};

pub const MAX_EXACT_INT: i128 = (1i128 << 53) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TelemetryError(pub &'static str);

// telemetry_records.py: def _finite(value: Any) -> bool
pub fn finite(value: &Value) -> bool {
    match value {
        Value::Float(number) => number.is_finite(),
        Value::Integer(lexeme) => lexeme
            .parse::<i128>()
            .is_ok_and(|number| (-MAX_EXACT_INT..=MAX_EXACT_INT).contains(&number)),
        _ => false,
    }
}

// telemetry_records.py: def _age(value: Any, now: float) -> float | None
pub fn age(value: &Value, now: f64) -> Option<f64> {
    if !finite(value) {
        return None;
    }
    let observed = match value {
        Value::Float(number) => *number,
        Value::Integer(lexeme) => lexeme.parse::<i128>().expect("finite integer") as f64,
        _ => unreachable!("finite accepts only numbers"),
    };
    let result = now - observed;
    if result < 0.0 {
        return None;
    }
    if !result.is_finite() || result == 0.0 || result >= 8_796_093_022_208.0 {
        return Some(result);
    }
    let (digits, decpt) = json::exact_digits(result);
    let kept = decpt + 3;
    if kept >= digits.len() as i64 {
        return Some(result);
    }
    let mut units = if kept <= 0 {
        0u64
    } else {
        digits[..kept as usize]
            .parse::<u64>()
            .expect("bounded decimal prefix")
    };
    if kept >= 0 {
        let discarded = &digits[kept as usize..];
        let first = discarded.as_bytes()[0];
        if first > b'5'
            || first == b'5'
                && (discarded.as_bytes()[1..].iter().any(|digit| *digit != b'0') || units % 2 == 1)
        {
            units += 1;
        }
    }
    Some(units as f64 / 1000.0)
}

// telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
pub fn json_object(raw: &[u8], limit: usize) -> Result<Value, TelemetryError> {
    json_object_with_message(raw, limit).map_err(|(error, _)| error)
}

// telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
pub(crate) fn json_object_with_message(
    raw: &[u8],
    limit: usize,
) -> Result<Value, (TelemetryError, String)> {
    let invalid = || (TelemetryError("VALUEERROR"), String::new());
    if raw.len() > limit {
        return Err(invalid());
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| (TelemetryError("UNICODEDECODEERROR"), String::new()))?;
    match json::decode_with_hooks(text, json::LOADS_UNIQUE_FINITE, 0) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) | Err(("OBJECT_PAIRS_HOOK" | "PARSE_CONSTANT", _)) => Err(invalid()),
        Err((code, message)) => Err((TelemetryError(code), message)),
    }
}

// telemetry_records.py: def _text(value: Any, limit: int = 160) -> str | None
pub fn text(value: Option<&Value>, limit: usize) -> Option<String> {
    let candidate = value?.as_str()?;
    (!candidate.is_empty()
        && candidate.len() <= limit
        && candidate.bytes().all(|byte| (32..=126).contains(&byte)))
    .then(|| candidate.to_owned())
}

// telemetry_records.py: def _integer(value: Any, minimum: int = 0, maximum: int = 2**53 - 1) -> int | None
pub fn integer(value: Option<&Value>, minimum: i128, maximum: i128) -> Option<i128> {
    let Value::Integer(lexeme) = value? else {
        return None;
    };
    let number = lexeme.parse::<i128>().ok()?;
    (minimum <= number && number <= maximum).then_some(number)
}

// telemetry_records.py: def _metadata_label(value: Any, limit: int = 96) -> str | None
pub fn metadata_label(value: Option<&Value>, limit: usize) -> Option<String> {
    let candidate = text(value, limit)?;
    let mut bytes = candidate.bytes();
    if !bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    bytes
        .all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b' ' | b'.' | b'_' | b'+' | b'(' | b')' | b'/' | b'-')
        })
        .then_some(candidate)
}

// telemetry_records.py: def _finite_number(value: Any, minimum: float = 0.0, maximum: float = 1e12) -> float | None
pub fn finite_number(value: &Value, minimum: f64, maximum: f64) -> Option<f64> {
    if !finite(value) {
        return None;
    }
    let number = match value {
        Value::Float(number) => *number,
        Value::Integer(lexeme) => lexeme.parse::<i128>().expect("finite integer") as f64,
        _ => unreachable!("finite accepts only numbers"),
    };
    (minimum <= number && number <= maximum).then_some(number)
}
