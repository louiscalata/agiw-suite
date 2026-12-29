use super::*;
use crate::json::Parsed;
use std::cell::Cell;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

struct Oracle(Child);

impl Drop for Oracle {
    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn python(script: &str, args: &[&str]) -> String {
    let code = format!("import sys, os, json, pathlib, shlex\nassert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3,13,18)\nsys.path.insert(0, sys.argv.pop(1))\n{script}");
    let mut guard = Oracle(
        Command::new("python3")
            .args(["-I", "-B", "-c", &code])
            .arg(crate::checkout::fixture::root())
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .expect("CPython oracle"),
    );
    let mut reply = String::new();
    guard
        .0
        .stdout
        .take()
        .expect("pipe")
        .read_to_string(&mut reply)
        .expect("reply");
    assert!(guard.0.wait().expect("wait").success());
    reply.trim_end().to_string()
}

#[test]
// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn escaped_newline_matches_shlex() {
    for text in ["a\\\nb", "'a\\\nb'", "\"a\\\nb\""] {
        let expected = python("print(json.dumps(shlex.split(sys.argv[1])))", &[text]);
        let words = shell_words(text)
            .expect("shlex")
            .into_iter()
            .map(Value::string)
            .collect();
        assert_eq!(
            json::loads(&expected, json::LOADS),
            Parsed::Value(Value::Array(words))
        );
    }
}

#[test]
// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn syscall_errors_match_python() {
    #[cfg(target_os = "macos")]
    let timed_out = 60;
    #[cfg(target_os = "linux")]
    let timed_out = 110;
    let codes = [22, timed_out];
    let oracle = python(
        "print(' '.join(type(OSError(int(n), 'fixture')).__name__.upper() for n in sys.argv[1:]))",
        &["22", &timed_out.to_string()],
    );
    let actual = codes.map(|code| error_code(&std::io::Error::from_raw_os_error(code)).0);
    assert_eq!(actual.join(" "), oracle);
}

struct Record(PathBuf);

impl Drop for Record {
    // telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

thread_local! {
    pub(super) static LMSTUDIO_PROBED: Cell<bool> = const { Cell::new(false) };
}

#[test]
// online_code_repair.py: _start_local_api, telemetry.py: _require_lmstudio_running
fn model_control_explicit_fix_skips_process_probe() -> std::io::Result<()> {
    use std::fs;
    let home = Record(crate::urandom::mkdtemp("fix-").map_err(|(_, e)| std::io::Error::other(e))?);
    let root = home.0.join(".lmstudio");
    let bin = root.join("bin");
    let cli = bin.join("lms");
    fs::create_dir_all(&bin)?;
    fs::write(&cli, b"#!/bin/sh\nexit 0\n")?;
    for path in [root, bin, cli] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }

    // Prove the spy sees the shared check, independent of the model-control runner.
    LMSTUDIO_PROBED.set(false);
    assert!(require_lmstudio_running(&mut |_| CommandOutcome::TimedOut).is_err());
    assert!(LMSTUDIO_PROBED.replace(false));
    let started = crate::online_code_repair::start_local_api_in(&home.0);
    assert!(!LMSTUDIO_PROBED.get());
    assert!(matches!(started, Ok(true)), "{started:?}");
    Ok(())
}

