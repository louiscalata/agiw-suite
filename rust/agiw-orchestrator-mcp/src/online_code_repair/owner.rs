use super::route::hashable_text;
use super::*;
use crate::mem_guard_common::{filename, os_error, py_str};
use crate::python_str::{isspace, lstrip, splitlines, strip};
use crate::telemetry_live::{read_pipe, PipeProgress};
use crate::telemetry_windows_jobs::windows_jobs;
use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Condvar;
use std::time::Instant;

const MAX_ENTRY_SOURCE: usize = 65536;
const SHARE_MOUNT: &str = "/Volumes/SharedChami";
pub const SHARE_IO_FAULTS: &[&str] = &[
    "timeout",
    "other",
    "unmounted",
    "queue I/O unavailable or timed out",
    "trusted SharedChami mount unavailable",
    "queue parent is missing, linked or not a directory",
];
pub const PC_STATE_REASONS: &[&str] = &[
    "heartbeat stale or future-dated",
    "worker is not running",
    "worker status degraded",
    "invalid or empty model inventory",
    "invalid endpoint inventory",
    "unsupported worker schema",
    "invalid heartbeat timestamp",
];
const PC_CONTENT_ERRORS: &[&str] = &[
    "JSONDecodeError",
    "UnicodeDecodeError",
    "duplicate JSON evidence key",
    "queue evidence exceeds bounded limit",
    "queue evidence is not a regular file",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareConfig {
    pub username: String,
    pub hosts: Vec<String>,
}

// online_code_repair.py: def _share_config_from_env()
pub fn share_config(username: &str, raw_hosts: &str) -> Option<ShareConfig> {
    if !(1..=64).contains(&username.len())
        || !username.as_bytes()[0].is_ascii_alphanumeric()
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || username.eq_ignore_ascii_case("guest")
        || username.eq_ignore_ascii_case("anonymous")
    {
        return None;
    }
    let hosts: Vec<_> = raw_hosts.split(',').take(4).map(strip).collect();
    if hosts.len() > 3
        || hosts
            .iter()
            .enumerate()
            .any(|(i, host)| host.is_empty() || hosts[..i].contains(host))
    {
        return None;
    }
    for host in hosts.iter().take(2) {
        let address = Ipv4Addr::from(crate::ip_address::ipv4_from_string(host)?);
        if !(address.is_private() || address.is_link_local()) {
            return None;
        }
    }
    if let Some(host) = hosts.get(2) {
        if host.len() > 253
            || !host.as_bytes()[0].is_ascii_alphanumeric()
            || !host.as_bytes()[host.len() - 1].is_ascii_alphanumeric()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            return None;
        }
    }
    Some(ShareConfig {
        username: username.into(),
        hosts: hosts.into_iter().map(str::to_owned).collect(),
    })
}

// online_code_repair.py: def _share_config_from_env()
pub fn share_config_from_env() -> Option<ShareConfig> {
    share_config(
        &std::env::var("AGIW_SHARE_USERNAME").ok()?,
        &std::env::var("AGIW_SHARE_HOSTS").ok()?,
    )
}

impl ShareConfig {
    // online_code_repair.py: def mounted(self)
    pub fn mounted(&self, listing: &str) -> Option<bool> {
        let suffix = format!(" on {SHARE_MOUNT} (smbfs").to_ascii_lowercase();
        let mut matched = false;
        for line in listing
            .split('\n')
            .filter_map(|line| line.strip_prefix("//"))
        {
            let lower: String = line
                .chars()
                .map(|ch| match ch {
                    'İ' | 'ı' => 'i',
                    'ſ' => 's',
                    'K' => 'k',
                    other => other.to_ascii_lowercase(),
                })
                .collect();
            let Some((path, _)) = lower.rmatch_indices(&suffix).find(|(index, _)| {
                *index != 0 && lower[*index + suffix.len()..].starts_with([',', ')'])
            }) else {
                continue;
            };
            if matched {
                return None;
            }
            let (user, host) = lower[..path]
                .strip_suffix("/sharedchami")?
                .split_once('@')?;
            if !self
                .username
                .eq_ignore_ascii_case(user.strip_suffix(':').unwrap_or(user))
                || !self
                    .hosts
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(host))
            {
                return None;
            }
            matched = true;
        }
        Some(matched)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandResult {
    pub returncode: i32,
    pub stdout: Vec<u8>,
}

struct OwnerChild {
    child: crate::process::BoundedChild,
    stopped: bool,
}

impl OwnerChild {
    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn poll(&mut self) -> io::Result<Option<i32>> {
        Ok(self.child.try_wait()?.map(|exit| {
            exit.code()
                .unwrap_or_else(|| -exit.signal().expect("signal exit"))
        }))
    }

