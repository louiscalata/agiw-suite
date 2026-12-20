#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
#[path = "../oracle_io/mod.rs"]
pub mod oracle_io;
#[path = "../python_version/mod.rs"]
pub mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
pub use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn corpus(default_cases: usize) -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count =
        std::env::var("AGIW_FUZZ_CASES").map_or(default_cases, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

pub struct Oracle {
    pub home: PathBuf,
    pipe: oracle_io::Oracle,
    _cleanup: Cleanup,
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Oracle {
    // CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
    pub fn new(fragment: &str) -> Self {
        python_version::require_python();
        let cleanup = Cleanup(mkdtemp("agiw-suite-").expect("mkdtemp"));
        let home = cleanup.0.clone();
        let pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    fragment,
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ])
                .arg(&home)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env("COLUMNS", "80")
                .current_dir(&home),
        );
        Self {
            home,
            pipe,
            _cleanup: cleanup,
        }
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn ask(&mut self, case: &Value) -> Value {
        let line = self.pipe.ask(&json::dumps(case, json::DUMPS_COMPACT));
        let Parsed::Value(answer) = json::loads(&line, json::LOADS) else {
            panic!("invalid oracle answer: {line:?}");
        };
        answer
    }
}

impl Drop for Oracle {
    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.pipe.finish();
    }
}
