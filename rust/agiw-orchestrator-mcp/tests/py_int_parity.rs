mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json::float_repr;
use agiw_orchestrator_mcp::json::{self as json_text, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::py_int::PyInt;
use agiw_orchestrator_mcp::python_str::int_digits;
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, math, sys
for line in sys.stdin:
    a, b, e, n, k = json.loads(line)
    sys.set_int_max_str_digits(4300)
    try:
        a = int(a)
    except ValueError:
        print("ValueError")
        continue
    b, e, n, k = int(b), int(e), int(n), int(k)
    sys.set_int_max_str_digits(0)
    out = [a * b, a - b, abs(a), math.gcd(a, b), a ** e, math.comb(n, k)]
    if b:
        out += list(divmod(a, b))
        try:
            out.append(json.dumps(a / b))
        except OverflowError:
            out.append("OverflowError")
    print(" ".join(str(v) for v in out))
"#;

// Sebastiano Vigna, An experimental exploration of Marsaglia's xorshift generators, scrambled (2016): uint64_t next(void) as decimal digits
fn number(rng: &mut XorShift64Star) -> String {
    let digits = *rng.choice(&[1, 2, 5, 9, 10, 18, 19, 30, 60, 320, 330]);
    let mut text: String = (0..digits)
        .map(|_| char::from(b'0' + rng.below(10) as u8))
        .collect();
    if rng.below(5) == 0 {
        text = format!("1{}", "0".repeat(digits));
    }
    if rng.below(3) == 0 {
        text.insert(0, '-');
    }
    text
}

// CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromString(const char *str, char **pend, int base)
fn parse(text: &str) -> PyInt {
    match text.strip_prefix('-') {
        Some(digits) => PyInt::from_digits(true, digits),
        None => PyInt::from_digits(false, text),
    }
}

// CPython 3.13, Objects/longobject.c: static PyObject *long_true_divide(PyObject *v, PyObject *w) as json.dumps text
fn quotient_text(a: &PyInt, b: &PyInt) -> String {
    a.true_divide(b)
        .map_or("OverflowError".to_string(), float_repr)
}

#[test]
fn py_int_arithmetic_matches_python() {
    python_version::require_python();
    let cases: usize =
        std::env::var("AGIW_FUZZ_CASES").map_or(20000, |text| text.parse().expect("cases"));
    let mut rng = XorShift64Star::new(0x05EE_D1A7);
    let corpus: Vec<[String; 5]> = (0..cases)
        .map(|_| {
            let n = rng.below(300);
            [
                if rng.below(4) == 0 {
                    soup(&mut rng, 3)
                } else {
                    number(&mut rng)
                },
                number(&mut rng),
                rng.below(40).to_string(),
                n.to_string(),
                rng.below(n + 2).to_string(),
            ]
        })
        .collect();
    let input: String = corpus
        .iter()
        .map(|case| {
            let items = case.iter().map(|item| Value::string(item)).collect();
            json_text::dumps(&Value::Array(items), DUMPS_COMPACT_SORTED) + "\n"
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
    let mut lines = expected.lines();
    let mut divisions = 0;
    for case in &corpus {
        let Some((negative, digits)) = int_digits(&case[0]) else {
            assert_eq!(lines.next(), Some("ValueError"), "case {case:?}");
            continue;
        };
        let (a, b) = (PyInt::from_digits(negative, &digits), parse(&case[1]));
        let exponent: u64 = case[2].parse().expect("exponent");
        let (n, k): (u64, u64) = (case[3].parse().expect("n"), case[4].parse().expect("k"));
        let mut out = vec![
            a.mul(&b).lexeme(),
            a.sub(&b).lexeme(),
            a.abs().lexeme(),
            a.gcd(&b).lexeme(),
            a.pow(exponent).lexeme(),
            PyInt::comb(n, k).lexeme(),
        ];
        if !b.is_zero() {
            let (quotient, remainder) = a.divmod(&b);
            out.push(quotient.lexeme());
            out.push(remainder.lexeme());
            out.push(quotient_text(&a, &b));
            divisions += 1;
        }
        assert_eq!(out.join(" "), lines.next().expect("line"), "case {case:?}");
    }
    assert!(divisions > cases / 2, "{divisions}");
}
