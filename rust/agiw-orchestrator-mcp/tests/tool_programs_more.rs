#![deny(warnings)]

mod tool_checkout;

use agiw_orchestrator_mcp::process::ChildGuard;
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
    // bundle_nisi.py: def main() -> int:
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

    // agiw/windows_worker_receipt_check.py: def main(argv=None):
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    // bundle_nisi.py: def main() -> int:
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// bundle_nisi.py: def main() -> int:
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn os_args(parts: &[&str]) -> Vec<OsString> {
    parts.iter().map(|part| OsString::from(*part)).collect()
}

// bundle_nisi.py: def main() -> int:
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

// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn run_cmd(program: &OsStr, args: &[OsString], dir: &Path) -> (i32, Vec<u8>, Vec<u8>) {
    run_cmd_in(program, args, dir, dir, None)
}

// bundle_nisi.py: def main() -> int:
fn run_cmd_in(
    program: &OsStr,
    args: &[OsString],
    dir: &Path,
    cwd: &Path,
    pythonpath: Option<&Path>,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .env("PATH", env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
        .env("COLUMNS", "80")
        .env("LC_ALL", "C.UTF-8")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("TMPDIR", dir)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pythonpath) = pythonpath {
        command.env("PYTHONPATH", pythonpath);
    }
    let child = command
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {}: {err}", program.to_string_lossy()));
    let mut guard = ChildGuard(child);
    let child = &mut guard.0;
    let stdout_rx = spawn_reader(child.stdout.take().expect("stdout"));
    let stderr_rx = spawn_reader(child.stderr.take().expect("stderr"));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= Duration::from_secs(20) {
                    drop(guard);
                    panic!("killed after 20s: {} {args:?}", program.to_string_lossy());
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("wait {}: {err}", program.to_string_lossy()),
        }
    };
    let stdout = stdout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("stdout thread")
        .expect("read stdout");
    let stderr = stderr_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("stderr thread")
        .expect("read stderr");
    let code = status
        .code()
        .unwrap_or_else(|| panic!("no exit code: {}", program.to_string_lossy()));
    (code, stdout, stderr)
}

// bundle_nisi.py: def main() -> int:
fn assert_same(label: &str, rust_bin: &OsStr, script: &Path, args: &[OsString], dir: &Path) -> i32 {
    let (rust_code, rust_out, rust_err) = run_cmd(rust_bin, args, dir);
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

// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn assert_receipt_same(label: &str, rust_bin: &OsStr, args: &[OsString], dir: &Path) -> i32 {
    let (rust_code, rust_out, rust_err) = run_cmd(rust_bin, args, dir);
    let launch = "import sys; from agiw import windows_worker_receipt_check as m; sys.argv[0]=\"windows_worker_receipt_check.py\"; raise SystemExit(m.main())";
    let mut py_args = vec![OsString::from("-c"), OsString::from(launch)];
    py_args.extend(args.iter().cloned());
    let root = checkout();
    let (py_code, py_out, py_err) =
        run_cmd_in(OsStr::new("python3"), &py_args, dir, &root, Some(&root));
    if rust_code != py_code || rust_out != py_out || rust_err != py_err {
        panic!(
            "{label} mismatch args={args:?}\npython exit={py_code} stdout={py_out:?} stderr={py_err:?}\nrust exit={rust_code} stdout={rust_out:?} stderr={rust_err:?}"
        );
    }
    py_code
}

// agiw/windows_worker_receipt_check.py: def main(argv=None):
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

#[test]
// bundle_nisi.py: def main() -> int:
fn bundle_nisi_matches_python() {
    let program = tool_checkout::program(env!("CARGO_BIN_EXE_bundle-nisi"), &[]);
    let bin = program.path.as_os_str();
    let script = checkout().join("bundle_nisi.py");
    let mut codes = Vec::new();

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["-h"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &[],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["--bogus"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["--destination"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["--verify", "--bogus"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_same(
        "bundle-nisi",
        bin,
        &script,
        &os_args(&["extra"]),
        scratch.path(),
    ));

    require_both_exits(&codes);
}

#[test]
// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn windows_worker_receipt_check_matches_python() {
    let program = tool_checkout::program(env!("CARGO_BIN_EXE_worker-receipt-check"), &[]);
    let bin = program.path.as_os_str();
    let mut codes = Vec::new();

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["-h"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &[],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["--bogus"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["--receipt"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["--expected-model", "model-a"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&["--mode", "nope", "--receipt", "x", "--expected-model", "m"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &os_args(&[
            "--mode",
            "job",
            "--receipt",
            "x",
            "--expected-model",
            "model-a",
        ]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-receipt.json");
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &[
            OsString::from("--receipt"),
            OsString::from(missing.as_os_str()),
            OsString::from("--expected-model"),
            OsString::from("model-a"),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-job-receipt.json");
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &[
            OsString::from("--mode"),
            OsString::from("job"),
            OsString::from("--receipt"),
            OsString::from(missing.as_os_str()),
            OsString::from("--expected-model"),
            OsString::from("model-a"),
            OsString::from("--expected-worker"),
            OsString::from("worker-a"),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let bad = scratch.path().join("not-json.txt");
    fs::write(&bad, "not json").expect("write not json");
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &[
            OsString::from("--mode"),
            OsString::from("heartbeat"),
            OsString::from("--receipt"),
            OsString::from(bad.as_os_str()),
            OsString::from("--expected-model"),
            OsString::from("model-a"),
        ],
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let bad = scratch.path().join("job-not-json.txt");
    fs::write(&bad, "").expect("write empty receipt");
    let missing_source = scratch.path().join("missing-worker.py");
    codes.push(assert_receipt_same(
        "worker-receipt-check",
        bin,
        &[
            OsString::from("--mode"),
            OsString::from("job"),
            OsString::from("--receipt"),
            OsString::from(bad.as_os_str()),
            OsString::from("--expected-model"),
            OsString::from("model-a"),
            OsString::from("--expected-worker"),
            OsString::from("worker-a"),
            OsString::from("--job-id"),
            OsString::from("job-1"),
            OsString::from("--worker-source"),
            OsString::from(missing_source.as_os_str()),
            OsString::from("--expected-sha256"),
            OsString::from("abc"),
        ],
        scratch.path(),
    ));

    require_both_exits(&codes);
}
