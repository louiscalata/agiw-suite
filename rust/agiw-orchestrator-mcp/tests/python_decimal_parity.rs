#[path = "eci_support/mod.rs"]
mod eci_support;

use agiw_orchestrator_mcp::{json::Value, python_decimal::normalized};
use eci_support::oracle;

#[test]
// eci_fast_check.py: def normalized(raw.as_str().unwrap(), chance.as_str().unwrap()) using Decimal subtraction and division
fn rounded_decimal_scores() {
    let mut chances = [
        "0",
        "-0.0",
        "0.1",
        "0.25",
        "0.3333333333333333",
        "0.49999999999999999",
        "0.5",
        "0.75",
        "0.9999999999999999",
        "5e-324",
        "1e-10",
        "1e-100",
        "0.49899799599198396780611634194213",
        "0.49799196787148594351454634005848",
        "0.49647532729103726053198287256706",
        "0.49999999999999999999999999995",
    ]
    .map(String::from)
    .to_vec();
    for length in [
        1, 17, 27, 28, 29, 30, 31, 32, 55, 56, 57, 100, 323, 324, 325, 4299,
    ] {
        for digit in ["0", "1", "3", "4", "5", "7", "8", "9"] {
            chances.push(format!("0.{}5", digit.repeat(length)));
        }
    }
    let mut cases = Vec::new();
    for raw in [
        "0",
        "-0.0",
        "5e-324",
        "1e-323",
        "2.2250738585072014e-308",
        "1e-7",
        "0.1",
        "0.2",
        "0.25",
        "0.3333333333333333",
        "0.49999999999999994",
        "0.5",
        "0.5000000000000001",
        "0.75",
        "0.9999999999999999",
        "1",
    ] {
        for chance in &chances {
            cases.push(Value::Array(vec![
                Value::string(raw),
                Value::string(chance),
            ]));
        }
    }
    assert_eq!(cases.len(), 2304);
    let results = oracle(
        r#"
from decimal import Decimal
from struct import pack, unpack
def check(pair):
    p, c = map(Decimal, pair)
    score = float(min(Decimal(1), max(Decimal(0), (p-c)/(Decimal(1)-c))))
    return unpack(">Q", pack(">d", score))[0]
"#,
        &cases,
    );
    for (case, expected) in cases.iter().zip(results) {
        let Value::Array(pair) = case else {
            unreachable!()
        };
        let [Value::String(raw), Value::String(chance)] = pair.as_slice() else {
            unreachable!()
        };
        let bits = normalized(raw.as_str().unwrap(), chance.as_str().unwrap()).to_bits();
        assert_eq!(Value::integer(i128::from(bits)), expected, "{case:?}");
    }
}
