#![deny(warnings)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    // agiw_status.py: def main(argv=None)
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "agiw-orchestrator-mcp-tools-{}-{}",
            std::process::id(),
            n
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    // eci_fast_check.py: def main(argv=None)
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    // agiw_status.py: def main(argv=None)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// eci_fast_check.py: def main(argv=None)
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// agiw_status.py: def main(argv=None)
fn os_args(parts: &[&str]) -> Vec<OsString> {
    parts.iter().map(|part| OsString::from(*part)).collect()
}

// eci_fast_check.py: def main(argv=None)
fn spawn_reader(
    mut reader: impl Read + Send + 'static,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let result = reader.read_to_end(&mut buf).map(|_| buf);
        let _ = tx.send(result);
    });
    rx
}

// agiw_status.py: def main(argv=None)
fn run_cmd(program: &OsStr, args: &[OsString], dir: &Path) -> (i32, Vec<u8>, Vec<u8>) {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
        .env("COLUMNS", "80")
        .env("LC_ALL", "C.UTF-8")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("TMPDIR", dir)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {}: {err}", program.to_string_lossy()));
    let stdout_rx = spawn_reader(child.stdout.take().expect("stdout"));
    let stderr_rx = spawn_reader(child.stderr.take().expect("stderr"));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= Duration::from_secs(20) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_rx.recv_timeout(Duration::from_secs(5));
                    let _ = stderr_rx.recv_timeout(Duration::from_secs(5));
                    panic!("killed after 20s: {} {args:?}", program.to_string_lossy());
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("wait {}: {err}", program.to_string_lossy()),
        }
    };
    let stdout = stdout_rx
        .recv()
        .expect("stdout thread")
        .expect("read stdout");
    let stderr = stderr_rx
        .recv()
        .expect("stderr thread")
        .expect("read stderr");
    let code = status
        .code()
        .unwrap_or_else(|| panic!("no exit code: {}", program.to_string_lossy()));
    (code, stdout, stderr)
}

// eci_fast_check.py: def main(argv=None)
fn assert_same(label: &str, rust_bin: &str, script: &Path, args: &[OsString], dir: &Path) -> i32 {
    let (rust_code, rust_out, rust_err) = run_cmd(OsStr::new(rust_bin), args, dir);
    let mut py_args = vec![OsString::from(script.as_os_str())];
    py_args.extend(args.iter().cloned());
    let (py_code, py_out, py_err) = run_cmd(OsStr::new("python3"), &py_args, dir);
    if rust_code != py_code || rust_out != py_out || rust_err != py_err {
        panic!(
            "{label} mismatch args={args:?}\npython exit={py_code} stdout={py_out:?} stderr={py_err:?}\nrust exit={rust_code} stdout={rust_out:?} stderr={rust_err:?}"
        );
    }
    py_code
}

// agiw_status.py: def main(argv=None)
fn require_both_exits(codes: &[i32]) {
    assert!(
        codes.contains(&0),
        "expected a Python exit of 0, got {codes:?}"
    );
    assert!(
        codes.iter().any(|code| *code != 0),
        "expected a Python non-zero exit, got {codes:?}"
    );
}

// eci_fast_check.py: def main(argv=None)
#[test]
fn agiw_status_matches_python() {
    let bin = env!("CARGO_BIN_EXE_agiw-status");
    let script = checkout().join("agiw_status.py");
    let mut codes = Vec::new();

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &[],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["-h"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["--bogus"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["--json"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["--endpoint"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-endpoint.json");
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &[
            OsString::from("--endpoint"),
            OsString::from(missing.as_os_str()),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-endpoint.json");
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &[
            OsString::from("--json"),
            OsString::from("--endpoint"),
            OsString::from(missing.as_os_str()),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let bad = scratch.path().join("not-json.json");
    fs::write(&bad, "not json").expect("write not json");
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &[
            OsString::from("--endpoint"),
            OsString::from(bad.as_os_str()),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let empty = scratch.path().join("empty.json");
    fs::write(&empty, "{}").expect("write empty object");
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &[
            OsString::from("--json"),
            OsString::from("--endpoint"),
            OsString::from(empty.as_os_str()),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "agiw-status",
        bin,
        &script,
        &os_args(&["--json", "extra"]),
        scratch.path(),
    ));

    require_both_exits(&codes);
}

// agiw_status.py: def main(argv=None)
#[test]
fn eci_fast_check_matches_python() {
    let bin = env!("CARGO_BIN_EXE_eci-fast-check");
    let script = checkout().join("eci_fast_check.py");
    let mut codes = Vec::new();
    let subs = ["plan", "validate"];

    let scratch = Scratch::new();
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &[],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &os_args(&["--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &os_args(&["plan"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &os_args(&["plan", "--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &os_args(&["bogus"]),
        scratch.path(),
    ));

    for sub in subs {
        let scratch = Scratch::new();
        codes.push(assert_same(
            "eci-fast-check",
            bin,
            &script,
            &os_args(&[sub, "--help"]),
            scratch.path(),
        ));
        let scratch = Scratch::new();
        codes.push(assert_same(
            "eci-fast-check",
            bin,
            &script,
            &os_args(&[sub]),
            scratch.path(),
        ));
    }

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-record.json");
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &[
            OsString::from("validate"),
            OsString::from(missing.as_os_str()),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let empty = scratch.path().join("record.json");
    fs::write(&empty, "{}").expect("write empty object");
    codes.push(assert_same(
        "eci-fast-check",
        bin,
        &script,
        &[
            OsString::from("validate"),
            OsString::from(empty.as_os_str()),
        ],
        scratch.path(),
    ));

    require_both_exits(&codes);
}
