#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
#[path = "../python_version/mod.rs"]
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
pub use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdout, Command, Stdio};

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn corpus(default_cases: usize) -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count =
        std::env::var("AGIW_FUZZ_CASES").map_or(default_cases, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

pub struct Oracle {
    pub home: PathBuf,
    child: ChildGuard,
    output: BufReader<ChildStdout>,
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
        let cleanup = Cleanup(mkdtemp("agiw-suite-"));
        let home = cleanup.0.clone();
        let mut child = ChildGuard(
            Command::new("python3")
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
                .current_dir(&home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(fs::File::create_new(home.join("oracle.stderr")).expect("temporary stderr"))
                .spawn()
                .expect("start oracle"),
        );
        let output = BufReader::new(child.0.stdout.take().expect("stdout"));
        Self {
            home,
            child,
            output,
            _cleanup: cleanup,
        }
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn ask(&mut self, case: &Value) -> Value {
        writeln!(
            self.child.0.stdin.as_mut().expect("stdin"),
            "{}",
            json::dumps(case, json::DUMPS_COMPACT)
        )
        .expect("request");
        let mut line = String::new();
        self.output.read_line(&mut line).expect("read oracle");
        if line.is_empty() {
            let error = fs::read_to_string(self.home.join("oracle.stderr")).expect("read stderr");
            panic!("oracle stopped: {error}");
        }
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
        drop(self.child.0.stdin.take());
        let mut extra = String::new();
        self.output
            .read_to_string(&mut extra)
            .expect("end of stdout");
        let error = fs::read_to_string(self.home.join("oracle.stderr")).expect("read stderr");
        assert_eq!(
            self.child.0.wait().expect("exit status").code(),
            Some(0),
            "{error}"
        );
        assert_eq!(error, "");
        assert_eq!(extra, "");
    }
}
