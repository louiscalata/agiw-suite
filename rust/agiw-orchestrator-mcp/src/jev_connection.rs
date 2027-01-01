use crate::json::{self, Parsed, Value};
use crate::process::BoundedChild;
use crate::python_str;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_STATUS: usize = 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(35);
const STATUS_TIMEOUT: Duration = Duration::from_millis(1500);
const CHECK_STATES: &[(&str, &str)] = &[
    ("connected", "The hosted Jev connection check succeeded."),
    (
        "not-configured",
        "Add a TypeSafe API key to enable the optional check.",
    ),
    ("auth-failed", "The TypeSafe API key was rejected."),
    (
        "rate-limited",
        "The hosted Jev service is rate limiting requests. Try again later.",
    ),
    (
        "network-error",
        "The hosted Jev connection could not be reached.",
    ),
    (
        "invalid-response",
        "The hosted Jev response did not match the expected format.",
    ),
    (
        "unavailable",
        "Secure Jev credential storage is unavailable.",
    ),
    ("error", "The hosted Jev connection could not be checked."),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
// jev_connection.py: class CredentialState(Enum)
pub enum CredentialState {
    #[default]
    Unavailable,
    Unconfigured,
    Configured,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
// jev_connection.py: class ProbeState(Enum)
pub enum ProbeState {
    #[default]
    NotRun,
    Checking,
    Finished,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
// jev_connection.py: class Credential
pub struct Credential {
    pub state: CredentialState,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
// jev_connection.py: class Probe
pub struct Probe {
    pub state: ProbeState,
    pub revision: Option<String>,
    pub result: Option<String>,
}

// CPython 3.13, Lib/pathlib/_local.py: def _parse_path(cls, path)
fn normalized_path(path: &Path) -> PathBuf {
    let raw = path.as_os_str().as_bytes();
    let mut normalized = Vec::with_capacity(raw.len());
    if raw.starts_with(b"//") && !raw.starts_with(b"///") {
        normalized.extend_from_slice(b"//");
    } else if raw.starts_with(b"/") {
        normalized.push(b'/');
    }
    for part in raw.split(|&b| b == b'/') {
        if part.is_empty() || part == b"." {
            continue;
        }
        if !normalized.is_empty() && !normalized.ends_with(b"/") {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(part);
    }
    if normalized.is_empty() {
        normalized.push(b'.');
    }
    OsString::from_vec(normalized).into()
}

// jev_connection.py: def _default_helper() -> Path | None
pub fn bundled_helper(darwin: bool, module: &Path) -> Option<PathBuf> {
    let module = normalized_path(module);
    let resources = module.parent()?;
    let contents = resources.parent()?;
    if !darwin || resources.file_name()? != "Resources" || contents.file_name()? != "Contents" {
        return None;
    }
    Some(contents.join("MacOS/JevKeychain"))
}

// jev_connection.py: def _default_helper() -> Path | None
pub fn default_helper(root: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let path = std::path::absolute(root.join("jev_connection.py")).ok()?;
    let module = crate::machine_state::resolve(&path).ok()?;
    bundled_helper(true, &module).filter(|path| path.is_file())
}

pub struct HelperOutput {
    pub returncode: i32,
    pub stdout: Vec<u8>,
}

type HelperResult = Result<Option<HelperOutput>, &'static str>;

// jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
fn drain(pipe: &mut Option<impl Read>, bytes: &mut Vec<u8>, limit: usize) -> io::Result<bool> {
    let Some(reader) = pipe else {
        return Ok(false);
    };
    let mut buf = [0; 8192];
    match reader.read(&mut buf) {
        Ok(0) => *pipe = None,
        Ok(n) => {
            let keep = n.min(limit.saturating_sub(bytes.len()));
            bytes.extend_from_slice(&buf[..keep]);
        }
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            return Ok(false)
        }
        Err(e) => return Err(e),
    }
    Ok(true)
}

// jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
fn helper_command(helper: Option<&Path>, command: &str, timeout: Duration) -> HelperResult {
    let Some(path) = helper.filter(|path| path.is_absolute() && path.is_file()) else {
        return Ok(None);
    };
    let Ok(child) = BoundedChild::spawn(|| {
        agiw_posix_sys::subprocess::spawn_closed(
            Command::new(path)
                .arg(command)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
    }) else {
        return Ok(None);
    };
    match capture_helper(child, timeout, MAX_STATUS + 1, 0) {
        Ok(Some(Output { status, stdout, .. })) => Ok(status
            .code()
            .or_else(|| status.signal().map(|signal| -signal))
            .map(|returncode| HelperOutput { returncode, stdout })),
        Ok(None) => Err("TIMEOUTEXPIRED"),
        Err(_) => Ok(None),
    }
}

// CPython 3.13, Lib/subprocess.py: def _communicate(self, input, endtime, orig_timeout)
pub(crate) fn capture_helper(
    mut child: BoundedChild,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> io::Result<Option<Output>> {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Ok(None);
    };
    let remaining = || deadline.saturating_duration_since(Instant::now());
    agiw_posix_sys::set_nonblocking(child.stdout.as_ref().ok_or(ErrorKind::BrokenPipe)?)?;
    agiw_posix_sys::set_nonblocking(child.stderr.as_ref().ok_or(ErrorKind::BrokenPipe)?)?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    while child.stdout.is_some() || child.stderr.is_some() {
        if remaining().is_zero() {
            return Ok(None);
        }
        let out = drain(&mut child.stdout, &mut stdout, stdout_limit)?;
        let err = drain(&mut child.stderr, &mut stderr, stderr_limit)?;
        if !out && !err {
            thread::sleep(Duration::from_millis(5).min(remaining()));
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(Output {
                status,
                stdout,
                stderr,
            }));
        }
        if remaining().is_zero() {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(5).min(remaining()));
    }
}

// jev_connection.py: def _key_status(self) -> Credential | None
fn receipt(result: Option<&HelperOutput>, fields: usize) -> Option<Value> {
    let result = result?;
    if result.returncode != 0 || result.stdout.len() > MAX_STATUS {
        return None;
    }
    let text = python_str::utf8_decode(&result.stdout).ok()?;
    match json::loads(&text, json::LOADS) {
        Parsed::Value(value) if matches!(&value, Value::Object(pairs) if pairs.len() == fields) => {
            Some(value)
        }
        _ => None,
    }
}

// jev_connection.py: def _key_status(self) -> Credential | None
pub fn key_status(result: Option<&HelperOutput>) -> Credential {
    let Some(payload) = receipt(result, 3) else {
        return Credential::default();
    };
    match (
        payload.get("configured"),
        payload.get("available"),
        payload.get("revision"),
    ) {
        (Some(Value::Bool(true)), Some(Value::Bool(true)), Some(Value::String(revision)))
            if (1..=128).contains(&revision.len())
                && revision.as_str().is_some_and(|revision| {
                    revision
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-'))
                }) =>
        {
            Credential {
                state: CredentialState::Configured,
                revision: revision.as_str().map(str::to_owned),
            }
        }
        (Some(Value::Bool(false)), Some(Value::Bool(true)), Some(Value::Null)) => Credential {
            state: CredentialState::Unconfigured,
            revision: None,
        },
        _ => Credential::default(),
    }
}

// jev_connection.py: def _run_probe(self, revision: str) -> None
pub fn check_state(result: Option<&HelperOutput>) -> &'static str {
    let payload = receipt(result, 1);
    let Some(Value::String(state)) = payload.as_ref().and_then(|v| v.get("state")) else {
        return "error";
    };
    CHECK_STATES
        .iter()
        .find(|(name, _)| *name == state)
        .map_or("error", |&(name, _)| name)
}

#[derive(Default)]
pub struct Association {
    pub credential: Credential,
    pub probe: Probe,
}

impl Association {
    // jev_connection.py: def _transition_locked(self, event: str, *, credential: Credential | None = None, revision: str | None = None, result: str | None = None) -> None
    pub fn transition_locked(
        &mut self,
        event: &str,
        credential: Option<Credential>,
        revision: Option<&str>,
        result: Option<&str>,
    ) -> Result<(), &'static str> {
        match event {
            "reset" => *self = Self::default(),
            "observe" => {
                if let Some(credential) = credential.filter(|value| *value != self.credential) {
                    self.credential = credential;
                    self.probe = Probe::default();
                }
            }
            "start" => {
                assert_eq!(self.credential.state, CredentialState::Configured);
                self.probe = Probe {
                    state: ProbeState::Checking,
                    revision: self.credential.revision.clone(),
                    result: None,
                };
            }
            "finish" => {
                if self.probe.state == ProbeState::Checking
                    && self.probe.revision.as_deref() == revision
                    && self.credential.revision.as_deref() == revision
                {
                    self.probe = Probe {
                        state: ProbeState::Finished,
                        revision: revision.map(str::to_owned),
                        result: result.map(str::to_owned),
                    };
                }
            }
            _ => return Err("VALUEERROR"),
        }
        Ok(())
    }

    // jev_connection.py: def status(self) -> dict[str, Any]
    pub fn observe(&mut self, credential: Option<Credential>) {
        self.transition_locked("observe", credential, None, None)
            .expect("observe");
    }

    // jev_connection.py: def request_check(self) -> dict[str, Any]
    pub fn start_check(
        &mut self,
        credential: Option<Credential>,
        worker_alive: bool,
    ) -> Option<String> {
        self.observe(credential);
        if self.credential.state != CredentialState::Configured
            || self.probe.state == ProbeState::Checking
            || worker_alive
        {
            return None;
        }
        self.transition_locked("start", None, None, None)
            .expect("start");
        self.credential.revision.clone()
    }

    // jev_connection.py: def _run_probe(self, revision: str) -> None
    pub fn can_probe(&mut self, credential: Option<Credential>, revision: &str) -> bool {
        self.observe(credential);
        self.probe.state == ProbeState::Checking
            && self.credential.revision.as_deref() == Some(revision)
    }

    // jev_connection.py: def _run_probe(self, revision: str) -> None
    pub fn finish(&mut self, revision: &str, result: &str) {
        self.transition_locked("finish", None, Some(revision), Some(result))
            .expect("finish");
    }

    // jev_connection.py: def _snapshot_locked(self) -> dict[str, Any]
    pub fn snapshot_locked(&self) -> Value {
        let state = match self.credential.state {
            CredentialState::Unavailable => "unavailable",
            CredentialState::Unconfigured => "not-configured",
            CredentialState::Configured => match self.probe.state {
                ProbeState::NotRun => "idle",
                ProbeState::Checking => "checking",
                ProbeState::Finished => {
                    self.probe.result.as_deref().expect("finished probe result")
                }
            },
        };
        let (state, message) = match state {
            "idle" if self.probe.state == ProbeState::NotRun => {
                (state, "Connection check has not been run.")
            }
            "checking" if self.probe.state == ProbeState::Checking => {
                (state, "Checking the hosted Jev connection.")
            }
            "start-failed" => ("error", "The connection check could not be started."),
            _ => *CHECK_STATES
                .iter()
                .find(|(name, _)| *name == state)
                .expect("validated check state"),
        };
        Value::object(vec![
            (
                "configured",
                Value::Bool(self.credential.state == CredentialState::Configured),
            ),
            ("state", Value::string(state)),
            ("message", Value::string(message)),
        ])
    }
}

#[derive(Default)]
struct Inner {
    association: Association,
    worker: Option<JoinHandle<()>>,
}

type HelperCommand = dyn Fn(&str, Duration) -> HelperResult + Send + Sync;

#[derive(Clone)]
// jev_connection.py: class JevConnection
pub struct JevConnection {
    helper_command: Arc<HelperCommand>,
    inner: Arc<Mutex<Inner>>,
}

impl JevConnection {
    // jev_connection.py: def __init__(self, helper_path: str | os.PathLike[str] | None = None)
    pub fn new(root: &Path, helper_path: Option<&Path>) -> Self {
        let helper = match helper_path {
            Some(path) => Some(normalized_path(path)),
            None => default_helper(root),
        };
        Self {
            helper_command: Arc::new(move |command, timeout| {
                helper_command(helper.as_deref(), command, timeout)
            }),
            inner: Arc::default(),
        }
    }

    // jev_connection.py: def _key_status(self) -> Credential | None
    fn key_status(&self) -> Option<Credential> {
        // This callback runs under the association lock.
        match crate::catch_panic(|| (self.helper_command)("status-revision", STATUS_TIMEOUT)) {
            Ok(Ok(result)) => Some(key_status(result.as_ref())),
            Ok(Err("TIMEOUTEXPIRED")) => None,
            _ => Some(Credential::default()),
        }
    }

    // jev_connection.py: def status(self) -> dict[str, Any]
    pub fn status(&self) -> Value {
        let mut inner = self.inner.lock().expect("Jev connection lock");
        inner.association.observe(self.key_status());
        inner.association.snapshot_locked()
    }

    // jev_connection.py: def request_check(self) -> dict[str, Any]
    pub fn request_check(&self) -> Value {
        let mut inner = self.inner.lock().expect("Jev connection lock");
        let credential = self.key_status();
        let alive = inner
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        if let Some(revision) = inner.association.start_check(credential, alive) {
            let connection = self.clone();
            let pending = revision.clone();
            match thread::Builder::new()
                .name("JevConnectionCheck".into())
                .spawn(move || connection.run_probe(&pending))
            {
                Ok(worker) => inner.worker = Some(worker),
                Err(_) => inner.association.finish(&revision, "start-failed"),
            }
        }
        inner.association.snapshot_locked()
    }

    // jev_connection.py: def _run_probe(self, revision: str) -> None
    fn run_probe(&self, revision: &str) {
        {
            let mut inner = self.inner.lock().expect("Jev connection lock");
            if !inner.association.can_probe(self.key_status(), revision) {
                return;
            }
        }
        let state = crate::catch_panic(|| match (self.helper_command)("check", CHECK_TIMEOUT) {
            Ok(result) => check_state(result.as_ref()),
            Err(_) => "error",
        })
        .unwrap_or("error");
        let mut inner = self.inner.lock().expect("Jev connection lock");
        inner.association.observe(self.key_status());
        inner.association.finish(revision, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    #[test]
    fn panicking_helper_releases_check_and_lock() {
        for command in ["status-revision", "check"] {
            let connection = JevConnection {
                inner: Arc::default(),
                helper_command: Arc::new(move |cmd, _| {
                    assert_ne!(cmd, command);
                    Ok(Some(HelperOutput {
                        returncode: 0,
                        stdout: br#"{"available":true,"configured":true,"revision":"A"}"#.to_vec(),
                    }))
                }),
            };
            for _ in 0..2 {
                let revision = connection
                    .inner
                    .lock()
                    .unwrap()
                    .association
                    .start_check(
                        Some(Credential {
                            state: CredentialState::Configured,
                            revision: Some("A".into()),
                        }),
                        false,
                    )
                    .unwrap();
                connection.run_probe(&revision);
                let expected = if command == "check" {
                    "error"
                } else {
                    "unavailable"
                };
                assert_eq!(
                    connection.status().get("state"),
                    Some(&Value::string(expected))
                );
            }
        }
    }

    #[test]
    // jev_connection.py: def _run_probe(self, revision: str) -> None
    fn status_timeout_keeps_the_association_and_check_timeout_finishes_it() {
        let connection = JevConnection {
            inner: Arc::default(),
            helper_command: Arc::new(|_, _| Err("TIMEOUTEXPIRED")),
        };
        let state = || connection.status().get("state").expect("state").clone();
        assert_eq!(state(), Value::string("unavailable"));
        let credential = Credential {
            state: CredentialState::Configured,
            revision: Some("A".into()),
        };
        let revision = connection
            .inner
            .lock()
            .expect("lock")
            .association
            .start_check(Some(credential), false)
            .expect("configured");
        assert_eq!(state(), Value::string("checking"));
        connection.run_probe(&revision);
        assert_eq!(state(), Value::string("error"));
    }

    #[test]
    // jev_connection.py: def request_check(self) -> dict[str, Any]
    fn concurrent_requests_share_the_worker_until_it_exits() {
        let wait = Duration::from_secs(5);
        for replace in [false, true] {
            let (entered, started) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let resume = Mutex::new(resume);
            let changed = Arc::new(AtomicBool::new(false));
            let revision = Arc::clone(&changed);
            let checks = Arc::new(AtomicUsize::new(0));
            let calls = Arc::clone(&checks);
            let connection = JevConnection {
                inner: Arc::default(),
                helper_command: Arc::new(move |command, timeout| {
                    let stdout = match command {
                        "status-revision" => {
                            assert_eq!(timeout, Duration::from_millis(1500));
                            let id = if revision.load(Ordering::SeqCst) {
                                "B"
                            } else {
                                "A"
                            };
                            format!(r#"{{"available":true,"configured":true,"revision":"{id}"}}"#)
                        }
                        "check" => {
                            assert_eq!(timeout, Duration::from_secs(35));
                            assert_eq!(thread::current().name(), Some("JevConnectionCheck"));
                            calls.fetch_add(1, Ordering::SeqCst);
                            entered.send(()).expect("signal check");
                            resume
                                .lock()
                                .expect("receiver")
                                .recv_timeout(wait)
                                .expect("release check");
                            r#"{"state":"connected"}"#.into()
                        }
                        _ => panic!("unexpected helper command"),
                    };
                    Ok(Some(HelperOutput {
                        returncode: 0,
                        stdout: stdout.into_bytes(),
                    }))
                }),
            };
            let state = |v: Value| v.get("state").expect("state").clone();
            assert_eq!(state(connection.status()), Value::string("idle"));
            assert_eq!(state(connection.request_check()), Value::string("checking"));
            started.recv_timeout(wait).expect("check started");
            assert_eq!(state(connection.request_check()), Value::string("checking"));
            if replace {
                changed.store(true, Ordering::SeqCst);
                assert_eq!(state(connection.request_check()), Value::string("idle"));
                changed.store(false, Ordering::SeqCst);
                assert_eq!(state(connection.status()), Value::string("idle"));
            }
            release.send(()).expect("release worker");
            let deadline = Instant::now() + wait;
            while !connection
                .inner
                .lock()
                .expect("lock")
                .worker
                .as_ref()
                .expect("worker")
                .is_finished()
            {
                assert!(Instant::now() < deadline, "worker did not exit");
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(checks.load(Ordering::SeqCst), 1);
            assert_eq!(
                state(connection.status()),
                Value::string(if replace { "idle" } else { "connected" })
            );
        }
    }

    #[test]
    // jev_connection.py: def _helper_command(self, command: str, *, timeout: float = 1.5) -> subprocess.CompletedProcess[bytes] | None
    fn helper_command_preserves_bytes_and_expires() {
        let output = helper_command(Some(Path::new("/bin/echo")), "check\r", STATUS_TIMEOUT)
            .expect("echo timeout")
            .expect("echo");
        assert_eq!(output.returncode, 0);
        assert_eq!(output.stdout, b"check\r\n");
        assert!(matches!(
            helper_command(
                Some(Path::new("/bin/sleep")),
                "5",
                Duration::from_millis(50)
            ),
            Err("TIMEOUTEXPIRED")
        ));
    }
}
