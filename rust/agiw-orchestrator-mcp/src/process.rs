use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

pub struct ChildGuard(pub Child);

impl Drop for ChildGuard {
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    Undecodable,
    TimedOut,
    NotStarted(ErrorKind),
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout) reader thread
fn drain(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        pipe.read_to_end(&mut buffer).expect("read child pipe");
        drop(sender.send(buffer));
    });
    receiver
}

// CPython 3.13, Lib/subprocess.py: def _remaining_time(self, endtime)
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs) TimeoutExpired branch
fn expire(child: &mut Child, interrupted: bool) -> Outcome {
    child.kill().expect("kill child");
    child.wait().expect("reap child");
    if interrupted {
        Outcome::Exited {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
        }
    } else {
        Outcome::TimedOut
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run(
    argv: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    timeout: Duration,
) -> Outcome {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    if let Some(directory) = cwd {
        command.current_dir(directory);
    }
    capture(command, timeout, false)
}

// mem_guard.py: def _run(runner, args, timeout, env=None)
pub fn run_interruptible(
    argv: &[impl AsRef<OsStr>],
    timeout: Duration,
    env: Option<&[(&str, &str)]>,
) -> Outcome {
    if agiw_posix_sys::interrupted() {
        return Outcome::NotStarted(ErrorKind::Interrupted);
    }
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    if let Some(pairs) = env {
        command.env_clear().envs(pairs.iter().copied());
    }
    capture(command, timeout, true)
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
fn capture(mut command: Command, timeout: Duration, interruptible: bool) -> Outcome {
    let deadline = Instant::now() + timeout;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut guard = match command.spawn() {
        Ok(child) => ChildGuard(child),
        Err(error) => return Outcome::NotStarted(error.kind()),
    };
    let child = &mut guard.0;
    let stdout = drain(child.stdout.take().expect("stdout is piped"));
    let stderr = drain(child.stderr.take().expect("stderr is piped"));
    let cancelled = || interruptible && agiw_posix_sys::interrupted();
    let receive = |pipe: Receiver<Vec<u8>>| loop {
        let left = remaining(deadline);
        let wait = if interruptible {
            left.min(Duration::from_millis(10))
        } else {
            left
        };
        match pipe.recv_timeout(wait) {
            Ok(bytes) => return Some(bytes),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("child reader failed"),
            Err(mpsc::RecvTimeoutError::Timeout) if cancelled() || wait == left => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    let Some(bytes) = receive(stdout) else {
        return expire(child, cancelled());
    };
    let Some(errors) = receive(stderr) else {
        return expire(child, cancelled());
    };
    loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            let (Ok(text), Ok(errors)) = (String::from_utf8(bytes), String::from_utf8(errors))
            else {
                return Outcome::Undecodable;
            };
            return Outcome::Exited {
                code: status.code(),
                stdout: crate::python_str::universal_newlines(&text),
                stderr: crate::python_str::universal_newlines(&errors),
            };
        }
        if remaining(deadline).is_zero() || cancelled() {
            return expire(child, cancelled());
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining(deadline)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    // agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
    fn path_env() -> Vec<(String, String)> {
        vec![("PATH".to_string(), std::env::var("PATH").expect("PATH"))]
    }

    #[test]
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn captures_stdout_and_code() {
        let outcome = run(
            &argv(&["sh", "-c", "printf 'a\\r\\nb'; exit 3"]),
            None,
            &path_env(),
            Duration::from_secs(10),
        );
        assert_eq!(
            outcome,
            Outcome::Exited {
                code: Some(3),
                stdout: "a\nb".to_string(),
                stderr: String::new()
            }
        );
    }

    #[test]
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn environment_is_replaced() {
        let mut env = path_env();
        env.push(("ONLY".to_string(), "1".to_string()));
        let outcome = run(&argv(&["env"]), None, &env, Duration::from_secs(10));
        let Outcome::Exited { stdout, .. } = outcome else {
            panic!("{outcome:?}")
        };
        let mut names: Vec<&str> = stdout
            .lines()
            .map(|line| line.split_once('=').map_or(line, |(name, _)| name))
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["ONLY", "PATH"]);
    }

    #[test]
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn times_out() {
        assert_eq!(
            run(
                &argv(&["sleep", "5"]),
                None,
                &path_env(),
                Duration::from_millis(200)
            ),
            Outcome::TimedOut
        );
    }

    #[test]
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn not_started() {
        assert_eq!(
            run(
                &argv(&["/nonexistent/agiw"]),
                None,
                &[],
                Duration::from_secs(1)
            ),
            Outcome::NotStarted(ErrorKind::NotFound)
        );
    }
}
