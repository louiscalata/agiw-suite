#![deny(warnings)]

mod tool_checkout;

use agiw_orchestrator_mcp::process::ChildGuard;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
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

// eci_tuning.py: def main(argv=None)
fn compiled_bin<'a>(hyphenated: Option<&'a str>, underscored: Option<&'a str>) -> &'a str {
    hyphenated.or(underscored).expect("compiled binary path")
}

// eci_tuning.py: def main(argv=None)
fn assert_eci_same(label: &str, rust_bin: &OsStr, args: &[OsString], dir: &Path) -> i32 {
    let (rust_code, rust_out, rust_err) = run_cmd(rust_bin, args, dir);
    let launch = "import sys; sys.argv[0]=\"eci_tuning.py\"; import eci_tuning; raise SystemExit(eci_tuning.main())";
    let mut py_args = vec![OsString::from("-c"), OsString::from(launch)];
    py_args.extend(args.iter().cloned());
    let root = checkout();
    let (py_code, py_out, py_err) =
        run_cmd_in(OsStr::new("python3"), &py_args, dir, dir, Some(&root));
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

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn assert_freeze_failure(
    label: &str,
    rust_bin: &str,
    script: &Path,
    args: &[OsString],
    dir: &Path,
) {
    let (rust_code, rust_out, rust_err) = run_cmd(OsStr::new(rust_bin), args, dir);
    let mut py_args = vec![OsString::from(script.as_os_str())];
    py_args.extend(args.iter().cloned());
    let (py_code, py_out, py_err) = run_cmd(OsStr::new("python3"), &py_args, dir);
    let rust_text = String::from_utf8_lossy(&rust_err);
    let py_text = String::from_utf8_lossy(&py_err);
    let rust_lines: Vec<&str> = rust_text.lines().collect();
    let py_line = py_text.lines().next_back().unwrap_or("");
    let rust_line = rust_lines.first().copied().unwrap_or("");
    if rust_code != 1
        || py_code != 1
        || !rust_out.is_empty()
        || !py_out.is_empty()
        || rust_lines.len() != 1
        || rust_line != py_line
    {
        panic!(
            "{label} mismatch args={args:?}\npython exit={py_code} stdout={py_out:?} stderr={py_err:?}\nrust exit={rust_code} stdout={rust_out:?} stderr={rust_err:?}"
        );
    }
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn destination_tree(root: &Path) -> Vec<(String, u32, Option<Vec<u8>>)> {
    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if path != root {
            let rel = path.strip_prefix(root).expect("prefix");
            let name = rel.to_str().expect("utf-8").to_string();
            let meta = fs::symlink_metadata(&path).expect("metadata");
            let mode = meta.permissions().mode() & 0o777;
            let data = if meta.file_type().is_file() {
                Some(fs::read(&path).expect("read"))
            } else {
                None
            };
            entries.push((name, mode, data));
        }
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            let mut kids: Vec<PathBuf> = fs::read_dir(&path)
                .expect("read_dir")
                .map(|entry| entry.expect("entry").path())
                .collect();
            kids.sort();
            stack.extend(kids);
        }
    }
    entries.sort();
    entries
}

