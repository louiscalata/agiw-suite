#[path = "../python_version/mod.rs"]
mod python_version;

use agiw_orchestrator_mcp::{process::ChildGuard, urandom::mkdtemp};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub struct Temp(pub PathBuf);

impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    pub fn new() -> Self {
        Self(mkdtemp("agiw-l15-"))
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
    let mut child = ChildGuard(
        Command::new("python3")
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
            .current_dir(&home.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("python3"),
    );
    let mut stdin = child.0.stdin.take().expect("stdin");
    let mut stderr = child.0.stderr.take().expect("stderr");
    let mut stdout = child.0.stdout.take().expect("stdout");
    let mut output = String::new();
    let mut errors = String::new();
    std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input.as_bytes()).expect("oracle input"));
        scope.spawn(|| stderr.read_to_string(&mut errors).expect("oracle errors"));
        stdout.read_to_string(&mut output).expect("oracle output");
    });
    let status = child.0.wait().expect("wait for python3");
    assert_eq!(status.code(), Some(0), "{errors}");
    assert!(errors.is_empty(), "{errors}");
    output
}
