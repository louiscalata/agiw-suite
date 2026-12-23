use crate::py_int::PyInt;
use crate::python_str::{decimal_value, int_digits, isspace};
use std::cmp::Ordering;
use std::str::FromStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fraction {
    numerator: PyInt,
    denominator: PyInt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FractionError {
    ValueError,
    ZeroDivisionError,
}

// CPython 3.13, Lib/fractions.py: (?P<num>\d*|\d+(_\d+)*) as the end of the longest digit group run
fn digit_groups(text: &[char], start: usize) -> usize {
    let mut end = start;
    while end < text.len() && decimal_value(text[end]).is_some() {
        end += 1;
    }
    if end == start {
        return start;
    }
    while end + 1 < text.len() && text[end] == '_' && decimal_value(text[end + 1]).is_some() {
        end += 1;
        while end < text.len() && decimal_value(text[end]).is_some() {
            end += 1;
        }
    }
    end
}

// CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromUnicodeObject(PyObject *u, int base)
fn int_of(text: &[char]) -> Result<PyInt, FractionError> {
    let text: String = text.iter().collect();
    let (negative, digits) = int_digits(&text).ok_or(FractionError::ValueError)?;
    Ok(PyInt::from_digits(negative, &digits))
}

impl Fraction {
    // CPython 3.13, Lib/fractions.py: def __new__(cls, numerator=0, denominator=None) with an int numerator
    pub fn from_int(value: PyInt) -> Fraction {
        Fraction {
            numerator: value,
            denominator: PyInt::from_i128(1),
        }
    }

    // CPython 3.13, Lib/fractions.py: def __new__(cls, numerator=0, denominator=None) with two ints
    pub fn new(numerator: PyInt, denominator: PyInt) -> Result<Fraction, FractionError> {
        if denominator.is_zero() {
            return Err(FractionError::ZeroDivisionError);
        }
        let mut g = numerator.gcd(&denominator);
        if denominator.is_negative() {
            g = g.neg();
        }
        Ok(Fraction {
            numerator: numerator.divmod(&g).0,
            denominator: denominator.divmod(&g).0,
        })
    }

    // CPython 3.13, Objects/floatobject.c: static PyObject *float_as_integer_ratio_impl(PyObject *self)
    pub fn from_float(value: f64) -> Fraction {
        assert!(value.is_finite(), "cannot convert {value} to integer ratio");
        let bits = value.to_bits();
        let exponent_bits = ((bits >> 52) & 0x7ff) as i64;
        let fraction_bits = bits & ((1u64 << 52) - 1);
        let (mantissa, exponent) = if exponent_bits == 0 {
            (fraction_bits, -1074)
        } else {
            (fraction_bits | (1u64 << 52), exponent_bits - 1075)
        };
        let mantissa = PyInt::from_i128(i128::from(mantissa));
        let mantissa = if value.is_sign_negative() {
            mantissa.neg()
        } else {
            mantissa
        };
        let two = PyInt::from_i128(2);
        let ratio = if exponent >= 0 {
            Fraction::new(mantissa.mul(&two.pow(exponent as u64)), PyInt::from_i128(1))
        } else {
            Fraction::new(mantissa, two.pow(exponent.unsigned_abs()))
        };
        ratio.expect("power of two denominator")
    }

    // CPython 3.13, Lib/fractions.py: @property def numerator(a)
    pub fn numerator(&self) -> &PyInt {
        &self.numerator
    }

    // CPython 3.13, Lib/fractions.py: @property def denominator(a)
    pub fn denominator(&self) -> &PyInt {
        &self.denominator
    }

    // CPython 3.13, Lib/fractions.py: def _add(a, b)
    pub fn add(&self, other: &Fraction) -> Fraction {
        Fraction::new(
            self.numerator
                .mul(&other.denominator)
                .add(&other.numerator.mul(&self.denominator)),
            self.denominator.mul(&other.denominator),
        )
        .expect("non-zero denominators")
    }

    // CPython 3.13, Lib/fractions.py: def _sub(a, b)
    pub fn sub(&self, other: &Fraction) -> Fraction {
        self.add(&other.neg())
    }

    // CPython 3.13, Lib/fractions.py: def __neg__(a)
    pub fn neg(&self) -> Fraction {
        Fraction {
            numerator: self.numerator.neg(),
            denominator: self.denominator.clone(),
        }
    }

    // CPython 3.13, Lib/fractions.py: def _mul(a, b)
    pub fn mul(&self, other: &Fraction) -> Fraction {
        Fraction::new(
            self.numerator.mul(&other.numerator),
            self.denominator.mul(&other.denominator),
        )
        .expect("non-zero denominators")
    }

    // CPython 3.13, Lib/fractions.py: def _div(a, b)
    pub fn div(&self, other: &Fraction) -> Result<Fraction, FractionError> {
        Fraction::new(
            self.numerator.mul(&other.denominator),
            self.denominator.mul(&other.numerator),
        )
    }

    // CPython 3.13, Lib/fractions.py: def __pow__(a, b) with an int exponent
    pub fn pow(&self, power: i64) -> Result<Fraction, FractionError> {
        let exponent = power.unsigned_abs();
        if power >= 0 {
            return Ok(Fraction {
                numerator: self.numerator.pow(exponent),
                denominator: self.denominator.pow(exponent),
            });
        }
        if self.numerator.is_zero() {
            return Err(FractionError::ZeroDivisionError);
        }
        let negative = self.numerator.is_negative();
        let (numerator, denominator) = if negative {
            (self.denominator.neg(), self.numerator.neg())
        } else {
            (self.denominator.clone(), self.numerator.clone())
        };
        Ok(Fraction {
            numerator: numerator.pow(exponent),
            denominator: denominator.pow(exponent),
        })
    }

    // CPython 3.13, Lib/fractions.py: def _richcmp(self, other, op)
    pub fn compare(&self, other: &Fraction) -> Ordering {
        self.numerator
            .mul(&other.denominator)
            .compare(&other.numerator.mul(&self.denominator))
    }

    // CPython 3.13, Lib/numbers.py: def __float__(self) of Rational
    pub fn to_f64(&self) -> Option<f64> {
        self.numerator.true_divide(&self.denominator)
    }
}

impl FromStr for Fraction {
    type Err = FractionError;

    // CPython 3.13, Lib/fractions.py: def __new__(cls, numerator=0, denominator=None) with a str numerator
    fn from_str(text: &str) -> Result<Fraction, FractionError> {
        let text: Vec<char> = text.chars().collect();
        let skip_space = |mut at: usize| {
            while at < text.len() && isspace(text[at]) {
                at += 1;
            }
            at
        };
        let mut at = skip_space(0);
        let negative = text.get(at) == Some(&'-');
        if matches!(text.get(at), Some('-' | '+')) {
            at += 1;
        }
        let digit_at = |index: usize| text.get(index).is_some_and(|c| decimal_value(*c).is_some());
        if !(digit_at(at) || (text.get(at) == Some(&'.') && digit_at(at + 1))) {
            return Err(FractionError::ValueError);
        }
        let num_end = digit_groups(&text, at);
        let mut numerator = if num_end == at {
            PyInt::from_i128(0)
        } else {
            int_of(&text[at..num_end])?
        };
        let mut denominator = PyInt::from_i128(1);
        let after = skip_space(num_end);
        let end = if text.get(after) == Some(&'/') {
            let denom_start = skip_space(after + 1);
            let denom_end = digit_groups(&text, denom_start);
            if denom_end == denom_start {
                return Err(FractionError::ValueError);
            }
            denominator = int_of(&text[denom_start..denom_end])?;
            denom_end
        } else {
            let mut at = num_end;
            if text.get(at) == Some(&'.') {
                let decimal_end = digit_groups(&text, at + 1);
                let decimal: Vec<char> = text[at + 1..decimal_end]
                    .iter()
                    .copied()
                    .filter(|c| *c != '_')
                    .collect();
                if !decimal.is_empty() {
                    let scale = PyInt::from_i128(10).pow(decimal.len() as u64);
                    numerator = numerator.mul(&scale).add(&int_of(&decimal)?);
                    denominator = denominator.mul(&scale);
                }
                at = decimal_end;
            }
            if matches!(text.get(at), Some('e' | 'E')) {
                let mut exp_start = at + 1;
                if matches!(text.get(exp_start), Some('-' | '+')) {
                    exp_start += 1;
                }
                let exp_end = digit_groups(&text, exp_start);
                if exp_end > exp_start {
                    let exponent = int_of(&text[at + 1..exp_end])?;
                    let power = |value: &PyInt| -> u64 {
                        value.lexeme().parse().expect("exponent fits u64")
                    };
                    if exponent.is_negative() {
                        denominator =
                            denominator.mul(&PyInt::from_i128(10).pow(power(&exponent.neg())));
                    } else {
                        numerator = numerator.mul(&PyInt::from_i128(10).pow(power(&exponent)));
                    }
                    at = exp_end;
                }
            }
            at
        };
        if skip_space(end) != text.len() {
            return Err(FractionError::ValueError);
        }
        if negative {
            numerator = numerator.neg();
        }
        Fraction::new(numerator, denominator)
    }
}
