mod eci_support;
mod fuzz_support;

use agiw_orchestrator_mcp::{eci_fast_check::values::*, json::Value};
use fuzz_support::{soup, sweep_seed, XorShift64Star};

#[test]
// eci_fast_check.py: def validate_record(record, _seen=()) reading JSON numbers, keys and subsets
fn record_values() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_record_values(XorShift64Star::new(0x1117_f596_e237_27d7 ^ sweep));
    }
}

// eci_fast_check.py: def validate_record(record, _seen=()) reading JSON numbers, keys and subsets
fn check_record_values(mut rng: XorShift64Star) {
    let cases = (0..512)
        .map(|i| {
            let id = s(soup(&mut rng, 8));
            let planned = if i % 5 == 0 {
                Value::Integer("9".repeat(1 + rng.below(300)))
            } else {
                num(1 + rng.below(100))
            };
            let elapsed = Value::Float(rng.next_u64() as f64 / 1e14);
            let rows = Value::Array((0..rng.below(4)).map(|_| s(soup(&mut rng, 5))).collect());
            let mut row = Value::object(vec![
                ("id", id),
                ("rows", rows),
                ("planned", planned),
                ("wall_time_s", elapsed),
            ]);
            if i % 3 == 0 {
                row.set("revision", num(i));
            }
            row
        })
        .collect::<Vec<_>>();
    let want = eci_support::oracle(
        r#"
def check(row):
    elapsed = e.Fraction(str(row["wall_time_s"]))
    return [
        row.get("revision"), row["id"], row["rows"], list(row), int(row["planned"]),
        min(row["planned"], len(row["rows"])), float(row["planned"]),
        [str(elapsed.numerator),str(elapsed.denominator)],
        {k:row[k] for k in ["id","planned"]}, {k:v for k,v in row.items() if k not in ("rows","revision")}
    ]
"#,
        &cases,
    );
    for (row, expected) in cases.iter().zip(want) {
        let elapsed = frac(at(row, "wall_time_s"));
        let planned = at(row, "planned");
        let rows = array(at(row, "rows"));
        let actual = Value::Array(vec![
            get(row, "revision").clone(),
            s(text(at(row, "id"))),
            Value::Array(rows.to_vec()),
            Value::Array(pairs(row).iter().map(|(k, _)| s(k)).collect()),
            Value::Integer(int(planned).lexeme()),
            num(count(planned).min(rows.len())),
            Value::Float(number(planned).unwrap()),
            Value::Array(vec![
                s(elapsed.numerator().lexeme()),
                s(elapsed.denominator().lexeme()),
            ]),
            subset(row, "id planned"),
            without(row, "rows revision"),
        ]);
        assert_eq!(actual, expected);
    }
}

#[test]
// CPython 3.13, Objects/longobject.c: PyLong_AsDouble(v)
fn integer_float_rounding_boundary() {
    let cases = eci_support::oracle(
        r#"
def check(offset):
    boundary = 2**1024 - 2**970
    return [boundary + offset, -(boundary + offset)]
"#,
        &[-1, 0, 1].map(Value::integer),
    );
    let inputs = cases.iter().flat_map(array).cloned().collect::<Vec<_>>();
    let expected = eci_support::oracle(
        r#"
import struct
def check(value):
    try:
        return struct.pack(">d", float(value)).hex()
    except OverflowError as exc:
        return [type(exc).__name__.upper(), str(exc)]
"#,
        &inputs,
    );
    for (value, want) in inputs.iter().zip(expected) {
        let got = match number(value) {
            Ok(x) => Value::string(format!("{:016x}", x.to_bits())),
            Err(exc) => Value::Array(vec![s(exc.code), s(exc.message)]),
        };
        assert_eq!(got, want, "{value:?}");
    }
}
