#[path = "oracle_io/python.rs"]
mod interpreter;
mod python_version;

use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Home(PathBuf);

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Eof,
    Interrupt,
    Ignored,
}

impl Home {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn new() -> Self {
        Self(mkdtemp("mem-guard-live-").expect("mkdtemp"))
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn command(&self, exe: &str) -> Command {
        let mut cmd = if exe == "python3" {
            Command::new(interpreter::python())
        } else {
            Command::new(exe)
        };
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &self.0)
            .env("TMPDIR", &self.0)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .current_dir(&self.0)
            .stdout(File::create(self.0.join("out")).expect("stdout"))
            .stderr(File::create(self.0.join("err")).expect("stderr"));
        cmd
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn cli(&self, python: bool) -> Command {
        if python {
            let mut cmd = self.command("python3");
            cmd.arg(script());
            cmd
        } else {
            self.command(env!("CARGO_BIN_EXE_mem-guard"))
        }
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn run(
        &self,
        cmd: &mut Command,
        mut input: &[u8],
        mode: Input,
    ) -> (Option<i32>, Vec<u8>, String) {
        let (reader, mut pipe) = std::io::pipe().expect("stdin");
        cmd.stdin(reader.try_clone().expect("copy stdin"));
        let mut child = ChildGuard(cmd.spawn().expect("start CLI"));
        let deadline = Instant::now() + Duration::from_secs(12);
        let failure = |child: &mut ChildGuard, reason: &str| -> ! {
            let status = match child.0.try_wait() {
                Ok(Some(status)) => status.to_string(),
                Ok(None) => "still running".to_owned(),
                Err(error) => format!("wait failed: {error}"),
            };
            let errors = fs::read(self.0.join("err"))
                .unwrap_or_else(|e| panic!("{reason}: {status}: read stderr: {e}"));
            panic!("{reason}: {status}\n{}", String::from_utf8_lossy(&errors));
        };
        agiw_posix_sys::set_nonblocking(&pipe)
            .unwrap_or_else(|e| failure(&mut child, &format!("nonblocking stdin: {e}")));
        while !input.is_empty() {
            if Instant::now() >= deadline {
                failure(&mut child, "stdin timeout");
            }
            match pipe.write(input) {
                Ok(0) => failure(&mut child, "stdin closed"),
                Ok(count) => input = &input[count..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => failure(&mut child, &format!("write stdin: {e}")),
            }
        }
        if mode != Input::Eof {
            while agiw_posix_sys::pipe_ready(&reader)
                .unwrap_or_else(|e| failure(&mut child, &format!("pending bytes: {e}")))
            {
                if Instant::now() >= deadline {
                    failure(&mut child, "hook did not drain stdin");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(25));
            let pid = i32::try_from(child.0.id()).expect("child pid");
            agiw_posix_sys::kill(pid, agiw_posix_sys::SIGINT).expect("interrupt hook");
        }
        if mode != Input::Interrupt {
            drop(pipe);
        }
        loop {
            if let Some(status) = child.0.try_wait().expect("poll child") {
                return (
                    status.code(),
                    fs::read(self.0.join("out"))
                        .unwrap_or_else(|e| failure(&mut child, &format!("read stdout: {e}"))),
                    fs::read_to_string(self.0.join("err"))
                        .unwrap_or_else(|e| failure(&mut child, &format!("read stderr: {e}"))),
                );
            }
            if Instant::now() >= deadline {
                failure(&mut child, "child timeout");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mem_guard.py")
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn byte_arguments_match_python() {
    python_version::require_python();
    let home = Home::new();
    let literal = "\u{d7ff}\u{10f800}\u{d7ff}\u{10f7ff}".as_bytes();
    let mixed = [b"\xff".as_slice(), literal, b"\x80"].concat();
    for (args, bytes, input) in [
        (&["hook"][..], &b"\xff"[..], r#"{"tool_name":"Read"}"#),
        (&["hook"], b"\xff", "{}"),
        (&["status"], b"\xff", ""),
        (&["status"], b"x\xff\x80\\udc80", ""),
        (&["status"], b"--json=\x80", ""),
        (&["status"], literal, ""),
        (&["status"], &mixed, ""),
        (&["register", "--pid"], &mixed, ""),
        (&[], b"\xff", ""),
        (&["admit", "--need"], b"2\xfe'\\\x80", ""),
        (&["register", "--pid"], b"\xff", ""),
        (&["admit", "--need", "1", "--kind"], b"heavy\xff", ""),
    ] {
        let run = |python| {
            home.run(
                home.cli(python).args(args).arg(OsStr::from_bytes(bytes)),
                input.as_bytes(),
                Input::Eof,
            )
        };
        let expected = run(true);
        assert_eq!(run(false), expected, "{args:?} {bytes:?}");
    }
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard.py: def _cmd_register(ctx, args)
fn byte_labels_are_cleaned_like_python() {
    python_version::require_python();
    let base = Home::new();
    let job = ChildGuard(base.command("/bin/sleep").arg("60").spawn().expect("job"));
    let pid = job.0.id().to_string();
    for label in [
        &b"worker\xff\x80name"[..],
        b"\xff",
        b"\xe2\x82\xac \\\\udc80 \x80inside",
        b"x\xe2\x80\xff\x80\xee\x80\x80y",
    ] {
        let run = |python| {
            let home = Home::new();
            home.run(
                home.cli(python)
                    .args(["register", "--json", "--pid", &pid, "--label"])
                    .arg(OsStr::from_bytes(label)),
                b"",
                Input::Eof,
            )
        };
        let expected = run(true);
        assert_eq!(expected.0, Some(0), "{expected:?}");
        assert_eq!(run(false), expected, "{label:?}");
    }
}

#[test]
// mem_guard_common.py: def _ensure_private_dir(path, uid=None)
fn byte_home_keeps_state_under_original_path() {
    use agiw_orchestrator_mcp::mem_guard_common::ensure_private_dir;
    python_version::require_python();
    let home = Home::new();
    let dir = home.0.join(OsStr::from_bytes(b"home-\xff"));
    let root = dir.join(".local/state/agiw/mem-guard");
    let expected = home.run(
        home.command("python3")
            .env("HOME", &dir)
            .args([
                "-IB",
                "-c",
                r#"
import sys
sys.path.insert(0, sys.argv[1])
import mem_guard as g
try:
    g._ensure_private_dir(g.STATE_ROOT)
except OSError as error:
    print(type(error).__name__.upper(), str(error))
else:
    print("OK")
"#,
            ])
            .arg(script().parent().expect("repository")),
        b"",
        Input::Eof,
    );
    assert_eq!(expected.0, Some(0), "{expected:?}");
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("reset temporary state");
    }
    let actual = match ensure_private_dir(&root, agiw_posix_sys::getuid()) {
        Ok(()) => "OK".to_string(),
        Err(e) => format!("{} {}", e.code(), e.text()),
    };
    assert_eq!(
        actual,
        String::from_utf8(expected.1)
            .expect("diagnostic")
            .trim_end()
    );
    let compare = |python| {
        home.run(
            home.cli(python).env("HOME", &dir).arg("resume-all"),
            b"",
            Input::Eof,
        )
    };
    let expected = compare(true);
    assert_eq!(compare(false), expected);
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn blocked_hook_interrupt_matches_python() {
    hook_pipe(false);
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn inherited_sigint_ignore_matches_python() {
    hook_pipe(true);
}

// mem_guard.py: def _read_stdin(stream, limit)
fn hook_pipe(ignore: bool) {
    python_version::require_python();
    let home = Home::new();
    let mut input = br#"{"tool_name":"Read"}"#.to_vec();
    input.resize(agiw_orchestrator_mcp::mem_guard::HOOK_MAX, b' ');
    let run = |python| {
        let mut command = home.command("python3");
        command
            .args([
                "-IB",
                "-c",
                r#"
import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_IGN if sys.argv[1] == "ignore" else signal.SIG_DFL)
os.execvp(sys.argv[2], sys.argv[2:])
"#,
            ])
            .arg(if ignore { "ignore" } else { "default" });
        if python {
            command.arg("python3").arg(script());
        } else {
            command.arg(env!("CARGO_BIN_EXE_mem-guard"));
        }
        home.run(
            command.arg("hook"),
            &input,
            if ignore {
                Input::Ignored
            } else {
                Input::Interrupt
            },
        )
    };
    let expected = run(true);
    assert_eq!(expected.0, Some(if ignore { 0 } else { 2 }), "{expected:?}");
    assert_eq!(run(false), expected);
}

#[test]
// mem_guard.py: def _parser()
fn tty_width_matches_python() {
    python_version::require_python();
    let home = Home::new();
    let run = |python, width, columns: Option<&str>, args: &[&str]| {
        let mut cmd = home.command("python3");
        cmd.args([
            "-IB",
            "-c",
            r#"
import errno, os, select, subprocess, sys, termios, time, tty
master, slave = os.openpty()
tty.setraw(slave)
termios.tcsetwinsize(slave, (24,int(sys.argv[1])))
with subprocess.Popen(sys.argv[2:], stdout=slave) as child:
    os.close(slave)
    try:
        deadline = time.monotonic() + 5
        while select.select([master], [], [], max(0, deadline - time.monotonic()))[0]:
            try:
                data = os.read(master, 4096)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not data:
                break
            sys.stdout.buffer.write(data)
        code = child.wait(timeout=1)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
sys.exit(code)
"#,
        ])
        .arg(width);
        if let Some(value) = columns {
            cmd.env("COLUMNS", value);
        }
        if python {
            cmd.arg("python3").arg(script());
        } else {
            cmd.arg(env!("CARGO_BIN_EXE_mem-guard"));
        }
        home.run(cmd.args(args), b"", Input::Eof)
    };
    for (width, columns, args) in [
        ("50", None, &["--help"][..]),
        ("120", None, &["--help"]),
        ("52", Some("bad"), &["admit", "--help"]),
        ("57", Some("0"), &["admit", "--bad"]),
        ("120", Some("45"), &["--help"]),
    ] {
        let expected = run(true, width, columns, args);
        assert_eq!(
            expected.0,
            Some(if args.contains(&"--help") { 0 } else { 2 }),
            "{expected:?}"
        );
        let actual = run(false, width, columns, args);
        assert_eq!(actual, expected, "{width} {columns:?} {args:?}");
    }
}
