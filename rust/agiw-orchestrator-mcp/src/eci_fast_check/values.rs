use crate::fraction::Fraction;
use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::python_sum::{integer_float, FloatError};

// eci_fast_check.py: def population(rows) using row.get("id")
pub fn get<'a, K: ?Sized>(value: &'a Value, key: &K) -> &'a Value
where
    json::PyStr: PartialEq<K>,
{
    value.get(key).unwrap_or(const { &Value::Null })
}

// eci_fast_check.py: def population(rows) using row["id"]
pub fn at<'a, K: ?Sized>(value: &'a Value, key: &K) -> &'a Value
where
    json::PyStr: PartialEq<K>,
{
    value.get(key).expect("KeyError")
}

// eci_fast_check.py: def string(value, nullable=False)
pub fn pytext(value: &Value) -> &json::PyStr {
    value.as_pystr().expect("TypeError")
}

// eci_fast_check.py: def sha(value, nullable=False)
pub fn text(value: &Value) -> &str {
    pytext(value).as_str().expect("validated UTF-8 string")
}

// eci_fast_check.py: def population(rows)
pub fn array(value: &Value) -> &[Value] {
    let Value::Array(v) = value else {
        panic!("TypeError")
    };
    v
}

// eci_fast_check.py: def fields(value, names)
pub fn pairs(value: &Value) -> &[(json::PyStr, Value)] {
    let Value::Object(v) = value else {
        panic!("TypeError")
    };
    v
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
pub fn s(value: impl Into<json::PyStr>) -> Value {
    Value::string(value)
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
pub fn num(value: usize) -> Value {
    Value::integer(value as i128)
}

// eci_fast_check.py: def numeric(value, low=0, high=None, nullable=False, integer=False)
pub fn int(value: &Value) -> PyInt {
    let Value::Integer(digits) = value else {
        panic!("TypeError")
    };
    PyInt::from_digits(digits.starts_with('-'), digits.trim_start_matches('-'))
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None) bounding sample sizes
pub fn count(value: &Value) -> usize {
    let Value::Integer(digits) = value else {
        panic!("TypeError")
    };
    digits.parse().unwrap_or(usize::MAX)
}

// eci_fast_check.py: def numeric(value, low=0, high=None, nullable=False, integer=False)
pub fn number(value: &Value) -> Result<f64, FloatError> {
    match value {
        Value::Integer(digits) => integer_float(digits),
        Value::Float(v) => Ok(*v),
        _ => panic!("TypeError"),
    }
}

// eci_fast_check.py: def validate_record(record, _seen=()) using Fraction(str(value))
pub fn frac(value: &Value) -> Fraction {
    try_frac(value).expect("validated decimal")
}

// eci_fast_check.py: def run_check(plan, datasets, answer, **kwargs) using Fraction(str(clock()))
pub(super) fn try_frac(value: &Value) -> super::EciResult<Fraction> {
    match value {
        Value::Integer(_) => Ok(Fraction::from_int(int(value))),
        Value::Float(v) => Ok(json::float_repr(*v).parse().unwrap()),
        Value::String(v) => v.as_str().and_then(|raw| raw.parse().ok()).ok_or_else(|| {
            super::ValidationError(
                format!(
                    "Invalid literal for Fraction: {}",
                    crate::python_str::repr(v)
                ),
                "VALUEERROR",
            )
        }),
        _ => panic!("TypeError"),
    }
}

// eci_fast_check.py: def baseline_outcomes(record)
pub fn subset(value: &Value, keys: &str) -> Value {
    Value::object(
        keys.split_ascii_whitespace()
            .map(|key| (key, at(value, key).clone()))
            .collect(),
    )
}

// eci_fast_check.py: def validate_record(record, _seen=())
pub fn without(value: &Value, keys: &str) -> Value {
    match value {
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .filter(|(key, _)| !keys.split_ascii_whitespace().any(|k| k == key))
                .cloned()
                .collect(),
        ),
        _ => value.clone(),
    }
}
