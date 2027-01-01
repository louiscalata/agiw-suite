use super::{
    s, Arc, ControlError, Duration, Instant, Operation, Ordering, Outcome, PathBuf, Value,
};
use crate::mem_guard_common::{filename, os_error};
use crate::python_str::isspace;
use crate::telemetry_live::{
    lms_environment, read_pipe, require_lmstudio_running, system_run, CommandOutcome, CommandSpec,
    PipeProgress, LMSTUDIO_NOT_RUNNING, LMSTUDIO_UNKNOWN,
};
use std::io::{self, PipeReader};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

pub const MAX_OUTPUT: usize = 64 * 1024;
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
pub const UNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

// model_control.py: def _find_lms()
pub fn find_lms(home: &Path) -> Outcome<PathBuf> {
    let root = home.join(".lmstudio");
    let bin = root.join("bin");
    let fixed = bin.join("lms");
    let unsafe_cli =
        || ControlError::new(503, "The installed LM Studio CLI is unavailable or unsafe.");
    let uid = agiw_posix_sys::getuid();
    for path in [&root, &bin, &fixed] {
        let info = path.symlink_metadata().map_err(|_| unsafe_cli())?;
        let valid = if path == &fixed {
            info.is_file() && info.nlink() == 1 && agiw_posix_sys::access_executable(path)
        } else {
            info.is_dir()
        };
        if !valid || info.uid() != uid || info.mode() & 0o022 != 0 {
            return Err(unsafe_cli());
        }
    }
    Ok(fixed)
}

// model_control.py: def capability()
pub fn capability(home: &Path) -> Value {
    let supported = find_lms(home).is_ok();
    let reason = if supported {
        "Explicit local LM Studio model controls are available."
    } else {
        "The installed LM Studio CLI is unavailable or unsafe on this Mac."
    };
    Value::object(vec![
        ("supported", Value::Bool(supported)),
        ("reason", s(reason)),
    ])
}

// model_control.py: def _clean_output(data)
pub fn clean_output(data: &[u8]) -> String {
    let decoded = String::from_utf8_lossy(data);
    let mut rest = decoded.as_ref();
    let mut stripped = String::new();
    while let Some((prefix, tail)) = rest.split_once("\x1b[") {
        stripped.push_str(prefix);
        let end = tail.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
        if end.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
            rest = &end[1..];
        } else {
            stripped.push_str("\x1b[");
            rest = tail;
        }
    }
    stripped.push_str(rest);
    stripped
        .split(isspace)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}

pub struct Cli {
    pub home: PathBuf,
    pub command: Arc<dyn Fn(&Path) -> Command + Send + Sync>,
    pub process_table: Box<dyn Fn(&CommandSpec) -> CommandOutcome + Send + Sync>,
    pub load_timeout: Duration,
    pub unload_timeout: Duration,
}

impl Cli {
    // model_control.py: def _run_cli(action, model_id, *, operation=None)
    pub fn new(home: PathBuf, command: impl Fn(&Path) -> Command + Send + Sync + 'static) -> Self {
        Self {
            home,
            command: Arc::new(command),
            process_table: Box::new(system_run),
            load_timeout: LOAD_TIMEOUT,
            unload_timeout: UNLOAD_TIMEOUT,
        }
    }
}

// model_control.py: def _run_cli(action, model_id, *, operation=None)
fn failure(error: io::Error, file: Option<&Path>) -> ControlError {
    let err = os_error(&error, file.map(filename), None);
    let class = match err.code() {
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "PERMISSIONERROR" => "PermissionError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "BLOCKINGIOERROR" => "BlockingIOError",
        "TIMEOUTERROR" => "TimeoutError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        _ => "OSError",
    };
    ControlError::exception(class, err.text())
}

struct Leader<'a> {
    child: &'a mut Child,
    signal: &'a dyn Fn(i32, i32) -> io::Result<()>,
    operation: Option<&'a Operation>,
    reaped: bool,
    argv: Vec<Value>,
}

