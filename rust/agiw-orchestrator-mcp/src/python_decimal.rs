use crate::py_int::PyInt;

const PRECISION: usize = 28;

// CPython 3.13, Lib/_pydecimal.py: def __new__(cls, value="0", context=None) for finite nonnegative numbers
fn coefficient(text: &str) -> (String, i32) {
    let (mantissa, exponent) = text
        .trim_start_matches('-')
        .split_once(['e', 'E'])
        .map_or((text.trim_start_matches('-'), 0), |(m, e)| {
            (m, e.parse::<i32>().expect("decimal exponent"))
        });
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    (
        format!("{whole}{fraction}"),
        fraction.len() as i32 - exponent,
    )
}

// CPython 3.13, Lib/_pydecimal.py: def _round_half_even(self, prec) as used by Decimal._fix
fn round(value: &PyInt, sticky: bool) -> (PyInt, usize) {
    let digits = value.lexeme();
    if digits.len() <= PRECISION {
        return (value.clone(), 0);
    }
    let (kept, discarded) = digits.split_at(PRECISION);
    let mut coefficient = PyInt::from_digits(false, kept);
    let first = discarded.as_bytes()[0];
    let odd = kept.as_bytes()[PRECISION - 1] % 2 == 1;
    if first > b'5' || first == b'5' && (odd || sticky || discarded[1..].bytes().any(|d| d != b'0'))
    {
        coefficient = coefficient.add(&PyInt::from_i128(1));
    }
    (coefficient, discarded.len())
}

// eci_fast_check.py: def normalized(raw, chance) using Decimal subtraction and division
pub fn normalized(raw: &str, chance: &str) -> f64 {
    let (p, ps) = coefficient(raw);
    let (c, cs) = coefficient(chance);
    let scale = ps.max(cs).max(0);
    let scaled = |digits: &str, places| {
        PyInt::from_digits(
            false,
            &format!("{digits}{}", "0".repeat((scale - places) as usize)),
        )
    };
    let p = scaled(&p, ps);
    let c = scaled(&c, cs);
    if !p.compare(&c).is_gt() {
        return 0.0;
    }
    let (a, ae) = round(&p.sub(&c), false);
    let (b, be) = round(&scaled("1", 0).sub(&c), false);
    let shift = PRECISION + 1 + b.lexeme().len() - a.lexeme().len();
    let (quotient, remainder) = a.mul(&PyInt::from_i128(10).pow(shift as u64)).divmod(&b);
    let (result, dropped) = round(&quotient, !remainder.is_zero());
    let exponent = (ae + dropped) as i64 - (be + shift) as i64;
    format!("{}e{exponent}", result.lexeme())
        .parse::<f64>()
        .expect("finite decimal")
        .min(1.0)
}