#[test]
// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn record_changed_during_read_matches_python() {
    let directory = std::env::temp_dir().join(format!("agiw-record-race-{}", std::process::id()));
    std::fs::create_dir(&directory).expect("scratch");
    let scratch = Record(directory);
    let record = scratch.0.join("record");
    let replacement = scratch.0.join("next");
    for action in ["replace", "unlink"] {
        let prepare = || {
            for path in [&record, &replacement] {
                std::fs::write(path, b"{}").expect("file");
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .expect("mode");
            }
        };
        prepare();
        let expected = python(
            r#"
import telemetry_records
path = pathlib.Path(sys.argv[1])
read = os.read
def race(fd, size):
    os.read = read
    part = read(fd, 1)
    if sys.argv[2] == "unlink":
        path.unlink()
    else:
        path.with_name("next").replace(path)
    return part
os.read = race
try:
    telemetry_records._safe_file(path, 64)
except Exception as error:
    print(type(error).__name__.upper())
"#,
            &[record.to_str().expect("UTF-8"), action],
        );
        prepare();
        let result = safe_file_with(&record, 64, agiw_posix_sys::getuid(), |reader, bytes| {
            bytes.resize(1, 0);
            reader.read_exact(bytes)?;
            if action == "unlink" {
                std::fs::remove_file(&record)?;
            } else {
                std::fs::rename(&replacement, &record)?;
            }
            reader.read_to_end(bytes)
        });
        assert_eq!(result.expect_err("identity changed").0, expected);
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_request(lms: bool) -> CommandSpec {
    CommandSpec {
        arguments: vec!["/usr/bin/true".into()],
        limit: 2,
        timeout: Duration::from_millis(50),
        cancel: None,
        ok_codes: vec![0],
        merge_stderr: false,
        return_on_exit: lms,
        kill_process_group: true,
        env_remove: vec![],
        env_set: vec![],
    }
}

fn command_fixture(lms: bool) -> (CommandSpec, ChildGuard, PipeReader, std::io::PipeWriter) {
    let request = command_request(lms);
    let (reader, writer) = std::io::pipe().expect("pipe");
    agiw_posix_sys::set_nonblocking(&reader).expect("non-blocking");
    let mut command = Command::new(&request.arguments[0]);
    agiw_posix_sys::start_new_session(&mut command).expect("session");
    let child = command.stdout(Stdio::piped()).spawn().expect("true");
    let mut guard = ChildGuard::new(BoundedChild::spawn(|| Ok(child)).unwrap(), &request);
    let mut stdout = guard
        .child
        .as_mut()
        .expect("child")
        .stdout
        .take()
        .expect("stdout");
    assert_eq!(stdout.read(&mut [0]).expect("child EOF"), 0);
    // EOF can precede waitable exit. Keep real scheduling out of the fake clock.
    let deadline = Instant::now() + Duration::from_secs(2);
    let child = guard.child.as_ref().expect("child");
    while agiw_posix_sys::peek_exit_code(child)
        .expect("waitid")
        .is_none()
    {
        assert!(Instant::now() < deadline, "true did not exit");
        std::thread::yield_now();
    }
    (request, guard, reader, writer)
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn deadline_precedes_late_pipe_events() {
    let mut outcomes = Vec::new();
    for (lms, bytes, close) in [
        (false, "ok", true),
        (false, "big", true),
        (true, "", true),
        (true, "{}", false),
    ] {
        let (request, guard, reader, writer) = command_fixture(lms);
        let mut writer = Some(writer);
        let observer = reader.try_clone().expect("readiness probe");
        let start = Instant::now();
        let clock = Cell::new(start);
        outcomes.push(read_command(
            &request,
            guard,
            reader,
            || clock.get(),
            |_| {
                assert_eq!(clock.get(), start);
                clock.set(start + request.timeout + Duration::from_millis(1));
                writer
                    .as_mut()
                    .expect("writer")
                    .write_all(bytes.as_bytes())
                    .expect("late bytes");
                if close {
                    drop(writer.take());
                }
                let deadline = Instant::now() + Duration::from_secs(1);
                while !agiw_posix_sys::pipe_ready(&observer).expect("poll late event") {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
        ));
    }
    assert_eq!(outcomes, vec![CommandOutcome::TimedOut; 4]);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn command_preserves_leader_until_pipe_eof() {
    let (request, guard, reader, _writer) = command_fixture(false);
    let leader = guard.group;
    let seen = Cell::new(false);
    let outcome = read_command(&request, guard, reader, Instant::now, |wait| {
        seen.set(true);
        agiw_posix_sys::kill(leader, 0).expect("leader PID held while writer remains open");
        std::thread::sleep(wait);
    });
    assert!(seen.get());
    assert_eq!(outcome, CommandOutcome::TimedOut);
    assert_eq!(
        agiw_posix_sys::kill(leader, 0).unwrap_err().raw_os_error(),
        Some(3)
    ); // ESRCH
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
fn lms_held_writer_only_delivers_before_quiet_poll() {
    for (delay, expected) in [(30, b"{}".as_slice()), (110, b"".as_slice())] {
        let (mut request, mut guard, reader, mut writer) = command_fixture(true);
        request.timeout = Duration::from_secs(1);
        assert!(guard
            .child
            .as_mut()
            .expect("child")
            .wait()
            .expect("exit")
            .success());
        let start = Instant::now();
        let now = Cell::new(start);
        let write_at = start + Duration::from_millis(delay);
        let outcome = read_command(
            &request,
            guard,
            reader,
            || now.get(),
            |wait| {
                let wake = now.get() + wait;
                if now.get() < write_at && wake >= write_at {
                    writer.write_all(b"{}").expect("descendant write");
                }
                now.set(wake);
            },
        );
        assert_eq!(
            outcome,
            CommandOutcome::Exited {
                code: Some(0),
                stdout: expected.to_vec()
            }
        );
    }
}

#[test]
// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
fn lms_short_idle_pipe_matches_python() {
    let expected = python(
        r#"
import telemetry
from types import SimpleNamespace
reader, writer = os.pipe()
try:
    os.write(writer, b"{}")
    telemetry._find_lms = lambda: "lms"
    telemetry._bounded_command = lambda *args, **kw: f"{os.getuid()} llmster\n"
    telemetry._lms_environment = lambda: {}
    telemetry.subprocess.Popen = lambda *args, **kw: SimpleNamespace(
        stdout=os.fdopen(reader, "rb"), poll=lambda: 0, wait=lambda timeout: 0)
    print(json.dumps(telemetry._bounded_lms_json([], 2, timeout=0.05)))
finally:
    os.close(writer)
"#,
        &[],
    );
    let (request, mut guard, reader, mut writer) = command_fixture(true);
    assert!(guard
        .child
        .as_mut()
        .expect("child")
        .wait()
        .expect("exit")
        .success());
    writer.write_all(b"{}").expect("output");
    let clock = Cell::new(Instant::now());
    let outcome = read_command(
        &request,
        guard,
        reader,
        || clock.get(),
        |delay| clock.set(clock.get() + delay),
    );
    assert_eq!(
        outcome,
        CommandOutcome::Exited {
            code: Some(0),
            stdout: expected.into_bytes()
        }
    );
}

#[test]
// telemetry.py: def _lms_environment()
// CPython 3.13, Modules/_io/textio.c: textiowrapper_read_chunk, _io_TextIOWrapper_read_impl
fn lms_pointer_decoder_and_buffer_match_python() {
    let oracle = python(
        r#"
import io
for data in (
    ("🌐"*2047 + "\r" + "🌍"*4097).encode(),
    b"x"*4096 + b"\xed\xa0",
    b"x"*4096 + b"\xed\xa0\x80",
    b"x"*4095 + b"\r",
    b"x"*4095 + b"\r\xff",
):
    raw = io.BytesIO(data)
    text = io.TextIOWrapper(raw, encoding="utf-8")
    try:
        result = str(len(text.read(4096)))
    except UnicodeDecodeError:
        result = "invalid"
    print(raw.tell(), result)
"#,
        &[],
    );
    let mut results = Vec::new();
    for data in [
        format!("{}\r{}", "🌐".repeat(2047), "🌍".repeat(4097)).into_bytes(),
        [vec![b'x'; 4096], vec![0xed, 0xa0]].concat(),
        [vec![b'x'; 4096], vec![0xed, 0xa0, 0x80]].concat(),
        [vec![b'x'; 4095], vec![b'\r']].concat(),
        [vec![b'x'; 4095], vec![b'\r', 0xff]].concat(),
    ] {
        let mut raw = std::io::Cursor::new(data);
        let result = match read_lms_pointer(&mut raw) {
            Ok(text) => text.chars().count().to_string(),
            Err(error) if error.kind() == ErrorKind::InvalidData => "invalid".into(),
            Err(error) => error.to_string(),
        };
        results.push(format!("{} {result}", raw.position()));
    }
    assert_eq!(results.join("\n"), oracle);
}

// test_telemetry.py: test_bounded_lms_json_returns_when_sigkill_does_not_reap
fn check_pending_lms(kill_error: Option<i32>, wait_error: Option<i32>) {
    let expected = python(
        r#"
import telemetry, subprocess
from subprocess import Popen
kill_error, wait_error = map(int, sys.argv[1:])
read, write = os.pipe()
os.close(write)
calls = []
class Stuck:
    pid = 424242
    returncode = None
    stdout = os.fdopen(read, "rb")
    def poll(self):
        return None
    def wait(self, timeout=None):
        assert timeout is not None
        if calls:
            calls.append(timeout)
            if wait_error:
                # Let CPython convert waitpid's ECHILD to a successful wait.
                return Popen._try_wait(self, os.WNOHANG)[1]
        raise subprocess.TimeoutExpired("lms", timeout)
def waitpid(pid, flags):
    assert pid == Stuck.pid and flags == os.WNOHANG
    raise OSError(wait_error, "fixture")
def killpg(pid, sig):
    assert pid == Stuck.pid
    calls.append(int(sig))
    if kill_error:
        raise OSError(kill_error, "fixture")
telemetry._find_lms = lambda: "/nonexistent/lms"
telemetry._require_lmstudio_running = lambda: None
telemetry.subprocess.Popen = lambda *a, **kw: Stuck()
telemetry.os.killpg = killpg
os.waitpid = waitpid
try:
    telemetry._bounded_lms_json([], 2, timeout=0.05)
except Exception as error:
    budget = calls[1] if len(calls) == 2 and not wait_error else 0
    print(type(error).__name__.upper(), calls[0], int(len(calls) == 2), round(budget * 1e9))
"#,
        &[
            &kill_error.unwrap_or_default().to_string(),
            &wait_error.unwrap_or_default().to_string(),
        ],
    );
    let request = command_request(true);
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(writer); // EOF before the first wait, just like Stuck.stdout.

    // Closing stdin releases this leader. The fallback bounds a broken
    // implementation's blocking wait as in the Python test.
    let mut command = Command::new("python3");
    agiw_posix_sys::start_new_session(&mut command).expect("session");
    let mut child = command
        .args(["-IB", "-c", "import select; select.select([0], [], [], 3)"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("stand-in");
    let mut release = child.stdin.take();
    let output = child.stdout.take().unwrap();
    let mut guard = ChildGuard::new(BoundedChild::spawn(|| Ok(child)).unwrap(), &request);
    let pid = guard.group;
    let mut signals = Vec::new();
    let mut waited = false;
    let start = Instant::now();
    let clock = Cell::new(start);
    let outcome = read_command_with_cleanup(
        &request,
        &mut guard,
        reader,
        || clock.get(),
        |delay| {
            assert!(!delay.is_zero() && clock.get() < start + Duration::from_secs(1));
            clock.set(clock.get() + delay);
        },
        |group, signal| {
            signals.push((group, signal));
            kill_error.map_or(Ok(()), |code| Err(std::io::Error::from_raw_os_error(code)))
        },
        |child| {
            assert_eq!(child.id() as i32, pid);
            let first = !waited;
            waited = true;
            if wait_error == Some(ECHILD) {
                drop(release.take());
                child.wait().expect("reap outside the guard");
                return Err(agiw_posix_sys::peek_exit_code(child).unwrap_err());
            }
            if let Some(code) = wait_error {
                return Err(std::io::Error::from_raw_os_error(code));
            }
            if first {
                // Force a fractional last sleep to catch a full-tick overshoot.
                clock.set(clock.get() + Duration::from_micros(250));
            }
            Ok(None)
        },
    );
    let kind = match outcome {
        CommandOutcome::TimedOut => "TIMEOUTERROR",
        CommandOutcome::ReadFailed(error) => error.0,
        other => panic!("expected pending leader, got {other:?}"),
    };
    let cleanup = clock.get() - start - request.timeout;
    let (expected_kind, trace) = expected.split_once(' ').expect("oracle exception");
    let (events, nanos) = trace.rsplit_once(' ').expect("oracle budget");
    assert_eq!(kind, expected_kind);
    assert_eq!(cleanup, Duration::from_nanos(nanos.parse().unwrap()));
    assert_eq!(signals, [(-pid, agiw_posix_sys::SIGKILL)]);
    assert_eq!(format!("{} {}", signals[0].1, u8::from(waited)), events);
    if wait_error == Some(ECHILD) {
        assert!(
            guard.child.is_none(),
            "ECHILD must not enqueue a dead handle"
        );
        return;
    }
    let child = guard.child.as_ref().expect("pending leader");
    assert_eq!(agiw_posix_sys::peek_exit_code(child).expect("waitid"), None);
    drop(guard);

    // A new sample must neither wait for nor signal a still-pending leader.
    let mut next = request;
    next.timeout = Duration::from_secs(2);
    assert!(matches!(system_run(&next), CommandOutcome::Exited { .. }));
    // Only this child holds the silent writer. Even a zombie would give EOF.
    assert!(!agiw_posix_sys::pipe_ready(&output).expect("leader stdout"));
    drop(release);

    // After stdin closes, a later sample must reap the real child.
    let deadline = Instant::now() + next.timeout;
    loop {
        assert!(matches!(system_run(&next), CommandOutcome::Exited { .. }));
        match agiw_posix_sys::kill(pid, 0) {
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(3)); // ESRCH
                break;
            }
            Ok(()) => {
                assert!(
                    Instant::now() < deadline,
                    "leader not reaped on later samples"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[test]
// test_telemetry.py: test_bounded_lms_json_returns_when_sigkill_does_not_reap
fn lms_pending_after_sigkill_matches_python() {
    check_pending_lms(None, None);
}

#[test]
// CPython subprocess.Popen._try_wait and telemetry.py: _bounded_lms_json finally
fn lms_echild_matches_python() {
    check_pending_lms(None, Some(ECHILD));
}

#[test]
// telemetry.py: _bounded_lms_json finally
fn lms_cleanup_errors_match_python() {
    for errno in [22, 3, 1, 13] {
        // EINVAL, ESRCH, EPERM, EACCES
        check_pending_lms(Some(errno), None);
    }
    for errno in [5, 1, 3] {
        // EIO, EPERM, ESRCH
        check_pending_lms(None, Some(errno));
    }
}
