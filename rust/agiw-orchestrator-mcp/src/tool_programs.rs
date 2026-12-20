use crate::json::text::Text;
use crate::mem_guard_common;
use crate::process::ChildGuard;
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
    let (code, message) = if e.raw_os_error().is_some() {
        let err = mem_guard_common::os_error(&e, path.map(mem_guard_common::filename), None);
        (err.code(), err.text())
    } else {
        (
            crate::fleet::io_error_code(e.kind()).unwrap_or("OSERROR"),
            e.to_string(),
        )
    };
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

// eci_fast_check_adapter.py: def main(argv=None)
pub fn finish(code: u8, stdout: &(impl Text + ?Sized), stderr: &str) -> ExitCode {
    let bytes = match fsencode_with_message(stdout) {
        Ok(bytes) => bytes,
        Err((_, message)) => return failure(&format!("UnicodeEncodeError: {message}")),
    };
    let out = emit(io::stdout().lock(), bytes.as_encoded_bytes());
    if emit(io::stderr().lock(), stderr.as_bytes()).is_err() {
        return ExitCode::FAILURE;
    }
    if let Err(e) = out {
        return io_failure(e, None);
    }
    ExitCode::from(code)
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn drain(mut pipe: impl Read + Send + 'static) -> io::Result<mpsc::Receiver<io::Result<Vec<u8>>>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let _ = tx.send(pipe.read_to_end(&mut bytes).map(|_| bytes));
    })?;
    Ok(rx)
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
pub(crate) fn communicate(
    command: &mut Command,
    input: String,
    timeout: Duration,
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
    collect_output(child, Some(input), deadline)
}

// free_pool_lane.py: def _invoke(self, script, body, request, model)
pub(crate) fn collect_output(
    mut child: ChildGuard,
    input: Option<String>,
    deadline: Instant,
) -> io::Result<Output> {
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let stdout = drain(child.0.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?)?;
    let stderr = drain(child.0.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?)?;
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