impl Leader<'_> {
    // model_control.py: def _run_cli(action, model_id, *, operation=None)
    fn run(mut self, action: &str, timeout: Duration, mut reader: PipeReader) -> Outcome<()> {
        let result = self.collect(action, timeout, &mut reader);
        let cleanup = self.cleanup();
        if let Some(op) = self.operation {
            if cleanup.is_err() {
                op.cleanup_failed.store(true, Ordering::Release);
            }
        }
        drop(reader);
        if let Some(op) = self.operation {
            if self.reaped {
                op.release(self.child.id());
            }
        }
        cleanup.and(result)
    }

    // model_control.py: def _run_cli(action, model_id, *, operation=None)
    fn reap(&mut self) -> Outcome<Option<i32>> {
        let Some(exit) = self.child.try_wait().map_err(|e| failure(e, None))? else {
            return Ok(None);
        };
        self.reaped = true;
        exit.code()
            .or_else(|| exit.signal().map(|sig| -sig))
            .map(Some)
            .ok_or_else(|| ControlError::exception("OSError", "invalid exit status"))
    }

    // model_control.py: def _run_cli(action, model_id, *, operation=None)
    fn cleanup(&mut self) -> Outcome<()> {
        if self.reaped {
            return Ok(());
        }
        let pid = i32::try_from(self.child.id())
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| ControlError::exception("OSError", "invalid child pid"))?;
        match (self.signal)(-pid, agiw_posix_sys::SIGKILL) {
            Ok(()) => {
                if let Some(op) = self.operation {
                    op.group_signal_sent.store(true, Ordering::Release);
                }
            }
            Err(e) if e.raw_os_error() == Some(3) => (),
            // Darwin can deny killpg for a lone zombie. Probe only for existence.
            Err(e)
                if e.raw_os_error() == Some(1)
                    && matches!(agiw_posix_sys::peek_exit_code(self.child), Ok(Some(code)) if code != 0)
                    && self.reap()?.is_some()
                    && agiw_posix_sys::kill(-pid, 0)
                        .is_err_and(|err| err.raw_os_error() == Some(3)) =>
            {
                return Ok(())
            }
            Err(e) => return Err(failure(e, None)),
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.reap()?.is_none() {
            if Instant::now() >= deadline {
                return Err(ControlError::exception(
                    "TimeoutExpired",
                    format!(
                        "Command '{}' timed out after 2 seconds",
                        crate::mem_guard_common::py_str(Some(&Value::Array(self.argv.clone())))
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    // model_control.py: def _run_cli(action, model_id, *, operation=None)
    fn collect(&mut self, action: &str, timeout: Duration, pipe: &mut PipeReader) -> Outcome<()> {
        let deadline = Instant::now() + timeout;
        let operation = self.operation;
        let check = || {
            if let Some(op) = operation {
                op.check()?;
            }
            if Instant::now() >= deadline {
                return Err(ControlError::new(
                    504,
                    format!(
                        "LM Studio {action} timed out after {} seconds.",
                        timeout.as_secs()
                    ),
                ));
            }
            Ok(())
        };
        let mut output = Vec::new();
        let mut buffer = [0; 4096];
        let sleep = || {
            std::thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            )
        };
        loop {
            check()?;
            match read_pipe(pipe, &mut output, MAX_OUTPUT, &mut buffer)
                .map_err(|e| failure(e, None))?
            {
                PipeProgress::Eof => break,
                PipeProgress::Oversized => {
                    return Err(ControlError::new(
                        502,
                        "LM Studio command output exceeded the safety limit.",
                    ))
                }
                PipeProgress::Open => sleep(),
                PipeProgress::Data | PipeProgress::Interrupted => (),
            }
        }
        let exit = loop {
            check()?;
            if let Some(status) =
                agiw_posix_sys::peek_exit_code(self.child).map_err(|e| failure(e, None))?
            {
                if status == 0 {
                    self.reap()?;
                }
                break status;
            }
            sleep();
        };
        if let Some(op) = self.operation {
            op.check()?;
        }
        if exit != 0 {
            let detail = clean_output(&output);
            let gap = if detail.is_empty() { "" } else { " " };
            return Err(ControlError::new(
                502,
                format!("LM Studio {action} failed (exit {exit}).{gap}{detail}"),
            ));
        }
        Ok(())
    }
}

// model_control.py: def _run_cli(action, model_id, *, operation=None)
pub fn run_cli(
    cli: &Cli,
    action: &str,
    model_id: &str,
    operation: Option<&Operation>,
) -> Outcome<()> {
    if let Some(op) = operation {
        op.check()?;
    }
    let executable = find_lms(&cli.home).inspect_err(|_| {
        if let Some(op) = operation.filter(|_| action == "unload") {
            op.unload_refused.store(true, Ordering::Release);
        }
    })?;
    let mut command = (cli.command)(&executable);
    let timeout = if action == "load" {
        command.args(["load", model_id, "--yes"]);
        cli.load_timeout
    } else {
        command.args(["unload", model_id]);
        cli.unload_timeout
    };
    if let Some(op) = operation {
        op.check()?;
    }
    if model_id.contains('\0') {
        return Err(ControlError::exception("ValueError", "embedded null byte"));
    }
    let argv = std::iter::once(executable.as_os_str())
        .chain(command.get_args())
        .map(|part| Value::String(crate::python_str::fsdecode(part)))
        .collect();
    let (reader, writer) = io::pipe().map_err(|e| failure(e, None))?;
    agiw_posix_sys::set_nonblocking(&reader).map_err(|e| failure(e, None))?;
    command
        .stdin(Stdio::null())
        .stderr(writer.try_clone().map_err(|e| failure(e, None))?)
        .stdout(writer);
    agiw_posix_sys::start_new_session(&mut command).map_err(|e| failure(e, None))?;
    // model_control.py: _run_cli checks again after the worker's inventory check.
    if let Some(op) = operation.filter(|op| op.automatic_unload) {
        let mut probe = &cli.process_table;
        require_lmstudio_running(&mut probe).map_err(|error| {
            let message = match error.kind {
                LMSTUDIO_NOT_RUNNING => "LM Studio is not running; automatic unload was not attempted.",
                LMSTUDIO_UNKNOWN => "Could not tell whether LM Studio is running; automatic unload was not attempted.",
                _ => return ControlError::exception(error.kind.0, error.to_string()),
            };
            op.unload_refused.store(true, Ordering::Release);
            ControlError::new(503, message)
        })?;
        // A quitting app can still have a process. Never retry without this environment.
        command.envs(
            lms_environment(&cli.home, Path::new("."), true).map_err(|error| {
                ControlError::exception(error.0, "Invalid LM Studio server info path")
            })?,
        );
        op.check()?;
    }
    let mut child = crate::process::BoundedChild::spawn(|| command.spawn())
        .map_err(|e| failure(e, Some(&executable)))?;
    let leader = Leader {
        child: &mut child,
        signal: &agiw_posix_sys::kill,
        operation,
        reaped: false,
        argv,
    };
    drop(command);
    if let Some(op) = operation {
        op.register(leader.child.id());
    }
    leader.run(action, timeout, reader)
}

#[cfg(test)]
#[path = "../../tests/model_control/cleanup.rs"]
mod tests;
