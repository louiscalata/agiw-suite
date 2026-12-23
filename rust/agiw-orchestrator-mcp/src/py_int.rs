use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyInt {
    negative: bool,
    magnitude: String,
}

impl std::fmt::Display for PyInt {
    // CPython 3.13, Objects/longobject.c: static PyObject *long_to_decimal_string(PyObject *aa)
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.lexeme())
    }
}

impl Ord for PyInt {
    // telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(other)
    }
}

impl PartialOrd for PyInt {
    // telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// CPython 3.13, Objects/longobject.c: static int long_compare(PyLongObject *a, PyLongObject *b) on magnitudes
fn compare_magnitude(left: &str, right: &str) -> Ordering {
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *x_add(PyLongObject *a, PyLongObject *b)
fn add_magnitude(left: &str, right: &str) -> String {
    let (mut left, mut right) = (left.bytes().rev(), right.bytes().rev());
    let mut digits = Vec::new();
    let mut carry = 0u8;
    loop {
        let (a, b) = (left.next(), right.next());
        if a.is_none() && b.is_none() {
            break;
        }
        let sum = a.map_or(0, |d| d - b'0') + b.map_or(0, |d| d - b'0') + carry;
        digits.push(b'0' + sum % 10);
        carry = sum / 10;
    }
    if carry > 0 {
        digits.push(b'0' + carry);
    }
    digits.reverse();
    String::from_utf8(digits).expect("ASCII digits")
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *x_sub(PyLongObject *a, PyLongObject *b) with |a| >= |b|
fn subtract_magnitude(left: &str, right: &str) -> String {
    let (mut left, mut right) = (left.bytes().rev(), right.bytes().rev());
    let mut digits = Vec::new();
    let mut borrow = 0i8;
    for a in left.by_ref() {
        let b = right.next().map_or(0, |d| (d - b'0') as i8);
        let mut difference = (a - b'0') as i8 - b - borrow;
        borrow = 0;
        if difference < 0 {
            difference += 10;
            borrow = 1;
        }
        digits.push(b'0' + difference as u8);
    }
    digits.reverse();
    let text = String::from_utf8(digits).expect("ASCII digits");
    let trimmed = text.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

const BASE: u64 = 1_000_000_000;

// CPython 3.13, Objects/longobject.c: static PyObject *long_from_string_base(const char **str, int base, PyLongObject **res) into base 10**9 digits
fn limbs(magnitude: &str) -> Vec<u64> {
    let bytes = magnitude.as_bytes();
    let mut out = Vec::new();
    let mut end = bytes.len();
    while end > 0 {
        let start = end.saturating_sub(9);
        let text = std::str::from_utf8(&bytes[start..end]).expect("ASCII digits");
        out.push(text.parse::<u64>().expect("digits"));
        end = start;
    }
    trim(&mut out);
    out
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *long_normalize(PyLongObject *v)
fn trim(limbs: &mut Vec<u64>) {
    while limbs.len() > 1 && *limbs.last().expect("limb") == 0 {
        limbs.pop();
    }
    if limbs.is_empty() {
        limbs.push(0);
    }
}

// CPython 3.13, Objects/longobject.c: static PyObject *long_to_decimal_string(PyObject *aa) from base 10**9 digits
fn decimal(limbs: &[u64]) -> String {
    let mut text = limbs.last().expect("limb").to_string();
    for limb in limbs.iter().rev().skip(1) {
        text.push_str(&format!("{limb:09}"));
    }
    text
}

// CPython 3.13, Objects/longobject.c: static int long_compare(PyLongObject *a, PyLongObject *b) on base 10**9 digits
fn compare_limbs(left: &[u64], right: &[u64]) -> Ordering {
    left.len()
        .cmp(&right.len())
        .then_with(|| left.iter().rev().cmp(right.iter().rev()))
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *x_mul(PyLongObject *a, PyLongObject *b)
fn multiply_limbs(left: &[u64], right: &[u64]) -> Vec<u64> {
    let mut out = vec![0u64; left.len() + right.len()];
    for (i, a) in left.iter().enumerate() {
        let mut carry = 0u64;
        for (j, b) in right.iter().enumerate() {
            let total = out[i + j] + a * b + carry;
            out[i + j] = total % BASE;
            carry = total / BASE;
        }
        let mut k = i + right.len();
        while carry > 0 {
            let total = out[k] + carry;
            out[k] = total % BASE;
            carry = total / BASE;
            k += 1;
        }
    }
    trim(&mut out);
    out
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *x_sub(PyLongObject *a, PyLongObject *b) on base 10**9 digits with |a| >= |b|
fn subtract_limbs(left: &[u64], right: &[u64]) -> Vec<u64> {
    let mut out = Vec::with_capacity(left.len());
    let mut borrow = 0u64;
    for (i, a) in left.iter().enumerate() {
        let b = right.get(i).copied().unwrap_or(0) + borrow;
        if *a >= b {
            out.push(a - b);
            borrow = 0;
        } else {
            out.push(a + BASE - b);
            borrow = 1;
        }
    }
    assert_eq!(borrow, 0, "subtrahend exceeds minuend");
    trim(&mut out);
    out
}

// CPython 3.13, Objects/longobject.c: static PyLongObject *x_divrem(PyLongObject *v1, PyLongObject *w1, PyLongObject **prem)
fn divrem_limbs(dividend: &[u64], divisor: &[u64]) -> (Vec<u64>, Vec<u64>) {
    assert!(divisor != [0], "integer division or modulo by zero");
    let mut quotient = vec![0u64; dividend.len()];
    let mut remainder = vec![0u64];
    for (index, limb) in dividend.iter().enumerate().rev() {
        remainder.insert(0, *limb);
        trim(&mut remainder);
        let (mut low, mut high) = (0u64, BASE - 1);
        while low < high {
            let middle = (low + high).div_ceil(2);
            if compare_limbs(&multiply_limbs(divisor, &[middle]), &remainder) == Ordering::Greater {
                high = middle - 1;
            } else {
                low = middle;
            }
        }
        quotient[index] = low;
        remainder = subtract_limbs(&remainder, &multiply_limbs(divisor, &[low]));
    }
    trim(&mut quotient);
    (quotient, remainder)
}

impl PyInt {
    // CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromString(const char *str, char **pend, int base) with base 10 digits
    pub fn from_digits(negative: bool, digits: &str) -> PyInt {
        assert!(digits.bytes().all(|b| b.is_ascii_digit()), "decimal digits");
        let trimmed = digits.trim_start_matches('0');
        let magnitude = if trimmed.is_empty() { "0" } else { trimmed }.to_string();
        PyInt {
            negative: negative && magnitude != "0",
            magnitude,
        }
    }

    // CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromLongLong(long long ival)
    pub fn from_i128(value: i128) -> PyInt {
        PyInt::from_digits(value < 0, &value.unsigned_abs().to_string())
    }

    // CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromDouble(double dval) on a finite value
    pub fn from_f64(value: f64) -> PyInt {
        assert!(value.is_finite(), "finite float");
        let (digits, decpt) = crate::json::exact_digits(value);
        let whole = if decpt <= 0 {
            "0".to_string()
        } else {
            let count = decpt as usize;
            if count <= digits.len() {
                digits[..count].to_string()
            } else {
                digits.clone() + &"0".repeat(count - digits.len())
            }
        };
        PyInt::from_digits(value < 0.0, &whole)
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_add(PyLongObject *a, PyLongObject *b)
    pub fn add(&self, other: &PyInt) -> PyInt {
        if self.negative == other.negative {
            return PyInt::from_digits(
                self.negative,
                &add_magnitude(&self.magnitude, &other.magnitude),
            );
        }
        match compare_magnitude(&self.magnitude, &other.magnitude) {
            Ordering::Less => PyInt::from_digits(
                other.negative,
                &subtract_magnitude(&other.magnitude, &self.magnitude),
            ),
            _ => PyInt::from_digits(
                self.negative,
                &subtract_magnitude(&self.magnitude, &other.magnitude),
            ),
        }
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_neg(PyLongObject *v)
    pub fn neg(&self) -> PyInt {
        PyInt::from_digits(!self.negative, &self.magnitude)
    }

    // CPython 3.13, Objects/longobject.c: static int long_bool(PyLongObject *v)
    pub fn is_zero(&self) -> bool {
        self.magnitude == "0"
    }

    // CPython 3.13, Objects/longobject.c: _PyLong_IsNegative(const PyLongObject *op)
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_richcompare(PyObject *self, PyObject *other, int op)
    pub fn compare(&self, other: &PyInt) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => compare_magnitude(&self.magnitude, &other.magnitude),
            (true, true) => compare_magnitude(&other.magnitude, &self.magnitude),
        }
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_sub(PyLongObject *a, PyLongObject *b)
    pub fn sub(&self, other: &PyInt) -> PyInt {
        self.add(&other.neg())
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_mul(PyLongObject *a, PyLongObject *b)
    pub fn mul(&self, other: &PyInt) -> PyInt {
        let product = multiply_limbs(&limbs(&self.magnitude), &limbs(&other.magnitude));
        PyInt::from_digits(self.negative != other.negative, &decimal(&product))
    }

    // CPython 3.13, Objects/longobject.c: static int l_divmod(PyLongObject *v, PyLongObject *w, PyLongObject **pdiv, PyLongObject **pmod)
    pub fn divmod(&self, other: &PyInt) -> (PyInt, PyInt) {
        let (quotient, remainder) = divrem_limbs(&limbs(&self.magnitude), &limbs(&other.magnitude));
        let quotient = PyInt::from_digits(self.negative != other.negative, &decimal(&quotient));
        let remainder = PyInt::from_digits(self.negative, &decimal(&remainder));
        if !remainder.is_zero() && remainder.negative != other.negative {
            (quotient.sub(&PyInt::from_i128(1)), remainder.add(other))
        } else {
            (quotient, remainder)
        }
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_pow(PyObject *v, PyObject *w, PyObject *x) with a non-negative exponent
    pub fn pow(&self, exponent: u64) -> PyInt {
        let mut result = PyInt::from_i128(1);
        let mut base = self.clone();
        let mut exponent = exponent;
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = result.mul(&base);
            }
            exponent >>= 1;
            if exponent > 0 {
                base = base.mul(&base);
            }
        }
        result
    }

    // CPython 3.13, Objects/longobject.c: PyObject *_PyLong_GCD(PyObject *aarg, PyObject *barg)
    pub fn gcd(&self, other: &PyInt) -> PyInt {
        let (mut a, mut b) = (self.abs(), other.abs());
        while !b.is_zero() {
            let (_, remainder) = a.divmod(&b);
            a = b;
            b = remainder;
        }
        a
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_abs(PyLongObject *v)
    pub fn abs(&self) -> PyInt {
        PyInt::from_digits(false, &self.magnitude)
    }

    // CPython 3.13, Modules/mathmodule.c: static PyObject *math_comb_impl(PyObject *module, PyObject *n, PyObject *k) for 0 <= k <= n
    pub fn comb(n: u64, k: u64) -> PyInt {
        if k > n {
            return PyInt::from_i128(0);
        }
        let k = k.min(n - k);
        let mut result = PyInt::from_i128(1);
        for i in 0..k {
            result = result
                .mul(&PyInt::from_i128(i128::from(n - i)))
                .divmod(&PyInt::from_i128(i128::from(i + 1)))
                .0;
        }
        result
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_true_divide(PyObject *v, PyObject *w)
    pub fn true_divide(&self, other: &PyInt) -> Option<f64> {
        assert!(!other.is_zero(), "division by zero");
        let negative = self.negative != other.negative;
        let (a, b) = (self.abs(), other.abs());
        if a.is_zero() {
            return Some(if negative { -0.0 } else { 0.0 });
        }
        let bits = |value: &PyInt| -> i64 {
            let mut count = 0i64;
            let mut power = PyInt::from_i128(1);
            while power.compare(value) != Ordering::Greater {
                power = power.mul(&PyInt::from_i128(2));
                count += 1;
            }
            count
        };
        let shift = 55 - (bits(&a) - bits(&b));
        let two = PyInt::from_i128(2);
        let (numerator, denominator) = if shift >= 0 {
            (a.mul(&two.pow(shift as u64)), b)
        } else {
            (a, b.mul(&two.pow(shift.unsigned_abs())))
        };
        let (quotient, remainder) = numerator.divmod(&denominator);
        let mut q: u64 = quotient.magnitude.parse().expect("quotient fits 57 bits");
        let exponent = -shift;
        let q_bits = 64 - i64::from(q.leading_zeros());
        let lowest = (q_bits + exponent - 1 - 52).max(-1074);
        let drop = (lowest - exponent).max(0);
        let sticky = !remainder.is_zero();
        if drop >= 64 {
            q = 0;
        } else if drop > 0 {
            let mask = (1u64 << drop) - 1;
            let half = 1u64 << (drop - 1);
            let rest = q & mask;
            q >>= drop;
            if rest > half || (rest == half && (sticky || q & 1 == 1)) {
                q += 1;
            }
        }
        let magnitude = (q as f64) * 2f64.powi((exponent + drop) as i32);
        let magnitude = if (exponent + drop) < -1022 {
            (q as f64) * 2f64.powi(-1022) * 2f64.powi((exponent + drop + 1022) as i32)
        } else {
            magnitude
        };
        if magnitude.is_infinite() {
            return None;
        }
        Some(if negative { -magnitude } else { magnitude })
    }

    // CPython 3.13, Objects/longobject.c: static PyObject *long_to_decimal_string(PyObject *aa)
    pub fn lexeme(&self) -> String {
        if self.negative {
            format!("-{}", self.magnitude)
        } else {
            self.magnitude.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_like_python() {
        let big = PyInt::from_digits(false, "1000000000000000000000000000000000000000");
        assert_eq!(
            big.add(&PyInt::from_i128(-1)).lexeme(),
            "999999999999999999999999999999999999999"
        );
        assert_eq!(PyInt::from_i128(-5).add(&PyInt::from_i128(5)).lexeme(), "0");
        assert_eq!(
            PyInt::from_i128(-5).add(&PyInt::from_i128(3)).lexeme(),
            "-2"
        );
        assert_eq!(
            PyInt::from_f64(1e39).lexeme(),
            "999999999999999939709166371603178586112"
        );
        assert_eq!(PyInt::from_f64(-2.9).lexeme(), "-2");
        assert_eq!(PyInt::from_f64(0.5).lexeme(), "0");
        assert_eq!(PyInt::from_digits(true, "000").lexeme(), "0");
    }

    #[test]
    fn true_divide_rounds_like_python() {
        let int = PyInt::from_i128;
        let two = int(2);
        let one = int(1);
        let p = |e: u64| two.pow(e);
        let cases: [(PyInt, PyInt, Option<f64>); 13] = [
            (p(53).add(&one), one.clone(), Some(9007199254740992.0)),
            (p(53).add(&int(3)), one.clone(), Some(9007199254740996.0)),
            (p(54).add(&int(2)), one.clone(), Some(1.8014398509481984e16)),
            (p(54).add(&int(6)), one.clone(), Some(1.801439850948199e16)),
            (int(1), int(3), Some(0.3333333333333333)),
            (int(-2), int(3), Some(-0.6666666666666666)),
            (
                int(10).pow(400),
                int(3).mul(&int(10).pow(92)),
                Some(3.333333333333333e307),
            ),
            (one.clone(), p(1074), Some(5e-324)),
            (int(3), p(1075), Some(1e-323)),
            (one.clone(), p(1075), Some(0.0)),
            (one.clone(), p(1075).sub(&one), Some(5e-324)),
            (p(1024).sub(&p(970)), one.clone(), None),
            (p(1024).sub(&p(971)), one.clone(), Some(f64::MAX)),
        ];
        for (a, b, expected) in cases {
            assert_eq!(
                a.true_divide(&b),
                expected,
                "{} / {}",
                a.lexeme(),
                b.lexeme()
            );
        }
    }
}