    // online_code_repair.py: def _kill_private_group(child)
    fn reap(&mut self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            match self.poll() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                _ => return false,
            }
        }
    }

    // online_code_repair.py: def _kill_private_group(child)
    fn kill_private_group(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        let pid = i32::try_from(self.child.id()).expect("child pid");
        assert!(pid > 1);
        let signal = || agiw_posix_sys::kill(-pid, agiw_posix_sys::SIGKILL);
        self.stopped = match signal() {
            Ok(()) => true,
            Err(error) if error.raw_os_error() == Some(3) => self.reap(Duration::ZERO),
            Err(error)
                if error.kind() == ErrorKind::PermissionDenied
                    && self.reap(Duration::from_millis(200)) =>
            {
                match signal() {
                    Ok(()) => true,
                    Err(second) => second.raw_os_error() == Some(3),
                }
            }
            Err(_) => false,
        };
        if !self.stopped {
            drop(self.child.kill());
        }
        self.stopped
    }
}

type SharedChild = Arc<Mutex<OwnerChild>>;

#[derive(Default)]
pub struct OwnerChildren {
    pub cancelled: Arc<AtomicBool>,
    children: Mutex<Vec<SharedChild>>,
    signal_failed: AtomicBool,
    wake: Condvar,
}

impl OwnerChildren {
    // online_code_repair.py: def register(self, child)
    fn register(&self, child: &SharedChild) {
        let mut children = self.children.lock().expect("owner registry");
        children.push(Arc::clone(child));
        if self.is_cancelled() && !child.lock().expect("owner child").kill_private_group() {
            self.signal_failed.store(true, Ordering::Release);
        }
    }

    // online_code_repair.py: def unregister(self, child, *, cleanup_ok=True)
    fn unregister(&self, child: &SharedChild, cleanup_ok: bool) {
        let mut children = self.children.lock().expect("owner registry");
        if !cleanup_ok {
            self.signal_failed.store(true, Ordering::Release);
        }
        children.retain(|item| !Arc::ptr_eq(item, child));
    }

    // online_code_repair.py: def cancel(self)
    pub fn cancel(&self) -> bool {
        self.cancelled.store(true, Ordering::Release);
        let children = self.children.lock().expect("owner registry");
        self.wake.notify_all();
        for child in children.iter() {
            if !child.lock().expect("owner child").kill_private_group() {
                self.signal_failed.store(true, Ordering::Release);
            }
        }
        !self.signal_failed.load(Ordering::Acquire)
    }

    // online_code_repair.py: def _raise_if_cancelled(owner)
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    // online_code_repair.py: def _pause(self, seconds)
    pub fn wait(&self, seconds: f64) {
        let lock = self.children.lock().expect("owner registry");
        drop(
            self.wake
                .wait_timeout_while(lock, Duration::from_secs_f64(seconds.max(0.0)), |_| {
                    !self.is_cancelled()
                })
                .expect("owner cancellation"),
        );
    }
}

thread_local! {
    static OWNER: RefCell<Option<Arc<OwnerChildren>>> = const { RefCell::new(None) };
}

// online_code_repair.py: def _current_owner()
pub fn current_owner() -> Option<Arc<OwnerChildren>> {
    OWNER.with_borrow(Clone::clone)
}

// online_code_repair.py: def _work(self, operation_id, action)
pub fn with_owner<T>(owner: Arc<OwnerChildren>, work: impl FnOnce() -> T) -> T {
    let previous = OWNER.replace(Some(owner));
    let result = work();
    OWNER.set(previous);
    result
}

// online_code_repair.py: def _raise_if_cancelled(owner)
pub fn raise_if_cancelled(owner: Option<&OwnerChildren>) -> Result<()> {
    if owner.is_some_and(OwnerChildren::is_cancelled) {
        Err(Error::new("_CANCELLED", ""))
    } else {
        Ok(())
    }
}

