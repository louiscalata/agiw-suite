use std::os::unix::fs::MetadataExt;
use std::process::{Child, Command};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[test]
// mem_guard_common.py: def _ensure_private_dir(path, uid=None)
fn getuid_owns_new_files() {
    let path = std::env::temp_dir().join(format!("agiw-posix-sys-{}", std::process::id()));
    std::fs::write(&path, "x").expect("write");
    let owner = std::fs::metadata(&path).expect("stat").uid();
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
    drop(std::fs::remove_dir_all(&base));
    std::fs::create_dir_all(&base).expect("dir");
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
        let output = Command::new("python3")
            .args([
                "-I",
                "-c",
                "import sys, time; print(time.localtime(int(sys.argv[1])).tm_gmtoff)",
                &epoch.to_string(),
            ])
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
        let output = std::process::Command::new("python3")
            .args([
                "-I",
                "-c",
                "import os,sys\ntry:\n i=os.statvfs(sys.argv[1]); print(int(i.f_bavail)*int(i.f_frsize))\nexcept OSError as e: print('E', e.errno)",
                path,
            ])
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
    let output = std::process::Command::new("python3")
        .args([
            "-I",
            "-c",
            "import os\nfor n in (1, 2, 13, 17, 20, 21, 28, 40, 62, 9999): print(os.strerror(n))",
        ])
        .output()
        .expect("python3");
    let expected = String::from_utf8(output.stdout).expect("utf-8");
    let actual: Vec<String> = [1, 2, 13, 17, 20, 21, 28, 40, 62, 9999]
        .iter()
        .map(|n| agiw_posix_sys::strerror(*n))
        .collect();
    assert_eq!(expected.lines().collect::<Vec<_>>(), actual);
}
