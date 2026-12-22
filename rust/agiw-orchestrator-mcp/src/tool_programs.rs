use crate::json::text::Text;
use crate::mem_guard_common;
use crate::process::{drain, ChildGuard};
use crate::python_str::fsencode_with_message;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod fleet;
mod pool;
pub use fleet::{metadata, pilot_env, run_pilot};
pub use pool::FreePool;

// free_pool_call.py: def main(argv=None)
pub fn argv() -> Result<Vec<String>, OsString> {
    std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect()
}

// fleet_local_pilot.py: def emit(text, file=None)
fn emit(mut stream: impl Write, bytes: &[u8]) -> io::Result<()> {
    match stream.write_all(bytes).and_then(|()| stream.flush()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

// fleet_local_pilot.py: def emit(text, file=None)
pub fn failure(message: &str) -> ExitCode {
    let _ = emit(io::stderr().lock(), format!("{message}\n").as_bytes());
    ExitCode::FAILURE
}

// once_common.py: def finish_run(tag, proc, log, record)
pub(crate) fn io_error(e: io::Error, path: Option<&Path>) -> crate::fleet_local_pilot::PilotError {
    let (code, message) = mem_guard_common::io_error_parts(&e, path);
    crate::fleet_local_pilot::PilotError { code, message }
}

// fleet_local_pilot.py: def emit(text, file=None)
pub fn io_failure(e: io::Error, path: Option<&Path>) -> ExitCode {
    let err = io_error(e, path);
    let class = crate::service::os_error_class(err.code).unwrap_or("OSError");
    failure(&format!("{class}: {}", err.message))
}

// export-build-inputs.py: def main()
pub fn checkout_root() -> Result<PathBuf, ExitCode> {
    let exe = std::env::current_exe().map_err(|e| io_failure(e, None))?;
    let resolved = exe.canonicalize().map_err(|e| io_failure(e, Some(&exe)))?;
    resolved
        .parent()
        .and_then(crate::checkout::find_checkout)
        .map(Path::to_owned)
        .ok_or_else(|| failure("AGIW checkout not found"))
}

// fleet_local_pilot.py: def main()
pub fn finish_pilot(result: crate::argparse::Parsed) -> ExitCode {
    let crate::argparse::Parsed::Exit {
        code,
        stdout,
        stderr,
    } = result
    else {
        return failure("Unexpected argument namespace");
    };
    if code == 1 && stdout.is_empty() && stderr.is_empty() {
        return failure("Pilot report outcome was not COMPLETED");
    }
    finish(code, &stdout, &stderr)
}

// agiw/windows_worker_receipt_check.py: def main(argv=None)
pub fn finish_buffered(code: u8, stdout: &str, stderr: &str) -> ExitCode {
    let mut err = io::stderr().lock();
    let diagnostic = err.write_all(stderr.as_bytes()).and_then(|()| err.flush());
    let mut out = io::stdout().lock();
    if let Err(error) = out.write_all(stdout.as_bytes()).and_then(|()| out.flush()) {
        let _ = crate::agiw_program::flush_error(&error, &mut err);
    } else if diagnostic.is_ok() {
        return ExitCode::from(code);
    }
    ExitCode::from(120)
}

// eci_fast_check_adapter.py: def main(argv=None)
pub fn finish(code: u8, stdout: &(impl Text + ?Sized), stderr: &str) -> ExitCode {
    let bytes = match fsencode_with_message(stdout) {
        Ok(bytes) => bytes,
        Err((_, message)) => return failure(&format!("UnicodeEncodeError: {message}")),
    };
    let out = emit(io::stdout().lock(), bytes.as_encoded_bytes());
    if let Err(e) = emit(io::stderr().lock(), stderr.as_bytes()) {
        return io_failure(e, None);
    }
    if let Err(e) = out {
        return io_failure(e, None);
    }
    ExitCode::from(code)
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
pub(crate) fn communicate(
    command: &mut Command,
    input: String,
    timeout: Duration,
) -> io::Result<Output> {
    communicate_limited(command, input, timeout, u64::MAX)
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
pub(crate) fn communicate_limited(
    command: &mut Command,
    input: String,
    timeout: Duration,
    limit: u64,
) -> io::Result<Output> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let child = ChildGuard(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    collect_limited(child, Some(input), deadline, limit)
}

// free_pool_lane.py: def _invoke(self, script, body, request, model)
pub(crate) fn collect_output(
    child: ChildGuard,
    input: Option<String>,
    deadline: Instant,
) -> io::Result<Output> {
    collect_limited(child, input, deadline, u64::MAX)
}

// free_pool_call.py: def post(machine, model_id, prompt, max_out, timeout, effort=None)
fn collect_limited(
    mut child: ChildGuard,
    input: Option<String>,
    deadline: Instant,
    limit: u64,
) -> io::Result<Output> {
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let out = child.0.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let err = child.0.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let stdout = drain(out.take(limit.saturating_add(1)))?;
    let stderr = drain(err.take(limit))?;
    let timeout_error = |_| io::ErrorKind::TimedOut;
    if let Some(input) = input {
        let mut stdin = child.0.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let (tx, rx) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            let _ = tx.send(emit(&mut stdin, input.as_bytes()));
        })?;
        rx.recv_timeout(remaining()).map_err(timeout_error)??;
    }
    let stdout = stdout.recv_timeout(remaining()).map_err(timeout_error)??;
    if stdout.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let stderr = stderr.recv_timeout(remaining()).map_err(timeout_error)??;
    loop {
        if let Some(status) = child.0.try_wait()? {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        let wait = remaining().min(Duration::from_millis(5));
        if wait.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(wait);
    }
}
