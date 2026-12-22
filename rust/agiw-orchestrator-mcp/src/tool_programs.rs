use crate::json::text::Text;
use crate::mem_guard_common;
use crate::process::{drain, ChildGuard};
use crate::python_str::fsencode_with_message;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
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
        return finish_buffered(1, "", "Unexpected argument namespace\n");
    };
    if code == 1 && stdout.is_empty() && stderr.is_empty() {
        return finish_buffered(1, "", "Pilot report outcome was not COMPLETED\n");
    }
    finish_buffered(code, &stdout, &stderr)
}

pub(crate) struct WatchOutput<W: Write> {
    pending: Vec<u8>,
    stream: BufWriter<W>,
}

impl<W: Write> WatchOutput<W> {
    const CHUNK_SIZE: usize = 8192;

    // CPython 3.13, Python/pylifecycle.c: static PyObject* create_stdio(...)
    pub(crate) fn new(stream: W) -> Self {
        let stdout = io::stdout();
        let size = if stdout.is_terminal() {
            0
        } else {
            stdout
                .as_fd()
                .try_clone_to_owned()
                .map(File::from)
                .and_then(|file| file.metadata())
                .map_or(Self::CHUNK_SIZE, |meta| meta.blksize() as usize)
        };
        Self {
            pending: Vec::new(),
            stream: BufWriter::with_capacity(size, stream),
        }
    }

    // mem_guard.py: def show(events)
    pub(crate) fn progress(&mut self) {
        if self.stream.buffer().is_empty() && !self.pending.is_empty() {
            if let Ok(n) = self.stream.get_mut().write(&self.pending) {
                self.pending.drain(..n);
            }
        }
    }

    // CPython 3.13, Modules/_io/textio.c: static int _textiowrapper_writeflush(textio *self)
    fn drain(&mut self) -> io::Result<()> {
        let result = self.stream.write_all(&self.pending);
        self.pending.clear();
        result
    }
}

impl<W: Write> Write for WatchOutput<W> {
    // CPython 3.13, Modules/_io/textio.c: _io_TextIOWrapper_write_impl(textio *self, PyObject *text)
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() >= Self::CHUNK_SIZE || self.stream.capacity() == 0 {
            self.drain()?;
            self.stream.write_all(bytes)?;
        } else {
            self.pending.extend_from_slice(bytes);
            if self.pending.len() >= Self::CHUNK_SIZE {
                self.drain()?;
            }
        }
        Ok(bytes.len())
    }

    // CPython 3.13, Modules/_io/textio.c: _io_TextIOWrapper_flush_impl(textio *self)
    fn flush(&mut self) -> io::Result<()> {
        self.drain()?;
        self.stream.flush()
    }
}

// CPython 3.13, Python/pylifecycle.c: static int flush_std_files(void)
pub(crate) fn finish_buffered_to<T: From<u8>>(
    code: T,
    stdout: &[u8],
    stderr: &[u8],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> T {
    let diagnostic = err.write_all(stderr).and_then(|()| err.flush());
    if let Err(error) = out.write_all(stdout).and_then(|()| out.flush()) {
        let _ = crate::agiw_program::flush_error(&error, err);
    } else if diagnostic.is_ok() {
        return code;
    }
    T::from(120)
}

// agiw/windows_worker_receipt_check.py: def main(argv=None)
pub fn finish_buffered(code: u8, stdout: &(impl Text + ?Sized), stderr: &str) -> ExitCode {
    let (text, points) = stdout.parts();
    let encoded;
    let bytes = if points.is_empty() {
        text.as_bytes()
    } else {
        encoded = match fsencode_with_message(stdout) {
            Ok(bytes) => bytes,
            Err((_, message)) => return failure(&format!("UnicodeEncodeError: {message}")),
        };
        encoded.as_encoded_bytes()
    };
    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    let mut out_file = out.as_fd().try_clone_to_owned().map(File::from);
    let mut err_file = err.as_fd().try_clone_to_owned().map(File::from);
    ExitCode::from(finish_buffered_to(
        code,
        bytes,
        stderr.as_bytes(),
        out_file.as_mut().map_or(&mut out as &mut dyn Write, |f| f),
        err_file.as_mut().map_or(&mut err as &mut dyn Write, |f| f),
    ))
}

// free_pool_call.py: def error(self, message)
pub fn finish_pool_usage(message: &str) -> ExitCode {
    use crate::free_pool_call::{write, EXIT_USAGE};
    use crate::json::Value;
    let Ok(mut file) = io::stderr().as_fd().try_clone_to_owned().map(File::from) else {
        return finish_buffered(EXIT_USAGE, "", message);
    };
    let Err(error) = file.write_all(message.as_bytes()) else {
        return ExitCode::from(EXIT_USAGE);
    };
    let capacity = file
        .metadata()
        .map_or(WatchOutput::<File>::CHUNK_SIZE, |m| m.blksize() as usize);
    let code = if message.len() < capacity {
        120
    } else {
        EXIT_USAGE
    };
    let line = write(&Value::object(vec![
        ("error", Value::string(crate::http::socket_class(&error))),
        ("exit", Value::integer(EXIT_USAGE.into())),
        ("refused", Value::string("INPUT_UNAVAILABLE")),
    ]));
    finish_buffered(code, &line, "")
}

// free_pool_lane.py: def main(argv=None)
pub fn finish_pool_output(
    code: u8,
    stdout: &(impl Text + ?Sized),
    refusal: Option<&str>,
) -> ExitCode {
    let (text, points) = stdout.parts();
    if !points.is_empty() || text.len() < WatchOutput::<File>::CHUNK_SIZE {
        return finish_buffered(code, stdout, "");
    }
    let Ok(file) = io::stdout().as_fd().try_clone_to_owned().map(File::from) else {
        return finish_buffered(code, stdout, "");
    };
    let mut out = WatchOutput::new(file);
    if let Err(error) = out.write_all(text.as_bytes()) {
        let line = crate::agiw_monitor::startup_error(&error);
        let context = refusal.map_or_else(String::new, |reason| {
            format!("Refused: {reason}\n\nDuring handling of the above exception, another exception occurred:\n\n")
        });
        return finish_buffered(1, "", &format!("{context}{line}\n"));
    }
    ExitCode::from(finish_buffered_to(
        code,
        b"",
        b"",
        &mut out,
        &mut io::stderr(),
    ))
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
