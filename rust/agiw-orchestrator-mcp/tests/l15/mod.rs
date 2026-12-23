#[path = "../oracle_batch/mod.rs"]
mod oracle_batch;
#[path = "../python_version/mod.rs"]
mod python_version;

use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub struct Temp(pub PathBuf);

impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    pub fn new() -> Self {
        Self(mkdtemp("agiw-l15-").expect("mkdtemp"))
    }
}

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove temporary fixture");
    }
}

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn fuzz() -> (u64, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x15_2026_1217, |s| s.parse().expect("seed"));
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(64, |s| s.parse().expect("cases"));
    (seed, cases)
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn oracle(source: &str, input: &str) -> String {
    python_version::require_python();
    let home = Temp::new();
    oracle_batch::run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                source,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &home.0)
            .env("TMPDIR", &home.0)
            .current_dir(&home.0),
        input,
    )
}
