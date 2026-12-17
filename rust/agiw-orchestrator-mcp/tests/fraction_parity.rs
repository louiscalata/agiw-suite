mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::fraction::{Fraction, FractionError};
use agiw_orchestrator_mcp::json::{self, float_repr, Value, DUMPS_COMPACT_SORTED};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, sys
from fractions import Fraction

def parse(text):
    try:
        return Fraction(text), None
    except ValueError:
        return None, "ValueError"
    except ZeroDivisionError:
        return None, "ZeroDivisionError"

def show(value):
    return f"{value.numerator}/{value.denominator}"

def floating(value):
    try:
        return json.dumps(float(value))
    except OverflowError:
        return "OverflowError"

for line in sys.stdin:
    left, right, power, real = json.loads(line)
    a, error = parse(left)
    if a is None:
        print(error)
        continue
    b, error = parse(right)
    if b is None:
        print(show(a), floating(a), error)
        continue
    out = [show(a), show(b), show(a + b), show(a - b), show(a * b)]
    out.append(show(a / b) if b else "ZeroDivisionError")
    try:
        out.append(show(a ** power))
    except ZeroDivisionError:
        out.append("ZeroDivisionError")
    out.append(str((a > b) - (a < b)))
    out.append(floating(a))
    out.append(show(Fraction(real)))
    print(" ".join(out))
"#;

const PIECES: [&str; 24] = [
    "1",
    "0",
    "-",
    "+",
    ".",
    "/",
    "e",
    "E",
    "_",
    " ",
    "\u{661}",
    "12",
    "007",
    "1_0",
    "3.25",
    "-2/6",
    "1e5",
    "2E-3",
    ".5",
    "5.",
    " 7 / 21 ",
    "1/0",
    "\u{3000}",
    "999999999999999999999",
];

// CPython 3.13, Lib/fractions.py: (?:E(?P<exp>[-+]?\d+(_\d+)*))? bounded to three exponent digits
fn small_exponent(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.split('e').skip(1).all(|tail| {
        tail.trim_start_matches(['-', '+'])
            .chars()
            .take_while(|c| c.is_numeric() || *c == '_')
            .count()
            <= 3
    })
}

// CPython 3.13, Lib/random.py: def choice(self, seq) as a Fraction literal
fn literal(rng: &mut XorShift64Star) -> String {
    loop {
        let text = candidate(rng);
        if small_exponent(&text) {
            return text;
        }
    }
}

// CPython 3.13, Lib/random.py: def choice(self, seq) as a Fraction literal candidate
fn candidate(rng: &mut XorShift64Star) -> String {
    match rng.below(5) {
        0 => soup(rng, 3),
        1 => (0..1 + rng.below(4))
            .map(|_| *rng.choice(&PIECES))
            .collect(),
        _ => rng.choice(&PIECES).to_string(),
    }
}

// CPython 3.13, Lib/fractions.py: def __str__(self) as numerator/denominator
fn show(value: &Fraction) -> String {
    format!(
        "{}/{}",
        value.numerator().lexeme(),
        value.denominator().lexeme()
    )
}

// CPython 3.13, Lib/numbers.py: def __float__(self) as json.dumps text
fn floating(value: &Fraction) -> String {
    value
        .to_f64()
        .map_or("OverflowError".to_string(), float_repr)
}

// CPython 3.13, Lib/fractions.py: class Fraction(numbers.Rational) exception names
fn error_name(error: FractionError) -> String {
    format!("{error:?}")
}

// CPython 3.13, Lib/fractions.py: operators over one fuzz case
fn rust_line(left: &str, right: &str, power: i64, real: f64) -> String {
    let a = match left.parse::<Fraction>() {
        Ok(a) => a,
        Err(error) => return error_name(error),
    };
    let b = match right.parse::<Fraction>() {
        Ok(b) => b,
        Err(error) => return format!("{} {} {}", show(&a), floating(&a), error_name(error)),
    };
    let quotient = a.div(&b).map_or_else(error_name, |q| show(&q));
    let power = a.pow(power).map_or_else(error_name, |p| show(&p));
    [
        show(&a),
        show(&b),
        show(&a.add(&b)),
        show(&a.sub(&b)),
        show(&a.mul(&b)),
        quotient,
        power,
        (a.compare(&b) as i8).to_string(),
        floating(&a),
        show(&Fraction::from_float(real)),
    ]
    .join(" ")
}

#[test]
fn fraction_matches_python() {
    python_version::require_python();
    let cases: usize =
        std::env::var("AGIW_FUZZ_CASES").map_or(20000, |text| text.parse().expect("cases"));
    let mut rng = XorShift64Star::new(0xF7AC_7104);
    let corpus: Vec<(String, String, i64, f64)> = (0..cases)
        .map(|_| {
            let real = match rng.below(4) {
                0 => f64::from_bits(rng.next_u64()),
                1 => (rng.next_u64() % 2001) as f64 / 8.0 - 125.0,
                2 => 5e-324 * rng.below(1000) as f64,
                _ => 1.0 / (1 + rng.below(1000)) as f64,
            };
            let real = if real.is_finite() { real } else { 0.5 };
            (
                literal(&mut rng),
                literal(&mut rng),
                rng.below(9) as i64 - 4,
                real,
            )
        })
        .collect();
    let input: String = corpus
        .iter()
        .map(|(left, right, power, real)| {
            let case = Value::Array(vec![
                Value::string(left),
                Value::string(right),
                Value::integer(i128::from(*power)),
                Value::Float(*real),
            ]);
            json::dumps(&case, DUMPS_COMPACT_SORTED) + "\n"
        })
        .collect();
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).expect("feed"));
    let output = child.wait_with_output().expect("python output");
    drop(writer);
    assert!(output.status.success(), "oracle failed");
    let expected = String::from_utf8(output.stdout).expect("UTF-8");
    let mut parsed = 0;
    for ((left, right, power, real), python) in corpus.iter().zip(expected.lines()) {
        let rust = rust_line(left, right, *power, *real);
        assert_eq!(rust, python, "case {left:?} {right:?} {power} {real:?}");
        if rust.split(' ').count() == 10 {
            parsed += 1;
        }
    }
    assert_eq!(expected.lines().count(), corpus.len());
    assert!(parsed > cases / 10, "{parsed}");
}
