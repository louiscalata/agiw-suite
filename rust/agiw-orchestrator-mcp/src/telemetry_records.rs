use crate::json::{self, Parsed, Value};
use std::collections::HashSet;

pub const MAX_EXACT_INT: i128 = (1i128 << 53) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TelemetryError(pub &'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LimitScan {
    Value,
    Invalid,
    Refused,
}

struct JsonLimitScanner<'a> {
    chars: &'a [char],
    index: usize,
}

impl JsonLimitScanner<'_> {
    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn skip_whitespace(&mut self) {
        while self
            .chars
            .get(self.index)
            .is_some_and(|character| matches!(character, ' ' | '\t' | '\n' | '\r'))
        {
            self.index += 1;
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn literal(&mut self, literal: &str) -> bool {
        let wanted: Vec<char> = literal.chars().collect();
        let end = self.index + wanted.len();
        if self.chars.get(self.index..end) == Some(wanted.as_slice()) {
            self.index = end;
            true
        } else {
            false
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn string(&mut self) -> LimitScan {
        loop {
            let Some(character) = self.chars.get(self.index).copied() else {
                return LimitScan::Invalid;
            };
            self.index += 1;
            match character {
                '"' => return LimitScan::Value,
                '\\' => {
                    let Some(escape) = self.chars.get(self.index).copied() else {
                        return LimitScan::Invalid;
                    };
                    self.index += 1;
                    if escape == 'u' {
                        let end = self.index + 4;
                        if self
                            .chars
                            .get(self.index..end)
                            .is_none_or(|digits| !digits.iter().all(char::is_ascii_hexdigit))
                        {
                            return LimitScan::Invalid;
                        }
                        self.index = end;
                    } else if !matches!(escape, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') {
                        return LimitScan::Invalid;
                    }
                }
                character if (character as u32) < 0x20 => return LimitScan::Invalid,
                _ => {}
            }
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn number(&mut self) -> LimitScan {
        if self.chars.get(self.index) == Some(&'-') {
            self.index += 1;
        }
        let start = self.index;
        let Some(first) = self.chars.get(self.index).copied() else {
            return LimitScan::Invalid;
        };
        if first == '0' {
            self.index += 1;
        } else if ('1'..='9').contains(&first) {
            while self.chars.get(self.index).is_some_and(char::is_ascii_digit) {
                self.index += 1;
            }
        } else {
            return LimitScan::Invalid;
        }
        let integer_digits = self.index - start;
        let mut float = false;
        if self.chars.get(self.index) == Some(&'.')
            && self
                .chars
                .get(self.index + 1)
                .is_some_and(char::is_ascii_digit)
        {
            float = true;
            self.index += 1;
            while self.chars.get(self.index).is_some_and(char::is_ascii_digit) {
                self.index += 1;
            }
        }
        if matches!(self.chars.get(self.index), Some('e' | 'E')) {
            let mut cursor = self.index + 1;
            if matches!(self.chars.get(cursor), Some('+' | '-')) {
                cursor += 1;
            }
            if self.chars.get(cursor).is_some_and(char::is_ascii_digit) {
                float = true;
                self.index = cursor + 1;
                while self.chars.get(self.index).is_some_and(char::is_ascii_digit) {
                    self.index += 1;
                }
            }
        }
        if !float && integer_digits > json::INT_MAX_STR_DIGITS {
            LimitScan::Refused
        } else {
            LimitScan::Value
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn value(&mut self, depth: usize) -> LimitScan {
        let Some(character) = self.chars.get(self.index).copied() else {
            return LimitScan::Invalid;
        };
        match character {
            '"' => {
                self.index += 1;
                self.string()
            }
            '{' => {
                self.index += 1;
                self.object(depth + 1)
            }
            '[' => {
                self.index += 1;
                self.array(depth + 1)
            }
            'n' if self.literal("null") => LimitScan::Value,
            't' if self.literal("true") => LimitScan::Value,
            'f' if self.literal("false") => LimitScan::Value,
            'N' if self.literal("NaN") => LimitScan::Refused,
            'I' if self.literal("Infinity") => LimitScan::Refused,
            '-' if self
                .chars
                .get(self.index..self.index + 9)
                .is_some_and(|text| text.iter().copied().eq("-Infinity".chars())) =>
            {
                self.index += 9;
                LimitScan::Refused
            }
            '-' | '0'..='9' => self.number(),
            _ => LimitScan::Invalid,
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn array(&mut self, depth: usize) -> LimitScan {
        if depth > json::DEPTH_LIMIT {
            return LimitScan::Invalid;
        }
        self.skip_whitespace();
        if self.chars.get(self.index) == Some(&']') {
            self.index += 1;
            return LimitScan::Value;
        }
        loop {
            match self.value(depth) {
                LimitScan::Value => {}
                other => return other,
            }
            self.skip_whitespace();
            match self.chars.get(self.index) {
                Some(']') => {
                    self.index += 1;
                    return LimitScan::Value;
                }
                Some(',') => {
                    self.index += 1;
                    self.skip_whitespace();
                }
                _ => return LimitScan::Invalid,
            }
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn object(&mut self, depth: usize) -> LimitScan {
        if depth > json::DEPTH_LIMIT {
            return LimitScan::Invalid;
        }
        self.skip_whitespace();
        if self.chars.get(self.index) == Some(&'}') {
            self.index += 1;
            return LimitScan::Value;
        }
        let mut keys = HashSet::new();
        let mut duplicate = false;
        loop {
            if self.chars.get(self.index) != Some(&'"') {
                return LimitScan::Invalid;
            }
            let key_start = self.index;
            self.index += 1;
            if self.string() != LimitScan::Value {
                return LimitScan::Invalid;
            }
            let key_text: String = self.chars[key_start..self.index].iter().collect();
            let Parsed::Value(Value::String(key)) = json::loads(&key_text, json::LOADS) else {
                return LimitScan::Invalid;
            };
            duplicate |= !keys.insert(key);
            self.skip_whitespace();
            if self.chars.get(self.index) != Some(&':') {
                return LimitScan::Invalid;
            }
            self.index += 1;
            self.skip_whitespace();
            match self.value(depth) {
                LimitScan::Value => {}
                other => return other,
            }
            self.skip_whitespace();
            match self.chars.get(self.index) {
                Some('}') => {
                    self.index += 1;
                    return if duplicate {
                        LimitScan::Refused
                    } else {
                        LimitScan::Value
                    };
                }
                Some(',') => {
                    self.index += 1;
                    self.skip_whitespace();
                }
                _ => return LimitScan::Invalid,
            }
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int) -> dict[str, Any]
    fn scan(&mut self) -> LimitScan {
        self.skip_whitespace();
        let result = self.value(0);
        if result != LimitScan::Value {
            return result;
        }
        self.skip_whitespace();
        if self.index == self.chars.len() {
            LimitScan::Value
        } else {
            LimitScan::Invalid
        }
    }
}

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
    if raw.len() > limit {
        return Err(TelemetryError("VALUEERROR"));
    }
    let text = std::str::from_utf8(raw).map_err(|_| TelemetryError("UNICODEDECODEERROR"))?;
    match json::loads(text, json::LOADS_UNIQUE_FINITE) {
        Parsed::Value(value @ Value::Object(_)) => Ok(value),
        Parsed::Value(_) => Err(TelemetryError("VALUEERROR")),
        Parsed::TooDeep => Err(TelemetryError("RECURSIONERROR")),
        Parsed::Invalid => match json::loads(text, json::LOADS) {
            Parsed::Value(_) => Err(TelemetryError("VALUEERROR")),
            Parsed::TooDeep => {
                let chars: Vec<char> = text.chars().collect();
                let mut scanner = JsonLimitScanner {
                    chars: &chars,
                    index: 0,
                };
                if scanner.scan() == LimitScan::Refused {
                    Err(TelemetryError("VALUEERROR"))
                } else {
                    Err(TelemetryError("RECURSIONERROR"))
                }
            }
            Parsed::Invalid => {
                let chars: Vec<char> = text.chars().collect();
                let mut scanner = JsonLimitScanner {
                    chars: &chars,
                    index: 0,
                };
                if scanner.scan() == LimitScan::Refused {
                    Err(TelemetryError("VALUEERROR"))
                } else {
                    Err(TelemetryError("JSONDECODEERROR"))
                }
            }
        },
    }
}

// telemetry_records.py: def _text(value: Any, limit: int = 160) -> str | None
pub fn text(value: Option<&Value>, limit: usize) -> Option<String> {
    let Some(Value::String(candidate)) = value else {
        return None;
    };
    (!candidate.is_empty()
        && candidate.len() <= limit
        && candidate.bytes().all(|byte| (32..=126).contains(&byte)))
    .then(|| candidate.clone())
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
