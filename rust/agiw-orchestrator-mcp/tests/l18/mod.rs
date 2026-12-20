#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
#[path = "../oracle_io/python.rs"]
pub mod interpreter;
#[path = "../oracle_io/stderr.rs"]
mod oracle_stderr;
use agiw_orchestrator_mcp::{
    json::{self, Value},
    process::ChildGuard,
    urandom,
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub struct Temp(pub PathBuf);
impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove oracle directory");
    }
}

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn fuzz() -> (u64, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let n = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().expect("cases"));
    (seed, n)
}

// CPython 3.13, Lib/random.py: def getrandbits(self, k)
pub fn next(seed: &mut u64) -> u64 {
    *seed = fuzz_support::XorShift64Star::new(*seed).next_u64();
    *seed
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn oracle(source: &str, cases: &[Value]) -> Vec<Value> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository");
    let tmp = Temp(urandom::mkdtemp("agiw-oracle-").expect("mkdtemp"));
    let dir = &tmp.0;
    let input = dir.join("cases");
    let output = dir.join("out");
    let errors = dir.join("err");
    {
        let mut file = std::io::BufWriter::new(File::create(&input).expect("input"));
        for case in cases {
            writeln!(file, "{}", json::dumps(case, json::DUMPS_COMPACT)).expect("write case");
        }
        file.flush().expect("flush cases");
    }
    let mut child = ChildGuard(
        Command::new(interpreter::python())
            .args([
                "-I",
                "-B",
                "-c",
                &format!("{}\n{source}", include_str!("../l18.pyfragment")),
            ])
            .arg(root)
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", dir)
            .env("TMPDIR", dir)
            .stdin(File::open(input).expect("input"))
            .stdout(File::create(&output).expect("stdout"))
            .stderr(File::create(&errors).expect("stderr"))
            .spawn()
            .expect("python3"),
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll oracle") {
            break status;
        }
        assert!(Instant::now() < deadline, "oracle timeout");
        std::thread::sleep(Duration::from_millis(5));
    };
    let stderr = oracle_stderr::read(&errors, status);
    assert_eq!(stderr, "", "{status}: {stderr}");
    assert_eq!(status.code(), Some(0), "{status}: {stderr}");
    let replies: Vec<_> = fs::read_to_string(output)
        .unwrap_or_else(|e| panic!("{status}: read stdout: {e}\n{stderr}"))
        .lines()
        .map(|line| {
            let json::Parsed::Value(value) = json::loads(line, json::LOADS) else {
                panic!("invalid oracle output")
            };
            value
        })
        .collect();
    assert_eq!(replies.len(), cases.len());
    replies
}
