use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
fn python_interpreter() -> PathBuf {
    let path = std::env::var_os("PATH")
        .or_else(agiw_posix_sys::default_search_path)
        .filter(|path| !path.is_empty())
        .expect("nonempty interpreter search path");
    let executable = std::env::split_paths(&path)
        .map(|directory| directory.join("python3"))
        .find(|file| file.is_file() && agiw_posix_sys::access_executable(file))
        .expect("python3 on PATH");
    std::path::absolute(executable).expect("absolute interpreter path")
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn python(script: &str) -> Command {
    let mut command = Command::new(python_interpreter());
    command.args(["-I", "-B", "-c"]).arg(format!(
        "import os, sys\nassert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3, 13, 18)\n{script}"
    ));
    command
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn output(command: &mut Command) -> Vec<u8> {
    let mut child = ChildGuard(command.stdout(Stdio::piped()).spawn().expect("spawn"));
    let mut bytes = Vec::new();
    child
        .0
        .stdout
        .take()
        .expect("pipe")
        .read_to_end(&mut bytes)
        .expect("read");
    assert!(child.0.wait().expect("wait").success());
    bytes
}

#[test]
// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
fn python_is_absolute_before_child_path_changes() {
    let mut command = python(include_str!("python_interpreter.pyfragment"));
    let executable = Path::new(command.get_program()).to_path_buf();
    assert!(executable.is_absolute());
    command
        .arg(executable.parent().expect("interpreter directory"))
        .env("PATH", "");
    assert_eq!(output(&mut command), executable.into_os_string().into_vec());
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn session_closes_inheritable_fds_on_every_spawn() {
    let file = std::fs::File::open("Cargo.toml").expect("file");
    let mut command = python(
        r#"
import errno
try:
    inherited = os.path.samestat(os.fstat(int(sys.argv[1])), os.stat("Cargo.toml"))
except OSError as exc:
    assert exc.errno == errno.EBADF
    inherited = False
sys.stdout.buffer.write(bytes([inherited, os.getsid(0) == os.getpid()]))
"#,
    );
    command.arg(file.as_raw_fd().to_string());
    assert_eq!(output(&mut command), [0, 0]);
    agiw_posix_sys::set_inheritable(&file).expect("inheritable");
    assert_eq!(output(&mut command), [1, 0]);
    agiw_posix_sys::start_new_session(&mut command).expect("session");
    assert_eq!(output(&mut command), [0, 1]);
    assert_eq!(output(&mut command), [0, 1]);
}

#[test]
// telemetry.py: def _find_lms() -> str | None
fn access_executable_matches_python() {
    let paths = ["/bin/sh", "/bin", "Cargo.toml", "no-such-lms"];
    let expected = output(
        python("sys.stdout.buffer.write(bytes(os.access(p, os.X_OK) for p in sys.argv[1:]))")
            .args(paths),
    );
    assert_eq!(
        paths
            .map(|p| u8::from(agiw_posix_sys::access_executable(p.as_ref())))
            .as_slice(),
        expected
    );
}

#[test]
// telemetry.py: def _find_lms() -> str | None
fn default_search_path_matches_python() {
    let expected = output(&mut python(
        "sys.stdout.buffer.write(os.fsencode(os.confstr('CS_PATH')))",
    ));
    assert_eq!(
        agiw_posix_sys::default_search_path(),
        Some(std::ffi::OsString::from_vec(expected))
    );
}

#[test]
// telemetry.py: def _listener_executable(pid: int) -> str | None
fn process_path_matches_python() {
    let oracle = r#"
sys.path.insert(0, "../..")
import telemetry
path = telemetry._listener_executable(int(sys.argv[1]))
sys.stdout.buffer.write(os.fsencode(path or ""))
"#;
    for pid in [i32::try_from(std::process::id()).expect("pid"), i32::MAX] {
        let expected = output(python(oracle).arg(pid.to_string()));
        assert_eq!(
            agiw_posix_sys::process_path(pid),
            (!expected.is_empty()).then(|| std::ffi::OsString::from_vec(expected))
        );
    }
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn pipe_reader_can_be_nonblocking() {
    use std::io::{Read, Write};
    let (mut reader, mut writer) = std::io::pipe().expect("pipe");
    agiw_posix_sys::set_nonblocking(&reader).expect("nonblocking");
    assert!(!agiw_posix_sys::pipe_ready(&reader).expect("no writer data"));
    let mut buffer = [0_u8; 1];
    assert_eq!(
        reader.read(&mut buffer).expect_err("empty pipe").kind(),
        std::io::ErrorKind::WouldBlock
    );
    writer.write_all(b"x").expect("write");
    assert!(agiw_posix_sys::pipe_ready(&reader).expect("readable"));
    assert_eq!(reader.read(&mut buffer).expect("read"), 1);
    assert_eq!(buffer, *b"x");
    drop(writer);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !agiw_posix_sys::pipe_ready(&reader).expect("poll for EOF") {
        assert!(std::time::Instant::now() < deadline, "writer still open");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(reader.read(&mut buffer).expect("EOF"), 0);
}

#[test]
// mem_guard_common.py: def _ensure_private_dir(path, uid=None)
fn getuid_owns_new_files() {
    let path = std::env::temp_dir().join(format!("agiw-posix-sys-{}", std::process::id()));
    let file = std::fs::File::create_new(&path).expect("exclusive fixture");
    let owner = file.metadata().expect("stat").uid();
    std::fs::remove_file(&path).expect("cleanup");
    assert_eq!(agiw_posix_sys::getuid(), owner);
}

#[test]
// CPython 3.13, Modules/posixmodule.c: os.kill(pid, signal)
fn kill_reports_errno_and_delivers_signals() {
    let missing = agiw_posix_sys::kill(i32::MAX, 0).expect_err("no such pid");
    assert_eq!(missing.raw_os_error(), Some(3));
    let mut child = ChildGuard(
        Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep"),
    );
    let pid = i32::try_from(child.0.id()).expect("pid");
    agiw_posix_sys::kill(pid, 0).expect("child exists");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGSTOP).expect("stop");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGCONT).expect("continue");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGTERM).expect("terminate");
    let status = child.0.wait().expect("wait");
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(agiw_posix_sys::SIGTERM));
}

#[test]
// mem_guard_common.py: def _read_small_json(path, ...)
fn open_flags_match_the_platform() {
    use std::os::unix::fs::OpenOptionsExt;
    let base = std::env::temp_dir().join(format!("agiw-posix-flags-{}", std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&base)
        .expect("private fixture");
    std::fs::write(base.join("file"), "x").expect("file");
    std::os::unix::fs::symlink(base.join("file"), base.join("link")).expect("link");
    let open = |name: &str, flags: i32| {
        std::fs::File::options()
            .read(true)
            .custom_flags(flags)
            .open(base.join(name))
            .map(drop)
            .map_err(|error| error.raw_os_error())
    };
    assert_eq!(
        open("link", agiw_posix_sys::O_NOFOLLOW),
        Err(Some(if cfg!(target_os = "linux") { 40 } else { 62 }))
    );
    assert_eq!(open("file", agiw_posix_sys::O_DIRECTORY), Err(Some(20)));
    assert_eq!(
        open(
            "file",
            agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK
        ),
        Ok(())
    );
    assert_eq!(open(".", agiw_posix_sys::O_DIRECTORY), Ok(()));
    std::fs::remove_dir_all(&base).expect("cleanup");
}

#[test]
// mem_guard.py: def _protected(self, tree)
fn getppid_is_the_parent_of_a_child() {
    let output = Command::new("sh")
        .args(["-c", "echo $PPID"])
        .output()
        .expect("sh");
    let parent: u32 = String::from_utf8(output.stdout)
        .expect("UTF-8")
        .trim()
        .parse()
        .expect("pid");
    assert_eq!(parent, std::process::id());
    assert!(agiw_posix_sys::getppid() > 0);
}

#[test]
// mem_guard.py: def same_start(recorded, current)
fn utc_offset_matches_date() {
    for zone in [
        "UTC0",
        "America/Los_Angeles",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
    ] {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "utc_offset_child", "--nocapture"])
            .env("TZ", zone)
            .env("AGIW_UTC_OFFSET_CHILD", "1")
            .output()
            .expect("child");
        assert!(
            output.status.success(),
            "{zone}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
// mem_guard.py: def same_start(recorded, current)
fn utc_offset_child() {
    if std::env::var("AGIW_UTC_OFFSET_CHILD").is_err() {
        return;
    }
    for epoch in [0_i64, 1_700_000_000, 1_719_800_000, 1_735_700_000] {
        let output = python("import sys, time; print(time.localtime(int(sys.argv[1])).tm_gmtoff)")
            .arg(epoch.to_string())
            .output()
            .expect("python3");
        assert!(output.status.success(), "python3 localtime");
        let text = String::from_utf8(output.stdout).expect("UTF-8");
        assert_eq!(
            agiw_posix_sys::utc_offset(epoch),
            Some(text.trim().parse().expect("offset")),
            "epoch {epoch}"
        );
    }
}

#[test]
// mem_guard_probes.py: def vm_free(self)
fn statvfs_available_matches_python() {
    for path in ["/", "/tmp", "/nonexistent-agiw"] {
        let output = python(
                "import os,sys\ntry:\n i=os.statvfs(sys.argv[1]); print(int(i.f_bavail)*int(i.f_frsize))\nexcept OSError as e: print('E', e.errno)",
            )
            .arg(path)
            .output()
            .expect("python3");
        let expected = String::from_utf8(output.stdout).expect("utf-8");
        let actual = match agiw_posix_sys::statvfs_available(std::path::Path::new(path)) {
            Ok(bytes) => bytes.to_string(),
            Err(error) => format!("E {}", error.raw_os_error().expect("errno")),
        };
        let expected = expected.trim();
        if expected.starts_with('E') {
            assert_eq!(expected, actual, "{path}");
        } else {
            let python: u128 = expected.parse().expect("bytes");
            let rust: u128 = actual.parse().expect("bytes");
            assert!(
                python.abs_diff(rust) < 64 << 20,
                "{path}: {python} vs {rust}"
            );
        }
    }
    assert!(agiw_posix_sys::statvfs_available(std::path::Path::new("a\0b")).is_err());
}

#[test]
// mem_guard.py: def _ctypes_sysctl(name, size)
fn sysctl_by_name_reads_memsize_on_macos_only() {
    let memsize = agiw_posix_sys::sysctl_by_name("hw.memsize", 8);
    if cfg!(target_os = "macos") {
        assert_eq!(memsize.map(|raw| raw.len()), Some(8));
        assert_eq!(agiw_posix_sys::sysctl_by_name("agiw.no.such", 8), None);
    } else {
        assert_eq!(memsize, None);
    }
}

#[test]
// CPython 3.13, Modules/posixmodule.c: os.strerror(code)
fn strerror_matches_python() {
    let output = python(
        "import os\nfor n in (1, 2, 13, 17, 20, 21, 28, 40, 62, 9999): print(os.strerror(n))",
    )
    .output()
    .expect("python3");
    let expected = String::from_utf8(output.stdout).expect("utf-8");
    let actual: Vec<String> = [1, 2, 13, 17, 20, 21, 28, 40, 62, 9999]
        .iter()
        .map(|n| agiw_posix_sys::strerror(*n))
        .collect();
    assert_eq!(expected.lines().collect::<Vec<_>>(), actual);
}

#[test]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn observing_exit_keeps_pid_until_wait() {
    use std::os::unix::process::ExitStatusExt;
    use std::time::{Duration, Instant};
    for (script, code) in [("exit 7", 7), ("kill -TERM $$", -15)] {
        let mut guard = ChildGuard(
            Command::new("/bin/sh")
                .args(["-c", script])
                .spawn()
                .expect("child"),
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while agiw_posix_sys::peek_exit_code(&guard.0)
            .expect("peek")
            .is_none()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            agiw_posix_sys::peek_exit_code(&guard.0).expect("second peek"),
            Some(code)
        );
        let status = guard.0.wait().expect("still waitable");
        assert_eq!(
            status.code().or_else(|| status.signal().map(|sig| -sig)),
            Some(code)
        );
    }
}

#[test]
fn exclusive_rename_stays_in_the_open_directory() {
    use agiw_posix_sys::at::rename_no_replace_at;
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    let base = std::env::temp_dir().join(format!("agiw-publish-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let parent = base.join("parent");
    let moved = base.join("moved");
    fs::create_dir(&parent).unwrap();
    let directory = fs::File::open(&parent).unwrap();
    fs::write(parent.join("stage"), b"original").unwrap();
    fs::rename(&parent, &moved).unwrap();
    fs::create_dir(&parent).unwrap();
    fs::write(parent.join("stage"), b"other").unwrap();
    fs::write(moved.join("target"), b"keep").unwrap();
    let publish = || rename_no_replace_at(&directory, "stage".as_ref(), "target".as_ref());
    assert_eq!(
        publish().unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(moved.join("target")).unwrap(), b"keep");
    fs::remove_file(moved.join("target")).unwrap();
    publish().unwrap();
    assert_eq!(fs::read(moved.join("target")).unwrap(), b"original");
    assert_eq!(fs::read(parent.join("stage")).unwrap(), b"other");
    fs::remove_dir_all(base).unwrap();
}
