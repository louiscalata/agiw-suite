#[path = "../oracle_io/stderr.rs"]
mod oracle_stderr;
include!("../oracle_io/python.rs");
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::process::Command;
use std::time::{Duration, Instant};

// CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
pub fn command(oracle: &str, home: &Path) -> Command {
    let mut command = Command::new(python());
    command
        .args([
            "-I",
            "-B",
            "-c",
            oracle,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ])
        .arg(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", home)
        .env("TMPDIR", home)
        .current_dir(home)
        .stdin(File::open(home.join("input")).unwrap())
        .stdout(File::create(home.join("output")).unwrap())
        .stderr(File::create(home.join("errors")).unwrap());
    command
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run<'a>(oracle: &str, home: &Path, cases: impl IntoIterator<Item = &'a Value>) -> String {
    let input = home.join("input");
    let output = home.join("output");
    let errors = home.join("errors");
    let mut writer = BufWriter::new(File::create(&input).unwrap());
    for case in cases {
        writeln!(writer, "{}", json::dumps(case, json::DUMPS_COMPACT)).unwrap();
    }
    writer.flush().unwrap();
    let mut child = ChildGuard(command(oracle, home).spawn().expect("launch python3"));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll oracle") {
            break status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "oracle timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let stderr = oracle_stderr::read(&errors, status);
    assert_eq!(status.code(), Some(0), "{status}: {stderr}");
    assert_eq!(stderr, "", "{status}: {stderr}");
    fs::read_to_string(output).unwrap_or_else(|e| panic!("{status}: read stdout: {e}\n{stderr}"))
}
