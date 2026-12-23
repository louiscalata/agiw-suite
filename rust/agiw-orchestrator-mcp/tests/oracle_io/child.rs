use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Temp(PathBuf);

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Process {
    pub child: ChildGuard,
    stderr: File,
    _temp: Temp,
}

impl Process {
    // CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
    pub fn spawn(command: &mut Command) -> Self {
        let temp = Temp(mkdtemp("agiw-oracle-").expect("mkdtemp"));
        let path = temp.0.join("oracle.stderr");
        let writer = File::create_new(&path).expect("create oracle stderr");
        let stderr = File::open(&path).expect("open oracle stderr");
        for name in ["HOME", "TMPDIR"] {
            if !command.get_envs().any(|(key, _)| key == name) {
                command.env(name, &temp.0);
            }
        }
        let child = ChildGuard(
            command
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(writer)
                .spawn()
                .expect("start oracle"),
        );
        Self {
            child,
            stderr,
            _temp: temp,
        }
    }

    // CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
    pub fn fail(&mut self, reason: impl std::fmt::Display) -> ! {
        let child = &mut self.child.0;
        drop(child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.to_string(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Ok(None) => break "still running".to_string(),
                Err(error) => break format!("wait failed: {error}"),
            }
        };
        let mut bytes = Vec::new();
        let read = self.stderr.read_to_end(&mut bytes);
        let stderr = std::str::from_utf8(&bytes)
            .map_or_else(|_| bytes.escape_ascii().to_string(), str::to_owned);
        panic!(
            "oracle pid {}: {reason}; {status}; stderr ({read:?}):\n{stderr}",
            child.id()
        );
    }

    // CPython 3.13, Lib/subprocess.py: def check_returncode(self)
    pub fn check(&mut self) {
        match self.child.0.wait() {
            Ok(status) if status.success() => {}
            Ok(_) => self.fail("nonzero oracle exit"),
            Err(error) => self.fail(format_args!("wait: {error}")),
        }
        match self.stderr.metadata() {
            Ok(info) if info.len() == 0 => {}
            Ok(_) => self.fail("unexpected stderr"),
            Err(error) => self.fail(format_args!("stderr: {error}")),
        }
    }
}
