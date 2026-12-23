#[path = "../oracle_batch/mod.rs"]
mod oracle_batch;

use agiw_orchestrator_mcp::json::{self, Value};
use std::fmt::Write;
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
pub fn oracle(script: &str, inputs: &[Value]) -> Vec<Value> {
    let code = format!(
        r#"
import sys, json
assert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3, 13, 18), sys.version
sys.path.insert(0, sys.argv[1])
import eci_fast_check as e
{script}
for line in sys.stdin:
    print(json.dumps(check(json.loads(line)), ensure_ascii=True, separators=(',', ':')))
"#
    );
    let mut input = String::new();
    for value in inputs {
        writeln!(input, "{}", json::dumps(value, json::DUMPS_COMPACT)).unwrap();
    }
    let output = oracle_batch::run(
        Command::new(oracle_batch::python()).args([
            "-I",
            "-B",
            "-c",
            &code,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ]),
        &input,
    );
    let results = output
        .lines()
        .map(|line| {
            let json::Parsed::Value(item) = json::loads(line, json::LOADS) else {
                panic!("invalid Python response: {line}");
            };
            item
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), inputs.len());
    results
}