// online_code_repair.py: def _entry_source()
fn path_error(error: io::Error, path: &Path) -> Error {
    if error.raw_os_error().is_none() {
        return Error::new("VALUEERROR", "embedded null byte");
    }
    let error = os_error(&error, Some(filename(path)), None);
    Error::new(error.code(), error.text())
}

// online_code_repair.py: def _entry_source()
pub fn entry_source(entry: &Path) -> Result<Vec<u8>> {
    let parent = entry.parent().expect("entry parent");
    let name = entry.file_name().expect("entry filename");
    let directory = File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_DIRECTORY | agiw_posix_sys::O_NOFOLLOW)
        .open(parent)
        .map_err(|error| path_error(error, parent))?;
    let info = directory.metadata()?;
    let uid = agiw_posix_sys::getuid();
    if !info.is_dir() || info.uid() != uid || info.mode() & 0o022 != 0 {
        return Err(Error::new(
            "VALUEERROR",
            "universal entry directory is not owner controlled",
        ));
    }
    let file = agiw_posix_sys::openat_read(&directory, name, false)
        .map_err(|error| path_error(error, Path::new(name)))?;
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != uid
        || before.mode() & 0o077 != 0
        || before.mode() & 0o100 == 0
        || before.nlink() != 1
        || before.size() > MAX_ENTRY_SOURCE as u64
    {
        return Err(Error::new(
            "VALUEERROR",
            "universal entry is not an owner executable",
        ));
    }
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_ENTRY_SOURCE as u64 + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    let identity = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if bytes.len() > MAX_ENTRY_SOURCE
        || bytes.len() as u64 != before.size()
        || identity(&before) != identity(&after)
        || !bytes.starts_with(b"#!/usr/bin/python3\n")
    {
        return Err(Error::new(
            "VALUEERROR",
            "universal entry source changed or is invalid",
        ));
    }
    Ok(bytes)
}

// online_code_repair.py: def launcher_runner(args, data, timeout)
pub fn launcher_runner(args: &[&str], data: Option<&[u8]>, timeout: f64) -> Result<CommandResult> {
    launcher_runner_in(&home(), args, data, timeout)
}

// online_code_repair.py: def launcher_runner(args, data, timeout)
pub fn launcher_runner_in(
    root: &Path,
    args: &[&str],
    data: Option<&[u8]>,
    timeout: f64,
) -> Result<CommandResult> {
    launcher_runner_with(root, args, data, timeout, |command, input, timeout| {
        run_bounded_in(command, input, timeout, Some(root))
    })
}

// online_code_repair.py: def launcher_runner(args, data, timeout)
pub(super) fn launcher_runner_with(
    root: &Path,
    args: &[&str],
    data: Option<&[u8]>,
    timeout: f64,
    run: impl FnOnce(&[OsString], Option<&[u8]>, f64) -> Result<CommandResult>,
) -> Result<CommandResult> {
    if ![
        ROUTE_STATUS,
        ROUTE_PREFLIGHT,
        WINDOWS_STATUS,
        WINDOWS_RECONCILE,
        NISI_STATUS,
        NISI_RECOVER,
        JEV_STATUS,
        READINESS,
        ENTRY_READINESS,
    ]
    .contains(&args)
    {
        return Err(Error::new("VALUEERROR", "unsupported launcher operation"));
    }
    if (args == NISI_RECOVER || args == JEV_STATUS) && data.is_some() {
        return Err(Error::new(
            "VALUEERROR",
            "launcher operation accepts no input",
        ));
    }
    let entry = args == ENTRY_READINESS;
    if entry && data.is_some() {
        return Err(Error::new("VALUEERROR", "universal entry accepts no input"));
    }
    let source;
    let (mut command, input) = if entry {
        source = entry_source(&root.join("bin/online-code-entry"))?;
        (
            vec![
                "/usr/bin/python3".into(),
                "-I".into(),
                "-S".into(),
                "-c".into(),
                "import sys;exec(compile(sys.stdin.buffer.read(),'<online-code-entry>','exec'))"
                    .into(),
            ],
            Some(source.as_slice()),
        )
    } else {
        (
            vec![root.join("bin/initiate-online-code-mode").into_os_string()],
            data,
        )
    };
    if input.is_some_and(|bytes| bytes.len() > if entry { MAX_ENTRY_SOURCE } else { 4096 }) {
        return Err(Error::new("VALUEERROR", "launcher input exceeded limit"));
    }
    command.extend(args.iter().map(OsString::from));
    run(&command, input, timeout)
}

