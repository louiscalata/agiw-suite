use super::*;
use std::cell::Cell;
use std::process::{Command, Stdio};

const MODE: &str = "AGIW_TEST_SETATTR";
const PROMPT: &str = "PIN shown on the other machine: ";

thread_local! {
    static FAILURE: Cell<usize> = const { Cell::new(0) };
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

// getpass.py: def unix_getpass(prompt, stream)
pub(super) fn before_set() -> io::Result<()> {
    if FAILURE.get() != 0 {
        CALLS.set(CALLS.get() + 1);
        if CALLS.get() == FAILURE.get() {
            return Err(io::Error::from_raw_os_error(5));
        }
    }
    Ok(())
}

// getpass.py: def unix_getpass(prompt, stream)
fn run(mut command: Command, fail: usize) -> (i32, String) {
    let (master, slave) = tests::open_pty_pair().unwrap();
    crate::set_nonblocking(&master).unwrap();
    let home = std::env::temp_dir();
    command
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("XDG_STATE_HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env(MODE, fail.to_string())
        .current_dir(&home)
        .stdin(slave.try_clone().unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    crate::start_new_session(&mut command).unwrap();
    let mut child = tests::ChildGuard(command.spawn().unwrap());
    let mut err = child.0.stderr.take().unwrap();
    crate::set_nonblocking(&err).unwrap();
    let mut seen = Vec::new();
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        assert!(std::time::Instant::now() < limit);
        let mut buf = [0; 128];
        match err.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            Err(_) => panic!("prompt read"),
        }
        if seen.ends_with(PROMPT.as_bytes()) {
            tests::write_all(&master, b"x\n").unwrap();
            break;
        }
    }
    let status = child.wait_bounded().unwrap().code().unwrap();
    match err.read_to_end(&mut seen) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
        result => {
            result.unwrap();
        }
    }
    if fail == 1 {
        assert_ne!(tcgetattr(slave.as_raw_fd()).unwrap().c_lflag & ECHO, 0);
    }
    (status, String::from_utf8(seen).unwrap())
}

// getpass.py: def unix_getpass(prompt, stream)
fn compare(fail: usize, test: &str) {
    if std::env::var_os(MODE).is_some() {
        FAILURE.set(fail);
        let result = read_from_stdio(PROMPT);
        let status = match result {
            Ok(value) if value == "x" => 0,
            Ok(_) => 2,
            Err(PasswordError::Restore(error)) => error.raw_os_error().unwrap_or(1),
            Err(_) => 1,
        };
        std::process::exit(if CALLS.get() == 2 { status } else { 3 });
    }
    let mut python = Command::new(tests::oracle_io::python());
    python.args([
        "-I",
        "-B",
        "-c",
        include_str!("../../tests/r6_restore.pyfragment"),
        concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
    ]);
    let expected = run(python, fail);
    assert_eq!(expected.0, if fail == 1 { 0 } else { 5 });
    let mut rust = Command::new(std::env::current_exe().unwrap());
    rust.args(["--exact", &format!("gap_getpass::r6_restore::{test}")]);
    assert_eq!(run(rust, fail), expected);
}

#[test]
// getpass.py: def unix_getpass(prompt, stream)
fn restore_failure() {
    compare(2, "restore_failure");
}

#[test]
// getpass.py: def fallback_getpass(prompt, stream)
fn echo_failure() {
    compare(1, "echo_failure");
}
