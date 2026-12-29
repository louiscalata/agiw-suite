use crate::json::PyStr;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

// Reserve capacity before spawning. A stuck child holds its slot until reaped.
const CHILD_LIMIT: usize = 32;
static CHILDREN: AtomicUsize = AtomicUsize::new(0);
struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        CHILDREN.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Pending {
    child: Child,
    _slot: Slot,
}

impl Pending {
    fn reaped(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(status) => status.is_some(),
            Err(error) => error.raw_os_error() == Some(10), // ECHILD on Darwin and Linux
        }
    }
}

static REAPER: LazyLock<std::io::Result<mpsc::Sender<Pending>>> = LazyLock::new(|| {
    let (send, receive) = mpsc::channel::<Pending>();
    std::thread::Builder::new()
        .name("child-reaper".into())
        .spawn(move || {
            while let Ok(first) = receive.recv() {
                let mut pending = vec![first];
                while !pending.is_empty() {
                    pending.extend(receive.try_iter());
                    pending.retain_mut(|child| !child.reaped());
                    if !pending.is_empty() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        })?;
    Ok(send)
});

pub struct BoundedChild {
    pending: Option<Pending>,
    reaper: &'static mpsc::Sender<Pending>,
}

impl BoundedChild {
    pub fn spawn(start: impl FnOnce() -> std::io::Result<Child>) -> std::io::Result<Self> {
        let reaper = REAPER
            .as_ref()
            .map_err(|e| std::io::Error::from(e.kind()))?;
        let occupied = CHILDREN.fetch_add(1, Ordering::Relaxed);
        let slot = Slot;
        if occupied >= CHILD_LIMIT {
            return Err(ErrorKind::WouldBlock.into());
        }
        let child = start()?;
        Ok(Self {
            pending: Some(Pending { child, _slot: slot }),
            reaper,
        })
    }

    pub fn reap_after_kill(mut self) {
        self.finish(Duration::from_millis(100));
    }

    pub(crate) fn defer(mut self) {
        self.finish(Duration::ZERO);
    }

    fn finish(&mut self, grace: Duration) {
        let mut pending = self.pending.take().expect("child owned");
        let deadline = Instant::now() + grace;
        while !pending.reaped() {
            if Instant::now() >= deadline {
                pending.child.stdin.take();
                pending.child.stdout.take();
                pending.child.stderr.take();
                self.reaper.send(pending).expect("static child reaper");
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl std::ops::Deref for BoundedChild {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.pending.as_ref().expect("child owned").child
    }
}

impl std::ops::DerefMut for BoundedChild {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.pending.as_mut().expect("child owned").child
    }
}

impl Drop for BoundedChild {
    fn drop(&mut self) {
        if self.pending.is_some() {
            drop(self.kill());
            self.finish(Duration::from_millis(100));
        }
    }
}

pub struct ChildGuard(pub Child);

#[derive(Clone, Copy)]
enum Mode {
    Inherited,
    Interruptible,
    Analyzer,
}

impl Drop for ChildGuard {
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output<T> {
    Exited {
        code: Option<i32>,
        stdout: T,
        stderr: T,
    },
    Undecodable,
    TimedOut,
    NotStarted(ErrorKind),
}

pub type Outcome = Output<String>;
pub type SurrogateOutcome = Output<PyStr>;

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout) reader thread
pub(crate) fn drain(
    mut pipe: impl Read + Send + 'static,
) -> std::io::Result<Receiver<std::io::Result<Vec<u8>>>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut buffer = Vec::new();
        let result = pipe.read_to_end(&mut buffer).map(|_| buffer);
        drop(sender.send(result));
    })?;
    Ok(receiver)
}

// CPython 3.13, Lib/subprocess.py: def _remaining_time(self, endtime)
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn stop_analyzer(child: &Child) {
    if let Ok(group) = i32::try_from(child.id()) {
        if group > 1 {
            drop(agiw_posix_sys::kill(-group, agiw_posix_sys::SIGKILL));
        }
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs) TimeoutExpired branch
fn expire<T: Default>(child: &mut Child, mode: Mode, interrupted: bool) -> Output<T> {
    if matches!(mode, Mode::Analyzer) {
        stop_analyzer(child);
    }
    if let Err(error) = child.kill() {
        return Output::NotStarted(error.kind());
    }
    if interrupted {
        Output::Exited {
            code: None,
            stdout: T::default(),
            stderr: T::default(),
        }
    } else {
        Output::TimedOut
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run(
    argv: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    timeout: Duration,
) -> Outcome {
    let cmd = command_os(argv, cwd, env);
    capture(cmd, timeout, Mode::Inherited, Some(env), &mut None, decode)
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run_os(
    argv: &[OsString],
    cwd: Option<&Path>,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> Outcome {
    let cmd = command_os(argv, cwd, env);
    capture(cmd, timeout, Mode::Inherited, Some(env), &mut None, decode)
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run_inherited_bytes(argv: &[impl AsRef<OsStr>], timeout: Duration) -> Output<Vec<u8>> {
    run_inherited_bytes_with_error(argv, timeout, &mut None)
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub(crate) fn run_inherited_bytes_with_error(
    argv: &[impl AsRef<OsStr>],
    timeout: Duration,
    spawn_error: &mut Option<std::io::Error>,
) -> Output<Vec<u8>> {
    let Some((program, args)) = argv.split_first() else {
        return Output::NotStarted(ErrorKind::InvalidInput);
    };
    let mut command = Command::new(program);
    command.args(args);
    capture(
        command,
        timeout,
        Mode::Inherited,
        None::<&[(&str, &str)]>,
        spawn_error,
        |bytes| Some(bytes.to_vec()),
    )
}

// agiw/fleet_jev_task.py: def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None)
pub fn run_surrogateescape(
    argv: &[OsString],
    cwd: Option<&Path>,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> SurrogateOutcome {
    let mut cmd = command_os(argv, cwd, env);
    cmd.stdin(Stdio::null()).process_group(0);
    capture(
        cmd,
        timeout,
        Mode::Analyzer,
        Some(env),
        &mut None,
        |bytes| Some(crate::python_str::fsdecode(OsStr::from_bytes(bytes)).universal_newlines()),
    )
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
fn command_os<T: AsRef<OsStr>>(argv: &[T], cwd: Option<&Path>, env: &[(T, T)]) -> Command {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    if let Some(directory) = cwd {
        command.current_dir(directory);
    }
    command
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
    capture(
        command,
        timeout,
        Mode::Interruptible,
        env,
        &mut None,
        decode,
    )
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
fn decode(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes)
        .ok()
        .map(crate::python_str::universal_newlines)
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
pub(crate) fn executable_list(command: &Command, inherit_env: bool) -> Vec<PathBuf> {
    let program = command.get_program();
    if program.as_bytes().contains(&b'/') {
        return vec![program.into()];
    }
    let path = if inherit_env {
        std::env::var_os("PATH")
    } else {
        command
            .get_envs()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, value)| value.map(OsStr::to_owned))
    };
    let path = path
        .as_deref()
        .unwrap_or_else(|| OsStr::new("/bin:/usr/bin"));
    std::env::split_paths(path)
        .map(|directory| directory.join(program))
        .collect()
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
fn capture<T: Default, E: AsRef<OsStr>>(
    mut command: Command,
    timeout: Duration,
    mode: Mode,
    env: Option<&[(E, E)]>,
    spawn_error: &mut Option<std::io::Error>,
    decode: impl Fn(&[u8]) -> Option<T>,
) -> Output<T> {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Output::NotStarted(ErrorKind::InvalidInput);
    };
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let paths = executable_list(&command, env.is_none());
    let keep = env.and_then(crate::free_pool_lane::key_fd_from_env);
    let child = BoundedChild::spawn(|| match env {
        Some(pairs) => {
            agiw_posix_sys::subprocess::spawn_ordered_keeping(command, &paths, pairs, keep)
        }
        None => agiw_posix_sys::subprocess::spawn(command, &paths, true),
    });
    match child {
        Ok(child) => capture_child(child, deadline, mode, decode),
        Err(error) => {
            let kind = error.kind();
            *spawn_error = Some(error);
            Output::NotStarted(kind)
        }
    }
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
fn capture_child<T: Default>(
    mut guard: BoundedChild,
    deadline: Instant,
    mode: Mode,
    decode: impl Fn(&[u8]) -> Option<T>,
) -> Output<T> {
    let child = &mut *guard;
    let mut analyzer =
        matches!(mode, Mode::Analyzer).then(|| agiw_posix_sys::AnalyzerGroup::track(child));
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Output::NotStarted(ErrorKind::BrokenPipe);
    };
    use crate::telemetry_live::{read_pipe, PipeProgress};
    use std::io::PipeReader;
    use std::os::fd::OwnedFd;

    let mut stdout = PipeReader::from(OwnedFd::from(stdout));
    let mut stderr = PipeReader::from(OwnedFd::from(stderr));
    for pipe in [&stdout, &stderr] {
        if let Err(error) = agiw_posix_sys::set_nonblocking(pipe) {
            return Output::NotStarted(error.kind());
        }
    }
    let cancelled = || matches!(mode, Mode::Interruptible) && agiw_posix_sys::interrupted();
    let (mut bytes, mut errors) = (Vec::new(), Vec::new());
    let (mut out_done, mut err_done) = (false, false);
    let mut buffer = vec![0; 65536];
    while !out_done || !err_done {
        if remaining(deadline).is_zero() || cancelled() {
            return expire(child, mode, cancelled());
        }
        let mut progress = false;
        for (pipe, data, done) in [
            (&mut stdout, &mut bytes, &mut out_done),
            (&mut stderr, &mut errors, &mut err_done),
        ] {
            if !*done {
                match read_pipe(pipe, data, usize::MAX, &mut buffer) {
                    Ok(PipeProgress::Eof) => *done = true,
                    Ok(PipeProgress::Data) => progress = true,
                    Ok(PipeProgress::Interrupted | PipeProgress::Open) => {}
                    Ok(PipeProgress::Oversized) => {
                        return Output::NotStarted(ErrorKind::FileTooLarge)
                    }
                    Err(e) => return Output::NotStarted(e.kind()),
                }
            }
        }
        if !(progress || out_done && err_done) {
            std::thread::sleep(Duration::from_millis(1).min(remaining(deadline)));
        }
    }
    loop {
        let poll = if analyzer.is_some() {
            agiw_posix_sys::peek_exit_code(child).and_then(|code| {
                let Some(code) = code else { return Ok(None) };
                if code != 0 {
                    stop_analyzer(child);
                }
                drop(analyzer.take());
                child.try_wait()
            })
        } else {
            child.try_wait()
        };
        let status = match poll {
            Ok(status) => status,
            Err(error) => return Output::NotStarted(error.kind()),
        };
        if let Some(status) = status {
            let (Some(stdout), Some(stderr)) = (decode(&bytes), decode(&errors)) else {
                return Output::Undecodable;
            };
            return Output::Exited {
                code: status.code(),
                stdout,
                stderr,
            };
        }
        if remaining(deadline).is_zero() || cancelled() {
            return expire(child, mode, cancelled());
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining(deadline)));
    }
}

#[cfg(test)]
// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub(crate) fn rerun_pipe_test_alone() -> bool {
    let thread = std::thread::current();
    let args = ["--exact", thread.name().unwrap()];
    if std::env::args_os().skip(1).eq(args) {
        return false;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{output:?}"
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn timeout_closes_reader() {
        use std::io::Write;
        use std::os::fd::OwnedFd;
        if rerun_pipe_test_alone() {
            return;
        }
        let expected = Command::new("python3")
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../tests/process.pyfragment"),
                "timeout",
            ])
            .output()
            .unwrap();
        assert!(expected.status.success());
        let (read, mut write) = std::io::pipe().unwrap();
        let mut child = Command::new("/usr/bin/true")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdout = Some(OwnedFd::from(read).into());
        let result = capture_child(
            BoundedChild::spawn(|| Ok(child)).unwrap(),
            Instant::now(),
            Mode::Inherited,
            decode,
        );
        assert_eq!(result, Outcome::TimedOut);
        let observed = match write.write_all(b"x") {
            Ok(()) => "written",
            Err(e) if e.kind() == ErrorKind::BrokenPipe => "broken pipe",
            Err(e) => panic!("{e}"),
        };
        assert_eq!(observed, String::from_utf8(expected.stdout).unwrap().trim());
    }

    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    // agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
    fn path_env() -> Vec<(String, String)> {
        vec![("PATH".to_string(), "/usr/bin:/bin".to_string())]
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
