use agiw_orchestrator_mcp::json::{self, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

pub(super) struct Oracle(pub Child);

impl Drop for Oracle {
    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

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
    let mut process = Oracle(
        Command::new("python3")
            .args([
                "-I",
                "-B",
                "-c",
                &code,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3"),
    );
    let mut input = process.0.stdin.take().unwrap();
    let output = BufReader::new(process.0.stdout.take().unwrap());
    let results = std::thread::scope(|scope| {
        scope.spawn(move || {
            for value in inputs {
                writeln!(input, "{}", json::dumps(value, json::DUMPS_COMPACT)).unwrap();
            }
        });
        output
            .lines()
            .map(|line| {
                let line = line.unwrap();
                let json::Parsed::Value(item) = json::loads(&line, json::LOADS) else {
                    panic!("invalid Python response: {line}");
                };
                item
            })
            .collect::<Vec<_>>()
    });
    assert!(process.0.wait().unwrap().success(), "Python oracle failed");
    assert_eq!(results.len(), inputs.len());
    results
}
