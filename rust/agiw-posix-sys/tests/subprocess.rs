use agiw_posix_sys::subprocess::{spawn, spawn_closed};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

struct Directory(PathBuf);

impl Drop for Directory {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
fn check(child: Child, expected: &[u8]) {
    let mut child = ChildGuard(child);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    assert_eq!(child.0.wait().unwrap().code(), Some(0), "{stderr:?}");
    assert_eq!(stderr, b"");
    assert_eq!(stdout, expected);
}

// CPython 3.13, Modules/_posixsubprocess.c: child_exec
fn command(home: &Path, program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(home)
        .process_group(0)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
// CPython 3.13, Modules/_posixsubprocess.c: child_exec
fn exec_errors_descriptors_and_groups() {
    let path = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("agiw-spawn-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let home = Directory(path);
    let bad = home.0.join("bad");
    let denied = home.0.join("denied");
    let missing = home.0.join("missing");
    fs::write(&bad, "exit 0\n").unwrap();
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&denied, "").unwrap();
    for (paths, errno) in [
        ([&bad, &denied], 8),
        ([&denied, &bad], 13),
        ([&bad.join("child"), &missing], 2),
        ([&missing, &bad.join("child")], 20),
    ] {
        for inherit in [true, false] {
            let result = spawn(
                command(&home.0, paths[0]),
                &paths.map(PathBuf::clone),
                inherit,
            );
            let error = result.map(ChildGuard).err().expect("exec must fail");
            assert_eq!(error.raw_os_error(), Some(errno));
        }
    }
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file() && agiw_posix_sys::access_executable(path))
        .unwrap();
    let held = File::open(&bad).unwrap();
    agiw_posix_sys::set_inheritable(&held).unwrap();
    let probe = || {
        let mut cmd = command(&home.0, &executable);
        cmd.args(["-I", "-B", "-c", include_str!("subprocess.pyfragment")])
            .arg(held.as_raw_fd().to_string());
        cmd
    };
    check(probe().spawn().unwrap(), b"True\n");
    check(spawn_closed(&mut probe()).unwrap(), b"False\n");
    check(
        spawn(probe(), &[missing, executable.clone()], false).unwrap(),
        b"False\n",
    );
    check(probe().spawn().unwrap(), b"True\n");
}