struct OwnerGuard {
    owner: Option<Arc<OwnerChildren>>,
    child: SharedChild,
    registered: bool,
}

impl OwnerGuard {
    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn spawn(mut command: Command, root: Option<&Path>) -> Result<Self> {
        let owner = current_owner();
        raise_if_cancelled(owner.as_deref())?;
        if let Some(root) = root {
            command
                .env_clear()
                .envs(std::env::vars_os())
                .env("HOME", root);
        }
        let program = PathBuf::from(command.get_program());
        let inherit_env = root.is_none();
        let paths = crate::process::executable_list(&command, inherit_env);
        let child = crate::process::BoundedChild::spawn(|| {
            agiw_posix_sys::subprocess::spawn_in_new_session(command, &paths, inherit_env)
        })
        .map_err(|error| path_error(error, &program))?;
        let tracked = Self {
            owner,
            child: Arc::new(Mutex::new(OwnerChild {
                child,
                stopped: false,
            })),
            registered: true,
        };
        if let Some(owner) = tracked.owner.as_ref() {
            owner.register(&tracked.child);
        }
        Ok(tracked)
    }

    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn finish(&mut self, stop_group: bool) -> bool {
        if !self.registered {
            return true;
        }
        self.registered = false;
        let stopped = !stop_group || self.child.lock().expect("owner child").kill_private_group();
        if let Some(owner) = self.owner.as_ref() {
            owner.unregister(&self.child, stopped);
        }
        self.child
            .lock()
            .expect("owner child")
            .reap(Duration::from_secs(1));
        stopped
    }

    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn wait(&self, deadline: Instant) -> Result<Option<i32>> {
        loop {
            raise_if_cancelled(self.owner.as_deref())?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            if let Some(code) = self.child.lock().expect("owner child").poll()? {
                return Ok(Some(code));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(2)));
        }
    }

    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn collect(
        &self,
        mut pipe: io::PipeReader,
        mut data: &[u8],
        command: &[impl AsRef<OsStr>],
        timeout: f64,
    ) -> Result<CommandResult> {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        let expired = || {
            let argv = Value::Array(
                command
                    .iter()
                    .map(|arg| Value::string(python_str::fsdecode(arg.as_ref())))
                    .collect(),
            );
            Error::new(
                "TIMEOUTEXPIRED",
                format!(
                    "Command '{}' timed out after {} seconds",
                    py_str(Some(&argv)),
                    json::float_repr(timeout)
                ),
            )
        };
        let mut input = self.child.lock().expect("owner child").child.stdin.take();
        if let Some(stream) = input.as_ref() {
            agiw_posix_sys::set_nonblocking(stream)?;
        }
        let mut stdout = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            raise_if_cancelled(self.owner.as_deref())?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(expired());
            }
            let progress = write_input(&mut input, &mut data)?;
            match read_pipe(&mut pipe, &mut stdout, MAX_OUTPUT, &mut buffer)? {
                PipeProgress::Eof => break,
                PipeProgress::Oversized => {
                    return Err(Error::new("VALUEERROR", "launcher output exceeded limit"))
                }
                PipeProgress::Open if !progress => {
                    std::thread::sleep(remaining.min(Duration::from_millis(2)))
                }
                _ => (),
            }
        }
        let returncode = self.wait(deadline)?.ok_or_else(expired)?;
        raise_if_cancelled(self.owner.as_deref())?;
        Ok(CommandResult { returncode, stdout })
    }
}

impl Drop for OwnerGuard {
    // online_code_repair.py: def _run_bounded(command, data, timeout)
    fn drop(&mut self) {
        self.finish(true);
    }
}

