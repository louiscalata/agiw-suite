use crate::json::text::Text;
use crate::process::ChildGuard;
use crate::python_str::fsencode;
use std::ffi::OsString;
use std::io::{self, Read, Write};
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

// eci_fast_check_adapter.py: def main(argv=None)
pub fn finish(code: u8, stdout: &(impl Text + ?Sized), stderr: &str) -> ExitCode {
    let Ok(bytes) = fsencode(stdout) else {
        return ExitCode::FAILURE;
    };
    let out = emit(io::stdout().lock(), bytes.as_encoded_bytes());
    let err = emit(io::stderr().lock(), stderr.as_bytes());
    if out.and(err).is_err() {
        return ExitCode::FAILURE;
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