#[test]
// eci_tuning.py: def main(argv=None)
fn eci_tuning_matches_python() {
    let program = tool_checkout::program(
        env!("CARGO_BIN_EXE_eci-tuning"),
        &["eci_tuning_catalog.json"],
    );
    let bin = program.path.as_os_str();
    let mut codes = Vec::new();

    let scratch = Scratch::new();
    codes.push(assert_eci_same(
        "eci-tuning",
        bin,
        &os_args(&["--help"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_eci_same("eci-tuning", bin, &[], scratch.path()));

    let scratch = Scratch::new();
    codes.push(assert_eci_same(
        "eci-tuning",
        bin,
        &os_args(&["not-a-command"]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing.json");
    let missing = missing.to_str().expect("utf-8");
    codes.push(assert_eci_same(
        "eci-tuning",
        bin,
        &os_args(&["validate", missing]),
        scratch.path(),
    ));

    let scratch = Scratch::new();
    codes.push(assert_eci_same(
        "eci-tuning",
        bin,
        &os_args(&["validate"]),
        scratch.path(),
    ));

    require_both_exits(&codes);
}

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn freeze_build_inputs_matches_python() {
    let bin = compiled_bin(
        option_env!("CARGO_BIN_EXE_freeze-build-inputs"),
        option_env!("CARGO_BIN_EXE_freeze_build_inputs"),
    );
    let script = checkout().join("freeze_build_inputs.py");

    let scratch = Scratch::new();
    let src = scratch.path().join("src");
    fs::create_dir_all(src.join("nested")).expect("source dir");
    let payload = src.join("nested/payload.txt");
    let executable = src.join("nested/run.sh");
    fs::write(&payload, b"nested-bytes\n").expect("write payload");
    fs::write(&executable, b"#!/bin/sh\n").expect("write executable");
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o644)).expect("chmod payload");
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).expect("chmod executable");
    let rust_dest = scratch.path().join("rust-dest");
    let py_dest = scratch.path().join("py-dest");
    let inputs = ["nested/payload.txt", "nested/run.sh"];
    let mut rust_args = vec![
        src.as_os_str().to_os_string(),
        rust_dest.as_os_str().to_os_string(),
    ];
    rust_args.extend(inputs.iter().map(|name| OsString::from(*name)));
    let mut py_args = vec![
        OsString::from(script.as_os_str()),
        src.as_os_str().to_os_string(),
        py_dest.as_os_str().to_os_string(),
    ];
    py_args.extend(inputs.iter().map(|name| OsString::from(*name)));
    let (rust_code, rust_out, rust_err) = run_cmd(OsStr::new(bin), &rust_args, scratch.path());
    let (py_code, py_out, py_err) = run_cmd(OsStr::new("python3"), &py_args, scratch.path());
    if rust_code != 0
        || py_code != 0
        || rust_out != py_out
        || rust_err != py_err
        || !rust_out.is_empty()
    {
        panic!(
            "freeze success mismatch\npython exit={py_code} stdout={py_out:?} stderr={py_err:?}\nrust exit={rust_code} stdout={rust_out:?} stderr={rust_err:?}"
        );
    }
    let rust_tree = destination_tree(&rust_dest);
    let py_tree = destination_tree(&py_dest);
    if rust_tree != py_tree {
        panic!("freeze tree mismatch\nrust={rust_tree:?}\npython={py_tree:?}");
    }
    assert!(rust_tree.iter().any(|(name, mode, data)| {
        name == "nested/run.sh"
            && *mode == 0o755
            && data.as_ref().is_some_and(|bytes| bytes == b"#!/bin/sh\n")
    }));
    assert!(rust_tree.iter().any(|(name, mode, data)| {
        name == "nested/payload.txt"
            && *mode == 0o644
            && data
                .as_ref()
                .is_some_and(|bytes| bytes == b"nested-bytes\n")
    }));

    let scratch = Scratch::new();
    let missing = scratch.path().join("missing-source");
    let dest = scratch.path().join("dest");
    assert_freeze_failure(
        "missing source",
        bin,
        &script,
        &[
            missing.as_os_str().to_os_string(),
            dest.as_os_str().to_os_string(),
        ],
        scratch.path(),
    );

    let scratch = Scratch::new();
    let real = scratch.path().join("real-src");
    fs::create_dir(&real).expect("real source");
    let link = scratch.path().join("src-link");
    symlink(&real, &link).expect("symlink source");
    let dest = scratch.path().join("dest");
    assert_freeze_failure(
        "symlinked source",
        bin,
        &script,
        &[
            link.as_os_str().to_os_string(),
            dest.as_os_str().to_os_string(),
        ],
        scratch.path(),
    );

    let scratch = Scratch::new();
    let src = scratch.path().join("src");
    fs::create_dir(&src).expect("source");
    assert_freeze_failure(
        "missing destination",
        bin,
        &script,
        &[src.as_os_str().to_os_string()],
        scratch.path(),
    );

    let scratch = Scratch::new();
    let src = scratch.path().join("src");
    fs::create_dir(&src).expect("source");
    symlink(scratch.path().join("absent"), src.join("link")).expect("symlink input");
    let dest = scratch.path().join("dest");
    assert_freeze_failure(
        "symlink input",
        bin,
        &script,
        &[
            src.as_os_str().to_os_string(),
            dest.as_os_str().to_os_string(),
            OsString::from("link"),
        ],
        scratch.path(),
    );
}
