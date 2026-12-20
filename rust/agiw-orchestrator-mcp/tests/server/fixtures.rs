#[path = "../observer_oracle/runner.rs"]
pub(super) mod runner;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::path::{Path, PathBuf};

pub(super) struct Temp(pub(super) PathBuf);

impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    pub(super) fn new() -> Self {
        Self(mkdtemp("agiw-server-").expect("mkdtemp"))
    }
}

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
pub(super) fn decode(line: &str) -> Value {
    let Parsed::Value(value) = json::loads(line, json::LOADS) else {
        panic!("oracle JSON")
    };
    value
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub(super) fn oracle(script: &str, root: &Path, inputs: &[Value]) -> Vec<Value> {
    let output = runner::run(script, root, inputs);
    let rows: Vec<_> = output.lines().map(decode).collect();
    assert_eq!(rows.len(), inputs.len());
    rows
}
