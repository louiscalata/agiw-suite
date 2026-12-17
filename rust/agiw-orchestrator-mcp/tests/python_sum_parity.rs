mod eci_support;

use agiw_orchestrator_mcp::{
    eci_fast_check::values::number,
    json::Value,
    python_sum::{fsum, sum, try_fsum, FloatError},
};

#[test]
// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start) and Modules/mathmodule.c: math_fsum_impl(module, seq)
fn observation_totals_and_score_means() {
    let mut seed = 0x93b7_d564_ae22_fa87u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut inputs = vec![
        Value::Array(vec![
            Value::Float(1e16),
            Value::Float(1.0),
            Value::Float(-1e16),
        ]),
        Value::Array(vec![
            Value::Float(1e16),
            Value::Float(1.0),
            Value::Float(1e-16),
        ]),
        Value::Array(vec![
            Value::integer(1),
            Value::Float(1e16),
            Value::Float(1.0),
        ]),
        Value::Array(vec![Value::integer(i128::MAX), Value::integer(i128::MAX)]),
    ];
    for i in 0..2048 {
        inputs.push(Value::Array(
            (0..i % 32)
                .map(|_| {
                    let v = next();
                    match v % 5 {
                        0 => Value::integer(i128::from(v >> 20)),
                        1 => Value::integer(i128::from(v as i64)),
                        2 => Value::Float((v >> 10) as f64 / (1_u64 << 54) as f64),
                        _ => Value::Float(f64::from_bits(v & 0xbfff_ffff_ffff_ffff)),
                    }
                })
                .collect(),
        ));
    }
    for i in 0..2048 {
        inputs.push(Value::Array(
            (0..i % 32)
                .map(|_| {
                    let v = next();
                    match v % 6 {
                        0 => Value::integer(i128::from(v as i64) << 32),
                        1 => Value::integer(i128::from(v as i64)),
                        2 => Value::Float((v as i64) as f64 / 1e14),
                        _ => {
                            let x = f64::from_bits(v);
                            Value::Float(if x.is_finite() { x } else { f64::MAX })
                        }
                    }
                })
                .collect(),
        ));
    }
    check_totals(&inputs);
}

// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start) and Modules/mathmodule.c: math_fsum_impl(module, seq)
fn check_totals(inputs: &[Value]) {
    let expected = eci_support::oracle(
        r#"
import math, struct
def check(items):
    def run(fn):
        try:
            result = fn(items)
        except (OverflowError, ValueError) as exc:
            return [type(exc).__name__.upper(), str(exc)]
        return struct.pack(">d", result).hex() if isinstance(result, float) else result
    return [run(sum), run(math.fsum)]
"#,
        inputs,
    );
    let encoded = |value: Result<Value, FloatError>| match value {
        Ok(Value::Float(n)) => Value::string(format!("{:016x}", n.to_bits())),
        Ok(integer) => integer,
        Err(error) => Value::Array(vec![
            Value::string(error.code),
            Value::string(error.message),
        ]),
    };
    for (input, expected) in inputs.iter().zip(expected) {
        let Value::Array(items) = input else {
            unreachable!()
        };
        let result = if items.iter().all(|v| matches!(v, Value::Float(_))) {
            fsum(items.iter().map(|v| number(v).unwrap()))
        } else {
            try_fsum(items.iter().map(number))
        };
        assert_eq!(
            Value::Array(vec![encoded(sum(items)), encoded(result.map(Value::Float))]),
            expected,
            "{items:?}"
        );
    }
}

#[test]
// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start)
fn large_integer_fallback() {
    let big = Value::integer(10_i128.pow(20));
    let step = Value::Float(5000.0);
    let max = i128::from(i64::MAX);
    let min = i128::from(i64::MIN);
    let mut cases = vec![
        Value::Array(vec![big.clone(), step.clone(), step.clone(), step.clone()]),
        Value::Array(vec![Value::Float(1.0), big, step.clone(), step]),
    ];
    for n in [max, min, max + 1, min - 1] {
        for mut prefix in [vec![], vec![Value::Float(1.0)]] {
            prefix.push(Value::integer(n));
            prefix.extend([
                Value::Float(500.0),
                Value::Float(500.0),
                Value::Float(500.0),
            ]);
            cases.push(Value::Array(prefix));
        }
    }
    cases.push(Value::Array(vec![
        Value::integer(max),
        Value::integer(1),
        Value::integer(min),
        Value::Float(1e16),
        Value::Float(1.0),
        Value::Float(-1e16),
    ]));
    cases.push(Value::Array(vec![
        Value::Float(1e16),
        Value::Float(1.0),
        Value::Float(1.0),
        Value::integer(1_i128 << 63),
        Value::Float(-1e16),
    ]));
    cases.push(Value::Array(vec![
        Value::Float(1e20),
        Value::Float(5000.0),
        Value::Float(5000.0),
        Value::integer(1_i128 << 63),
    ]));
    check_totals(&cases);
}

#[test]
// CPython 3.13, Python/bltinmodule.c: builtin_sum_impl(module, iterable, start)
fn integer_to_float_overflow() {
    let n = Value::Integer(format!("1{}", "0".repeat(308)));
    check_totals(&[
        Value::Array(vec![n.clone(), n.clone(), Value::Float(1.0)]),
        Value::Array(vec![Value::Float(1.0), n.clone(), n]),
        Value::Array(vec![Value::Float(1.0), Value::Integer("9".repeat(310))]),
        Value::Array(vec![
            Value::Float(1e308),
            Value::Float(1e308),
            Value::Integer(format!("1{}", "0".repeat(309))),
        ]),
    ]);
}

#[test]
// CPython 3.13, Modules/mathmodule.c: math_fsum_impl(module, seq)
fn fsum_special_values() {
    let inf = f64::INFINITY;
    let nan = f64::NAN;
    let cases = [
        vec![1e308, 1e308, -1e308],
        vec![-1e308, -1e308],
        vec![inf],
        vec![-inf],
        vec![nan],
        vec![inf, inf],
        vec![inf, -inf],
        vec![inf, -inf, 1e308, 1e308],
        vec![nan, inf, -inf],
        vec![nan, -inf],
        vec![inf, nan],
        vec![nan, 1e308, 1e308],
        vec![1e308, inf, 1e308],
        vec![1.0, -inf, 2.0],
        vec![-0.0],
    ]
    .into_iter()
    .map(|v| Value::Array(v.into_iter().map(Value::Float).collect()))
    .collect::<Vec<_>>();
    check_totals(&cases);
}
