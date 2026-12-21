#[path = "../oracle_io/python.rs"]
mod interpreter;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::{process, urandom};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

pub struct Temp(pub PathBuf);

impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    pub fn new() -> Self {
        Self(urandom::mkdtemp("eci-jobs-").expect("mkdtemp"))
    }
}

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn oracle(script: &str, inputs: &[Value]) -> Vec<Value> {
    let home = Temp::new();
    let root = home.0.to_str().unwrap();
    let input = json::dumps(&Value::Array(inputs.to_vec()), json::DUMPS_COMPACT);
    fs::write(home.0.join("cases.json"), input).unwrap();
    let python = interpreter::python();
    let argv = [
        python.to_str().expect("python3 path"),
        "-I",
        "-B",
        "-c",
        include_str!("oracle.pyfragment"),
        concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        script,
    ]
    .map(str::to_owned);
    let env = [
        ("HOME".into(), root.into()),
        ("TMPDIR".into(), root.into()),
        ("PATH".into(), std::env::var("PATH").unwrap()),
        ("COLUMNS".into(), "80".into()),
    ];
    let process::Outcome::Exited {
        code,
        stdout,
        stderr,
    } = process::run(&argv, Some(&home.0), &env, Duration::from_secs(120))
    else {
        panic!("Python oracle did not complete")
    };
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stderr, "");
    let Parsed::Value(Value::Array(results)) = &mut json::loads(&stdout, json::LOADS) else {
        panic!("unexpected oracle output")
    };
    assert_eq!(results.len(), inputs.len());
    std::mem::take(results)
}
