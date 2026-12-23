use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    // CPython 3.13, Lib/subprocess.py: def __exit__(self, exc_type, value, traceback)
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
// CPython 3.13, Lib/socket.py: def get_inheritable(self)
fn socket_descriptor_parity() {
    let seed = std::env::var("AGIW_FUZZ_SEED").unwrap_or_else(|_| "335".into());
    let n = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse::<usize>().unwrap());
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file() && crate::access_executable(path))
        .expect("python3 on PATH");
    let mut child = ChildGuard(
        Command::new(std::path::absolute(python).unwrap())
            .args(["-I", "-B", "-c", include_str!("../socket.pyfragment")])
            .arg(seed)
            .arg(n.to_string())
            .env_clear()
            .env("HOME", std::env::temp_dir())
            .env("TMPDIR", std::env::temp_dir())
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = std::io::read_to_string(child.0.stdout.take().unwrap()).unwrap();
    let stderr = std::io::read_to_string(child.0.stderr.take().unwrap()).unwrap();
    assert_eq!(child.0.wait().unwrap().code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(output.lines().count(), n + 6);
    for row in output.lines() {
        let mut fields = row.splitn(3, ' ');
        let family = fields.next().unwrap().parse().unwrap();
        let kind = fields.next().unwrap().parse().unwrap();
        let result = match super::socket_fd(family, kind) {
            Ok(socket) => {
                let flags = crate::descriptor_flags(socket.as_raw_fd()).unwrap();
                u8::from(flags & crate::FD_CLOEXEC == 0).to_string()
            }
            Err(error) => {
                let class = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    "PERMISSIONERROR"
                } else {
                    "OSERROR"
                };
                let code = error.raw_os_error().unwrap();
                format!("{class} [Errno {code}] {}", crate::strerror(code))
            }
        };
        assert_eq!(result, fields.next().unwrap(), "{row}");
    }
}
