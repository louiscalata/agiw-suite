use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyInt {
    negative: bool,
    magnitude: String,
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
            "1000000000000000019884624838656000000000"
        );
        assert_eq!(PyInt::from_f64(-2.9).lexeme(), "-2");
        assert_eq!(PyInt::from_f64(0.5).lexeme(), "0");
        assert_eq!(PyInt::from_digits(true, "000").lexeme(), "0");
    }
}
