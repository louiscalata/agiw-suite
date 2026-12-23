#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
#[path = "../oracle_io/mod.rs"]
pub mod oracle_io;
#[path = "../python_version/mod.rs"]
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::path::PathBuf;
use std::process::Command;

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn fuzz(seed: u64, count: usize) -> (fuzz_support::XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(seed, |v| v.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(count, |v| v.parse().expect("cases"));
    (fuzz_support::XorShift64Star::new(seed), count)
}

struct Temp(PathBuf);

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("clean up oracle directory");
    }
}

pub struct Oracle {
    pipe: oracle_io::Oracle,
    pub home: PathBuf,
    _temp: Temp,
}

impl Oracle {
    // CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
    pub fn new(script: &str) -> Self {
        python_version::require_python();
        let temp = Temp(mkdtemp("agiw-cli-").expect("mkdtemp"));
        let home = temp.0.canonicalize().expect("temporary home");
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("repository");
        let pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .args(["-IBu", "-c", script])
                .arg(root)
                .arg(&home)
                .env_clear()
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .current_dir(&home),
        );
        Self {
            pipe,
            home,
            _temp: temp,
        }
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn ask(&mut self, request: &Value) -> Value {
        let line = self.pipe.ask(&json::dumps(request, json::DUMPS_COMPACT));
        let Parsed::Value(reply) = json::loads(&line, json::LOADS) else {
            panic!("invalid oracle reply");
        };
        reply
    }

    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    pub fn finish(mut self) {
        self.pipe.finish();
    }
}
