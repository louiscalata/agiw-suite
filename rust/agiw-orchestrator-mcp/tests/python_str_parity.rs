mod eci_support;

use agiw_orchestrator_mcp::{json::Value, python_str::int_from_str};

#[test]
// CPython 3.13, Objects/longobject.c: PyLong_FromUnicodeObject(u, base) saturated to i128
fn signed_integer_limits() {
    let inputs = [
        "-170141183460469231731687303715884105728",
        "-170141183460469231731687303715884105729",
        "-170141183460469231731687303715884105727",
        "170141183460469231731687303715884105727",
        "170141183460469231731687303715884105728",
        " -１７０_141183460469231731687303715884105728 ",
    ]
    .map(Value::string);
    let results = eci_support::oracle(
        "def check(text): return max(-(2**127), min(2**127 - 1, int(text)))",
        &inputs,
    );
    for (input, expected) in inputs.iter().zip(results) {
        let Value::String(text) = input else {
            unreachable!()
        };
        assert_eq!(
            int_from_str(text).map(Value::integer),
            Some(expected),
            "{text}"
        );
    }
}
