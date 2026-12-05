use serde::Deserialize;
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq)]
pub enum TimestampInput {
    Null,
    Bool(bool),
    Int(String),
    IntSubclass(String),
    Float(String),
    FloatSubclass(String),
    String(String),
    BytesHex(String),
    DateTime {
        value: String,
        timezone: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct Descriptor {
    #[serde(rename = "type")]
    kind: String,
    value: Option<serde_json::Value>,
    timezone: Option<String>,
}

impl TimestampInput {
    pub fn from_json(input: &str) -> Result<Self, serde_json::Error> {
        let raw: serde_json::Value = serde_json::from_str(input)?;
        let desc: Descriptor = serde_json::from_value(raw.clone())?;
        let value = desc.value.unwrap_or(serde_json::Value::Null);
        let string_value = || match &value {
            serde_json::Value::String(s) => s.clone(),
            _ => value.to_string(),
        };
        let numeric_string = || {
            raw.get("value")
                .and_then(serde_json::Value::as_number)
                .map(ToString::to_string)
                .unwrap_or_else(string_value)
        };
        Ok(match desc.kind.as_str() {
            "null" => Self::Null,
            "bool" => Self::Bool(value.as_bool().unwrap_or(false)),
            "int" => Self::Int(string_value()),
            "int-subclass" => Self::IntSubclass(string_value()),
            "float" => Self::Float(numeric_string()),
            "float-subclass" => Self::FloatSubclass(numeric_string()),
            "string" => Self::String(string_value()),
            "bytes-hex" => Self::BytesHex(string_value()),
            "datetime" => Self::DateTime {
                value: string_value(),
                timezone: desc.timezone,
            },
            other => {
                return Err(serde::de::Error::custom(format!(
                    "unknown timestamp input type: {other}"
                )))
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimestampError {
    UnsupportedInputType,
    OutOfRange,
    NonFiniteTimestamp,
    PlatformTimestampError,
}

impl TimestampError {
    pub fn code(self) -> &'static str {
        match self {
            Self::UnsupportedInputType => "unsupported_input_type",
            Self::OutOfRange => "out_of_range",
            Self::NonFiniteTimestamp => "non_finite_timestamp",
            Self::PlatformTimestampError => "platform_timestamp_error",
        }
    }
}

fn number(input: &TimestampInput) -> Result<Numeric, TimestampError> {
    match input {
        TimestampInput::Bool(v) => Ok(Numeric::Integer(if *v { "1" } else { "0" }.to_owned())),
        TimestampInput::Int(v) | TimestampInput::IntSubclass(v) => {
            if v.parse::<i128>().is_err() {
                return Err(TimestampError::OutOfRange);
            }
            Ok(Numeric::Integer(v.clone()))
        }
        TimestampInput::Float(v) | TimestampInput::FloatSubclass(v) => {
            let value = match v.as_str() {
                "nan" => f64::NAN,
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                _ => v.parse::<f64>().map_err(|_| TimestampError::OutOfRange)?,
            };
            if !value.is_finite() {
                Err(TimestampError::NonFiniteTimestamp)
            } else {
                Ok(Numeric::Float(value))
            }
        }
        _ => Err(TimestampError::UnsupportedInputType),
    }
}

enum Numeric {
    Integer(String),
    Float(f64),
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month as u32, day as u32)
}

fn format_parts(
    seconds: i64,
    micros: Option<u32>,
    millis: Option<u32>,
) -> Result<String, TimestampError> {
    let days = seconds.div_euclid(86_400);
    let sod = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if !(1..=9999).contains(&year) {
        return Err(TimestampError::OutOfRange);
    }
    let hour = sod / 3600;
    let minute = sod % 3600 / 60;
    let second = sod % 60;
    let mut out = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
    if let Some(us) = micros {
        if us != 0 {
            let _ = write!(out, ".{us:06}");
        }
    }
    if let Some(ms) = millis {
        let _ = write!(out, ".{ms:03}");
    }
    out.push('Z');
    Ok(out)
}

fn as_f64(n: Numeric) -> Result<f64, TimestampError> {
    match n {
        Numeric::Integer(v) => v.parse::<f64>().map_err(|_| TimestampError::OutOfRange),
        Numeric::Float(v) => Ok(v),
    }
}

pub fn utc_iso(input: &TimestampInput) -> Result<String, TimestampError> {
    let n = number(input)?;
    if let Numeric::Integer(v) = &n {
        let sec = v.parse::<i64>().map_err(|_| TimestampError::OutOfRange)?;
        return format_parts(sec, None, None);
    }
    let t = as_f64(n)?;
    if !t.is_finite() {
        return Err(TimestampError::NonFiniteTimestamp);
    }
    if t < i64::MIN as f64 || t >= -(i64::MIN as f64) {
        return Err(TimestampError::OutOfRange);
    }
    let whole = t.trunc();
    let frac = t - whole;
    let mut seconds = whole as i64;
    let mut us = (frac * 1_000_000.0).round_ties_even() as i64;
    if us >= 1_000_000 {
        seconds += 1;
        us -= 1_000_000;
    } else if us < 0 {
        seconds -= 1;
        us += 1_000_000;
    }
    format_parts(seconds, Some(us as u32), None)
}

pub fn peer_iso(input: &TimestampInput) -> Result<String, TimestampError> {
    let t = as_f64(number(input)?)?;
    if !t.is_finite() {
        return Err(TimestampError::NonFiniteTimestamp);
    }
    if t < i64::MIN as f64 || t >= -(i64::MIN as f64) {
        return Err(TimestampError::OutOfRange);
    }
    let floor = t.floor();
    let seconds = floor as i64;
    let millis = ((t.rem_euclid(1.0)) * 1000.0).trunc() as u32;
    format_parts(seconds, None, Some(millis))
}
