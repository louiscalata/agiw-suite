use crate::fraction::Fraction;
use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::python_sum::{integer_float, FloatError};

// eci_fast_check.py: def population(rows) using row.get("id")
pub fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

// eci_fast_check.py: def population(rows) using row["id"]
pub fn at<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).expect("KeyError")
}

// eci_fast_check.py: def string(value, nullable=False)
pub fn text(value: &Value) -> &str {
    let Value::String(v) = value else {
        panic!("TypeError")
    };
    v
}

// eci_fast_check.py: def population(rows)
pub fn array(value: &Value) -> &[Value] {
    let Value::Array(v) = value else {
        panic!("TypeError")
    };
    v
}

// eci_fast_check.py: def fields(value, names)
pub fn pairs(value: &Value) -> &[(String, Value)] {
    let Value::Object(v) = value else {
        panic!("TypeError")
    };
    v
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
pub fn s(value: &str) -> Value {
    Value::unicode(value)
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
    match value {
        Value::Integer(_) => Fraction::from_int(int(value)),
        Value::Float(v) => json::float_repr(*v).parse().unwrap(),
        Value::String(v) => v.parse().unwrap(),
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