// online_code_repair.py: def _run_bounded(command, data, timeout)
fn write_input(input: &mut Option<ChildStdin>, data: &mut &[u8]) -> io::Result<bool> {
    let Some(stream) = input else {
        return Ok(false);
    };
    match stream.write(&data[..data.len().min(8192)]) {
        Ok(written) => *data = &data[written..],
        Err(error) if error.kind() == ErrorKind::BrokenPipe => *data = &[],
        Err(error) if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
            return Ok(false)
        }
        Err(error) => return Err(error),
    }
    if data.is_empty() {
        *input = None;
    }
    Ok(true)
}

// online_code_repair.py: def _run_bounded(command, data, timeout)
pub fn run_bounded(command: &[String], data: Option<&[u8]>, timeout: f64) -> Result<CommandResult> {
    run_bounded_in(command, data, timeout, None)
}

// online_code_repair.py: def _run_bounded(command, data, timeout)
pub(super) fn run_bounded_in(
    command: &[impl AsRef<OsStr>],
    data: Option<&[u8]>,
    timeout: f64,
    root: Option<&Path>,
) -> Result<CommandResult> {
    raise_if_cancelled(current_owner().as_deref())?;
    let (program, args) = command
        .split_first()
        .ok_or_else(|| Error::new("INDEXERROR", "list index out of range"))?;
    let (reader, writer) = io::pipe()?;
    agiw_posix_sys::set_nonblocking(&reader)?;
    let mut process = Command::new(program);
    process
        .args(args)
        .stdin(if data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(writer)
        .stderr(Stdio::null());
    let mut guard = OwnerGuard::spawn(process, root)?;
    let result = guard.collect(reader, data.unwrap_or_default(), command, timeout);
    if !guard.finish(true) {
        return Err(Error::new(
            "OSERROR",
            "launcher process group could not be confirmed terminated",
        ));
    }
    result
}

// online_code_repair.py: def _start_local_api()
pub fn start_local_api() -> Result<bool> {
    start_local_api_in(&home())
}

// online_code_repair.py: def _start_local_api()
pub fn start_local_api_in(root: &Path) -> Result<bool> {
    let executable = crate::model_control::find_lms(root).map_err(|_| {
        Error::stop(
            "needs-action",
            "The owner-controlled LM Studio CLI is unavailable; no server was started.",
        )
    })?;
    let mut command = Command::new(executable);
    command
        .args(["server", "start", "--port", "1234", "--bind", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut guard = OwnerGuard::spawn(command, Some(root))?;
    let Some(exit) = guard.wait(Instant::now() + Duration::from_secs(20))? else {
        return Err(Error::stop(
            "needs-action",
            if guard.finish(true) {
                "LM Studio server start timed out; inspect the local owner state."
            } else {
                "LM Studio server start timed out, and its owner process group could not be confirmed terminated. Inspect local owner processes before retrying."
            },
        ));
    };
    guard.finish(false);
    raise_if_cancelled(guard.owner.as_deref())?;
    Ok(exit == 0)
}

// online_code_repair.py: def _pipe_json(result, limit=65536)
pub fn pipe_json(result: &CommandResult, limit: usize) -> Result<Value> {
    if result.stdout.len() > limit {
        return Err(Error::new("VALUEERROR", "owner output exceeded limit"));
    }
    let value = strict_json(if result.stdout.is_empty() {
        b"{}"
    } else {
        &result.stdout
    })?;
    if !matches!(value, Value::Object(_)) {
        return Err(Error::new("VALUEERROR", "expected object"));
    }
    Ok(value)
}

// online_code_repair.py: def _lock_matches_path(fd, path)
pub fn lock_matches_path(file: &File, path: &Path) -> bool {
    let (Ok(opened), Ok(current)) = (file.metadata(), path.symlink_metadata()) else {
        return false;
    };
    opened.is_file()
        && current.is_file()
        && opened.nlink() == 1
        && current.nlink() == 1
        && (opened.dev(), opened.ino()) == (current.dev(), current.ino())
}

#[must_use]
pub struct OwnerLock {
    file: Option<File>,
    locked: bool,
    nisi_mark: Option<Hold>,
}

impl OwnerLock {
    // online_code_repair.py: def _hold_lock(path)
    pub(super) fn acquire(file: File, path: &Path, nisi_mark: Option<Hold>) -> (bool, Self) {
        let locked = file.try_lock().is_ok();
        let held = locked && lock_matches_path(&file, path);
        let guard = Self {
            file: Some(file),
            locked,
            nisi_mark: nisi_mark.filter(|_| held),
        };
        (held, guard)
    }

    // online_code_repair.py: def _hold_lock(path)
    fn unlock_and_close(&mut self) -> io::Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let unlocked = if self.locked { file.unlock() } else { Ok(()) };
        drop(self.nisi_mark.take());
        agiw_posix_sys::peer_feed::finish_write(file)?;
        unlocked
    }

    // online_code_repair.py: def _hold_lock(path)
    pub fn release(mut self) -> Result<()> {
        self.unlock_and_close().map_err(Error::from)
    }
}

impl AsRef<File> for OwnerLock {
    // online_code_repair.py: def _hold_lock(path)
    fn as_ref(&self) -> &File {
        self.file.as_ref().expect("owner lock already released")
    }
}

impl Drop for OwnerLock {
    // online_code_repair.py: def _hold_lock(path)
    fn drop(&mut self) {
        if let Err(error) = self.unlock_and_close() {
            eprintln!("OwnerLock: failed to unlock or close the owner file during drop: {error}");
            std::process::abort();
        }
    }
}

// online_code_repair.py: def _hold_lock(path)
pub fn hold_lock(path: &Path) -> (bool, Option<OwnerLock>) {
    let Ok(file) = File::options()
        .read(true)
        .write(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
    else {
        return (false, None);
    };
    let (held, lock) = OwnerLock::acquire(file, path, None);
    (held, Some(lock))
}

impl Guard for (OwnerLock, Option<Hold>) {
    // online_code_repair.py: def hold_router(self)
    fn release(self: Box<Self>) -> Result<()> {
        let (lock, mark) = *self;
        let result = lock.release();
        drop(mark);
        result
    }
}

// online_code_repair.py: def dispatch_status(self)
pub fn dispatch_reason(value: &Value) -> Result<String> {
    if field(value, "ok") == &Value::Bool(true) {
        return Ok("ok".into());
    }
    let Some(reason) = hashable_text(field(value, "reason"))? else {
        return Ok("other".into());
    };
    let content = |s: &str| PC_CONTENT_ERRORS.iter().any(|prefix| s.starts_with(prefix));
    if content(reason) {
        return Ok("pc-state".into());
    }
    let reason = match reason.split_once(": ") {
        Some((prefix, rest))
            if prefix.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && prefix
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_') =>
        {
            rest
        }
        _ => reason,
    };
    Ok(if content(reason) || PC_STATE_REASONS.contains(&reason) {
        "pc-state".into()
    } else if SHARE_IO_FAULTS.contains(&reason) {
        reason.into()
    } else {
        "other".into()
    })
}

pub trait Share: Send + Sync {
    // online_code_repair.py: def configuration_ready(self)
    fn configuration_ready(&self) -> bool {
        true
    }
    // online_code_repair.py: def mounted(self)
    fn mounted(&self) -> Option<bool>;
    // online_code_repair.py: def stuck_readers(self)
    fn stuck_readers(&self) -> Option<usize>;
    // online_code_repair.py: def dispatch_status(self)
    fn dispatch_status(&self) -> Result<String>;
    // online_code_repair.py: def settle(self, seconds)
    fn settle(&self, seconds: f64) -> Result<()>;
    // online_code_repair.py: def hold_router(self)
    fn hold_router(&self) -> (bool, Option<Box<dyn Guard>>) {
        (false, None)
    }
    // online_code_repair.py: def open_jobs(self)
    fn open_jobs(&self) -> Result<Option<usize>> {
        Ok(None)
    }
}

pub struct ShareControl {
    config: Option<ShareConfig>,
    root: PathBuf,
}

impl Default for ShareControl {
    // online_code_repair.py: def __init__(self)
    fn default() -> Self {
        Self {
            config: share_config_from_env(),
            root: home(),
        }
    }
}

impl Share for ShareControl {
    // online_code_repair.py: def configuration_ready(self)
    fn configuration_ready(&self) -> bool {
        self.config.is_some()
    }

    // online_code_repair.py: def mounted(self)
    fn mounted(&self) -> Option<bool> {
        let config = self.config.as_ref()?;
        let listing = bounded_command(
            vec!["/sbin/mount".to_owned(), "-t".into(), "smbfs".into()],
            65536,
            2.0,
            &[0],
        )
        .ok()?;
        config.mounted(&listing)
    }

    // online_code_repair.py: def stuck_readers(self)
    fn stuck_readers(&self) -> Option<usize> {
        windows_worker_stuck_readers()
    }

    // online_code_repair.py: def dispatch_status(self)
    fn dispatch_status(&self) -> Result<String> {
        let command = [
            "/usr/bin/python3".into(),
            "-I".into(),
            "-S".into(),
            self.root
                .join("bin/chami-dispatch")
                .to_string_lossy()
                .into_owned(),
            "status".into(),
            "--json".into(),
            "--no-list".into(),
        ];
        match run_bounded(&command, None, 10.0).and_then(|reply| pipe_json(&reply, 65536)) {
            Ok(value) => dispatch_reason(&value),
            Err(error) if error.code == "_CANCELLED" => Err(error),
            Err(error) if error.code == "TIMEOUTEXPIRED" => Ok("timeout".into()),
            Err(_) => Ok("other".into()),
        }
    }

    // online_code_repair.py: def hold_router(self)
    fn hold_router(&self) -> (bool, Option<Box<dyn Guard>>) {
        let mark = monitor_router_hold();
        let (held, lock) = hold_lock(&self.root.join(".local/state/codemode-router/owner.lock"));
        let mark = held.then_some(mark);
        (
            held,
            lock.map(|lock| Box::new((lock, mark)) as Box<dyn Guard>),
        )
    }

    // online_code_repair.py: def open_jobs(self)
    fn open_jobs(&self) -> Result<Option<usize>> {
        unsettled_jobs(
            &self.root.join(".local/state/chami-dispatch/jobs.jsonl"),
            wall_time(),
        )
    }

    // online_code_repair.py: def settle(self, seconds)
    fn settle(&self, seconds: f64) -> Result<()> {
        let owner = current_owner();
        raise_if_cancelled(owner.as_deref())?;
        if let Some(owner) = owner.as_ref() {
            owner.wait(seconds);
        } else {
            std::thread::sleep(Duration::from_secs_f64(seconds));
        }
        raise_if_cancelled(owner.as_deref())
    }
}

impl ShareControl {
    // online_code_repair.py: def __init__(self)
    pub fn new(root: &Path, username: &str, hosts: &str) -> Self {
        Self {
            config: share_config(username, hosts),
            root: root.to_path_buf(),
        }
    }

    // online_code_repair.py: def hold_owner(self)
    pub fn hold_owner(&self) -> (bool, Option<OwnerLock>) {
        hold_lock(&self.root.join(".local/state/codemode-windows/owner.lock"))
    }

    // online_code_repair.py: def reachable_host(self)
    pub fn reachable_host(&self) -> Option<String> {
        for host in self.config.as_ref()?.hosts.iter().take(2) {
            let addr = Ipv4Addr::from(crate::ip_address::ipv4_from_string(host)?);
            if TcpStream::connect_timeout(&(addr, 445).into(), Duration::from_secs(2)).is_ok() {
                return Some(host.clone());
            }
        }
        None
    }

    // online_code_repair.py: def force_unmount(self)
    pub fn force_unmount(&self) -> Result<bool> {
        if self.config.is_none() {
            return Ok(false);
        }
        share_command(
            &["/sbin/umount".into(), "-f".into(), SHARE_MOUNT.into()],
            20.0,
        )
    }

    // online_code_repair.py: def mount(self, host)
    pub fn mount(&self, host: &str) -> Result<bool> {
        let Some(config) = self
            .config
            .as_ref()
            .filter(|cfg| cfg.hosts.iter().take(2).any(|name| name == host))
        else {
            return Err(Error::new("VALUEERROR", "untrusted share host"));
        };
        let script = format!(
            "mount volume \"smb://{}:@{host}/SharedChami\"",
            config.username
        );
        share_command(&["/usr/bin/osascript".into(), "-e".into(), script], 45.0)
    }
}

// online_code_repair.py: def mount(self, host)
fn share_command(command: &[String], timeout: f64) -> Result<bool> {
    match run_bounded(command, None, timeout) {
        Ok(reply) => Ok(reply.returncode == 0),
        Err(error) if error.code == "_CANCELLED" => Err(error),
        Err(_) => Ok(false),
    }
}

// online_code_repair.py: def windows_inference_probe()
pub fn probe_result(reply: &CommandResult) -> Result<Value> {
    let value = pipe_json(reply, 4096)?;
    let expected = match text(field(&value, "status")) {
        Some("success") => 0,
        Some("error" | "not-run" | "unresolved") => 3,
        _ => return Err(Error::new("VALUEERROR", "unknown probe status")),
    };
    if reply.returncode != expected {
        return Err(Error::new(
            "VALUEERROR",
            "probe exit contradicts its evidence",
        ));
    }
    Ok(value)
}

// online_code_repair.py: def windows_inference_probe()
pub fn windows_inference_probe(root: &Path) -> Result<Value> {
    let script = root.join("windows_probe.py");
    let command = [
        "/usr/bin/python3".into(),
        "-I".into(),
        "-S".into(),
        script.to_string_lossy().into_owned(),
        "60".into(),
    ];
    probe_outcome(run_bounded(&command, None, 115.0))
}

// online_code_repair.py: def windows_inference_probe()
pub fn probe_outcome(result: Result<CommandResult>) -> Result<Value> {
    match result.and_then(|reply| probe_result(&reply)) {
        Ok(value) => Ok(value),
        Err(error) if error.code == "_CANCELLED" => Err(error),
        Err(error) if error.code == "TIMEOUTEXPIRED" => {
            Ok(Value::object(vec![("status", Value::string("timeout"))]))
        }
        Err(_) => Ok(Value::object(vec![
            ("status", Value::string("unresolved")),
            ("code", Value::string("PROBE_FAILED")),
        ])),
    }
}

// telemetry.py: def _windows_worker_stuck_readers()
pub fn windows_worker_stuck_readers() -> Option<usize> {
    windows_worker_stuck_readers_at(
        &std::env::home_dir()?,
        agiw_posix_sys::getuid(),
        Duration::from_secs(1),
    )
}

// telemetry.py: def _windows_worker_stuck_readers()
pub(crate) fn windows_worker_stuck_readers_at(
    root: &Path,
    uid: u32,
    budget: Duration,
) -> Option<usize> {
    crate::telemetry_windows_worker_live::stuck_readers(
        root,
        uid,
        current_owner().map(|owner| owner.cancelled.clone()),
        budget,
    )
}

// telemetry.py: def _windows_worker_stuck_readers()
pub fn count_stuck_readers(listing: &str, root: &Path, uid: u32) -> Option<usize> {
    let user = uid.to_string();
    let bin = root.join("bin");
    let suffixes = [
        "chami-dispatch _io-child",
        "chami-ensure --probe",
        "chami-ensure --probe-read-only",
    ]
    .map(|file| bin.join(file).to_string_lossy().into_owned());
    let mut parsed = false;
    let mut count = 0;
    for line in splitlines(listing) {
        let Some((uid, tail)) = lstrip(line).split_once(isspace) else {
            continue;
        };
        let Some((state, command)) = lstrip(tail).split_once(isspace) else {
            continue;
        };
        let command = lstrip(command);
        if command.is_empty() || matches!(crate::telemetry::lsof_pid(uid), Ok(None)) {
            continue;
        }
        parsed = true;
        if uid == user
            && state.starts_with('U')
            && suffixes.iter().any(|suffix| command.ends_with(suffix))
        {
            count += 1;
        }
    }
    parsed.then_some(count)
}

// online_code_repair.py: def open_jobs(self)
pub fn unsettled_jobs(path: &Path, now: f64) -> Result<Option<usize>> {
    let skip_pid_probe = |_| false;
    let (jobs, _) =
        windows_jobs(path, agiw_posix_sys::getuid(), now, &skip_pid_probe).map_err(|error| {
            let error = crate::telemetry_router_projection::ProjectionError::from(error);
            Error::new(error.code, error.message)
        })?;
    if text(field(&jobs, "journal")) != Some("recorded")
        || field(&jobs, "complete") != &Value::Bool(true)
    {
        return Ok(None);
    }
    let Value::Integer(count) = field(&jobs, "unsettled") else {
        return Ok(None);
    };
    Ok(count.parse().ok())
}
