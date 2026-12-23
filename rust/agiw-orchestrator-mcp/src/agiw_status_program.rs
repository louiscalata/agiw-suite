use crate::agiw_monitor::startup_error;
use crate::agiw_program::flush_error;
use crate::agiw_status::{self, Outcome};
use crate::json::{PyStr, Value};
use encoding::Encoder;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;

mod encoding;
mod lookup;
mod namereplace;

const CHUNK: usize = 8192;

// agiw_status.py: def main(argv=None)
fn stream(fd: impl AsFd) -> io::Result<Option<File>> {
    let fd = fd.as_fd();
    if agiw_posix_sys::status_stdio::was_closed(fd)? {
        return Ok(None);
    }
    fd.try_clone_to_owned().map(File::from).map(Some)
}

struct Output {
    encoder: Encoder,
    pending: Vec<u8>,
    binary: BufWriter<File>,
}

impl Output {
    // agiw_status.py: def main(argv=None)
    fn new(file: File, encoder: Encoder) -> Self {
        let size = file.metadata().map_or(CHUNK, |m| m.blksize() as usize);
        let unbuffered = std::env::var_os("PYTHONUNBUFFERED").is_some_and(|flag| {
            !flag.is_empty()
                && flag
                    .to_str()
                    .and_then(|s| s.trim_start().parse::<i32>().ok())
                    != Some(0)
        });
        let capacity = if unbuffered {
            0
        } else if size > 1 {
            size
        } else {
            CHUNK
        };
        Self {
            encoder: encoder.for_stream(&file, false),
            pending: Vec::new(),
            binary: BufWriter::with_capacity(capacity, file),
        }
    }

    // agiw_status.py: def main(argv=None)
    fn drain(&mut self) -> io::Result<()> {
        let result = self.binary.write_all(&self.pending);
        self.pending.clear();
        result
    }

    // agiw_status.py: def main(argv=None)
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.binary.capacity() == 0 {
            return self.binary.write_all(bytes);
        }
        if self.pending.len() + bytes.len() > CHUNK {
            self.drain()?;
        }
        if bytes.len() >= CHUNK {
            return self.binary.write_all(bytes);
        }
        self.pending.extend_from_slice(bytes);
        if self.pending.len() == CHUNK {
            self.drain()?;
        }
        Ok(())
    }

    // agiw_status.py: def main(argv=None)
    fn print(&mut self, line: &PyStr) -> Result<(), String> {
        let bytes = self.encoder.encode(line)?;
        self.write(&bytes).map_err(|error| startup_error(&error))?;
        let newline = self.encoder.encode(&PyStr::from("\n"))?;
        self.write(&newline).map_err(|error| startup_error(&error))
    }

    // agiw_status.py: def main(argv=None)
    fn parser_message(&mut self, message: &str) {
        if let Ok(bytes) = self.encoder.encode(&PyStr::from(message)) {
            let _ = self.write(&bytes);
        }
    }

    // agiw_status.py: def main(argv=None)
    fn flush(&mut self) -> io::Result<()> {
        self.drain()?;
        self.binary.flush()
    }
}

// agiw_status.py: def main(argv=None)
fn execute(argv: &[PyStr], read: impl FnOnce(Option<&Path>) -> Outcome<Value>) -> io::Result<u8> {
    let mut err = stream(io::stderr())?;
    let encoder = match Encoder::from_env() {
        Ok(encoder) => encoder,
        Err(error) => {
            if let Some(err) = &mut err {
                let id = agiw_posix_sys::pthread_self();
                let width = size_of::<std::ffi::c_ulong>() * 2;
                writeln!(err, "{error}\n\nCurrent thread 0x{id:0width$x} (most recent call first):\n  <no Python frame>")?;
            }
            return Ok(1);
        }
    };
    let mut out = stream(io::stdout())?.map(|file| Output::new(file, encoder.clone()));
    let mut err = err.map(|file| (encoder.for_stream(&file, true), file));
    let report = |(diagnostic, err): &mut (Encoder, File), text: &str| {
        let bytes = diagnostic
            .encode(&PyStr::from(text))
            .map_err(io::Error::other)?;
        err.write_all(&bytes)
    };
    let mut failure = None;
    let columns = agiw_status::columns();
    let (mut code, help, message) = agiw_status::command(argv, columns.as_deref(), read, |line| {
        if let (Some(out), None) = (&mut out, &failure) {
            failure = out.print(&line).err();
        }
    });
    if !help.is_empty() {
        if let Some(out) = &mut out {
            out.parser_message(&help);
        } else if let Some(err) = &mut err {
            report(err, &help)?;
        }
    }
    if !message.is_empty() {
        if let Some(err) = &mut err {
            report(err, &message)?;
        } else if let Some(out) = &mut out {
            if let Some((usage, _)) = message.split_once("agiw_status.py: error:") {
                out.parser_message(usage);
            }
        }
    }
    if let Some(error) = failure {
        code = 1;
        if let Some(err) = &mut err {
            report(
                err,
                &format!("Traceback (most recent call last):\n{error}\n"),
            )?;
        }
    }
    if let Some(out) = &mut out {
        if let Err(error) = out.flush() {
            return match err {
                Some(mut err) => {
                    let mut text = Vec::new();
                    let code = flush_error(&error, &mut text)?;
                    report(&mut err, &String::from_utf8_lossy(&text))?;
                    Ok(code)
                }
                None => Ok(120),
            };
        }
    }
    Ok(code)
}

// agiw_status.py: def main(argv=None)
pub fn run(argv: &[PyStr], read: impl FnOnce(Option<&Path>) -> Outcome<Value>) -> ExitCode {
    ExitCode::from(execute(argv, read).unwrap_or(120))
}
