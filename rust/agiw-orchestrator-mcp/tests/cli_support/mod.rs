#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
#[path = "../python_version/mod.rs"]
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdout, Command, Stdio};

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
    child: ChildGuard,
    output: BufReader<ChildStdout>,
    pub home: PathBuf,
    _temp: Temp,
}

impl Oracle {
    // CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
    pub fn new(script: &str) -> Self {
        python_version::require_python();
        let temp = Temp(mkdtemp("agiw-cli-"));
        let home = temp.0.canonicalize().expect("temporary home");
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("repository");
        let mut child = ChildGuard(
            Command::new("python3")
                .args(["-IBu", "-c", script])
                .arg(root)
                .arg(&home)
                .env_clear()
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env("PATH", std::env::var_os("PATH").expect("PATH"))
                .current_dir(&home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("run oracle"),
        );
        let output = BufReader::new(child.0.stdout.take().expect("piped stdout"));
        Self {
            child,
            output,
            home,
            _temp: temp,
        }
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    pub fn ask(&mut self, request: &Value) -> Value {
        let input = self.child.0.stdin.as_mut().expect("piped stdin");
        writeln!(input, "{}", json::dumps(request, json::DUMPS_COMPACT)).expect("oracle input");
        let mut line = String::new();
        if self.output.read_line(&mut line).expect("oracle output") == 0 {
            self.check_exit();
            panic!("missing oracle reply");
        }
        let Parsed::Value(reply) = json::loads(&line, json::LOADS) else {
            panic!("invalid oracle reply");
        };
        reply
    }

    // CPython 3.13, Lib/subprocess.py: def check_returncode(self)
    fn check_exit(&mut self) {
        let mut errors = String::new();
        self.child
            .0
            .stderr
            .take()
            .expect("piped stderr")
            .read_to_string(&mut errors)
            .expect("oracle stderr");
        let status = self.child.0.wait().expect("oracle status");
        assert_eq!(errors, "");
        assert_eq!(status.code(), Some(0));
    }

    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    pub fn finish(mut self) {
        drop(self.child.0.stdin.take());
        let mut extra = String::new();
        self.output
            .read_to_string(&mut extra)
            .expect("remaining stdout");
        assert_eq!(extra, "");
        self.check_exit();
    }
}
