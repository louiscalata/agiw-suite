use crate::{json::Value, py_int::PyInt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloatError {
    pub code: &'static str,
    pub message: &'static str,
}

// CPython 3.13, Objects/longobject.c: PyLong_AsDouble(v)
pub fn integer_float(digits: &str) -> Result<f64, FloatError> {
    let value = digits.parse::<f64>().unwrap();
    value.is_finite().then_some(value).ok_or(FloatError {
        code: "OVERFLOWERROR",
        message: "int too large to convert to float",
    })
}

// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start)
fn corrected(total: f64, compensation: f64) -> f64 {
    if compensation.is_finite() && compensation != 0.0 {
        total + compensation
    } else {
        total
    }
}

// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start)
pub fn sum<'a>(values: impl IntoIterator<Item = &'a Value>) -> Result<Value, FloatError> {
    enum Total {
        Small(i64),
        Large(PyInt),
        Compensated(f64, f64),
        Plain(f64),
    }
    use Total::*;
    let integer =
        |digits: &str| PyInt::from_digits(digits.starts_with('-'), digits.trim_start_matches('-'));
    let mut total = Small(0);
    for value in values {
        total = match (total, value) {
            (Small(n), Value::Integer(digits)) => {
                match digits.parse::<i64>().ok().and_then(|x| n.checked_add(x)) {
                    Some(next) => Small(next),
                    None => Large(PyInt::from_i128(i128::from(n)).add(&integer(digits))),
                }
            }
            (Large(n), Value::Integer(digits)) => Large(n.add(&integer(digits))),
            (Small(n), Value::Float(x)) => Compensated(n as f64 + x, 0.0),
            (Large(n), Value::Float(x)) => Plain(integer_float(&n.lexeme())? + x),
            (Compensated(n, c), Value::Integer(digits)) => match digits.parse::<i64>() {
                Ok(x) => Compensated(n + x as f64, c),
                Err(_) => Plain(corrected(n, c) + integer_float(digits)?),
            },
            (Compensated(n, c), Value::Float(x)) => {
                let next = n + x;
                let error = if n.abs() >= x.abs() {
                    (n - next) + x
                } else {
                    (x - next) + n
                };
                Compensated(next, c + error)
            }
            (Plain(n), Value::Integer(digits)) => Plain(n + integer_float(digits)?),
            (Plain(n), Value::Float(x)) => Plain(n + x),
            _ => panic!("expected numeric observation"),
        };
    }
    Ok(match total {
        Small(n) => Value::integer(i128::from(n)),
        Large(n) => Value::Integer(n.lexeme()),
        Compensated(n, c) => Value::Float(corrected(n, c)),
        Plain(n) => Value::Float(n),
    })
}

// CPython 3.13, Modules/mathmodule.c: math_fsum_impl(module, seq)
pub fn fsum(values: impl IntoIterator<Item = f64>) -> Result<f64, FloatError> {
    try_fsum(values.into_iter().map(Ok))
}

// CPython 3.13, Modules/mathmodule.c: math_fsum_impl(module, seq)
pub fn try_fsum(
    values: impl IntoIterator<Item = Result<f64, FloatError>>,
) -> Result<f64, FloatError> {
    let mut partials: Vec<f64> = Vec::new();
    let mut special = 0.0;
    let mut infinities = 0.0;
    for value in values {
        let mut x = value?;
        if !x.is_finite() {
            if x.is_infinite() {
                infinities += x;
            }
            special += x;
            partials.clear();
            continue;
        }
        let mut used = 0;
        for i in 0..partials.len() {
            let mut y = partials[i];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let high = x + y;
            if !high.is_finite() {
                return Err(FloatError {
                    code: "OVERFLOWERROR",
                    message: "intermediate overflow in fsum",
                });
            }
            let low = y - (high - x);
            if low != 0.0 {
                partials[used] = low;
                used += 1;
            }
            x = high;
        }
        partials.truncate(used);
        if x != 0.0 {
            partials.push(x);
        }
    }
    if infinities.is_nan() {
        return Err(FloatError {
            code: "VALUEERROR",
            message: "-inf + inf in fsum",
        });
    }
    if special != 0.0 {
        return Ok(special);
    }
    let mut high = partials.pop().unwrap_or(0.0);
    while let Some(y) = partials.pop() {
        let x = high;
        high = x + y;
        let low = y - (high - x);
        if low != 0.0 {
            if partials
                .last()
                .is_some_and(|tail| tail.is_sign_positive() == low.is_sign_positive())
            {
                let rounded = high + low * 2.0;
                if rounded - high == low * 2.0 {
                    high = rounded;
                }
            }
            break;
        }
    }
    Ok(high)
}
