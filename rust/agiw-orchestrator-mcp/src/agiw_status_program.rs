use crate::agiw_monitor::startup_error;
use crate::agiw_program::flush_error;
use crate::agiw_status;
use crate::json::{PyStr, Value};
use crate::python_str::fsencode_with_message;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::ExitCode;

const CHUNK: usize = 8192;

// agiw_status.py: def main(argv=None)
fn stream(fd: impl AsFd) -> io::Result<Option<File>> {
    let mut file = match fd.as_fd().try_clone_to_owned() {
        Ok(fd) => File::from(fd),
        Err(error) if error.raw_os_error() == Some(9) => return Ok(None),
        Err(error) => return Err(error),
    };
    let info = file.metadata()?;
    if info.file_type().is_char_device()
        && fs::metadata("/dev/null").is_ok_and(|null| null.rdev() == info.rdev())
        && matches!(file.read(&mut [0]), Ok(0))
        && file.write(&[]).is_ok()
    {
        return Ok(None);
    }
    Ok(Some(file))
}

struct Output {
    pending: Vec<u8>,
    binary: BufWriter<File>,
}

impl Output {
    // agiw_status.py: def main(argv=None)
    fn new(file: File) -> Self {
        let size = file.metadata().map_or(CHUNK, |m| m.blksize() as usize);
        Self {
            pending: Vec::new(),
            binary: BufWriter::with_capacity(if size > 1 { size } else { CHUNK }, file),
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
        let bytes = fsencode_with_message(line)
            .map_err(|(_, message)| format!("UnicodeEncodeError: {message}"))?;
        self.write(bytes.as_encoded_bytes())
            .and_then(|()| self.write(b"\n"))
            .map_err(|error| startup_error(&error))
    }

    // agiw_status.py: def main(argv=None)
    fn flush(&mut self) -> io::Result<()> {
        self.drain()?;
        self.binary.flush()
    }
}

// agiw_status.py: def main(argv=None)
fn execute(argv: &[PyStr], read: impl FnOnce(Option<&Path>) -> Value) -> io::Result<u8> {
    let mut out = stream(io::stdout())?.map(Output::new);
    let mut err = stream(io::stderr())?;
    let mut failure = None;
    let columns = std::env::var("COLUMNS").ok();
    let (mut code, help, message) = agiw_status::command(argv, columns.as_deref(), read, |line| {
        if let (Some(out), None) = (&mut out, &failure) {
            failure = out.print(&line).err();
        }
    });
    if !help.is_empty() {
        if let Some(out) = &mut out {
            out.write(help.as_bytes())?;
        } else if let Some(err) = &mut err {
            err.write_all(help.as_bytes())?;
        }
    }
    if !message.is_empty() {
        if let Some(err) = &mut err {
            err.write_all(message.as_bytes())?;
        } else if let Some(out) = &mut out {
            if let Some((usage, _)) = message.split_once("agiw_status.py: error:") {
                out.write(usage.as_bytes())?;
            }
        }
    }
    if let Some(error) = failure {
        code = 1;
        if let Some(err) = &mut err {
            writeln!(err, "Traceback (most recent call last):\n{error}")?;
        }
    }
    if let Some(out) = &mut out {
        if let Err(error) = out.flush() {
            return match err {
                Some(mut err) => flush_error(&error, &mut err),
                None => Ok(120),
            };
        }
    }
    Ok(code)
}

// agiw_status.py: def main(argv=None)
pub fn run(argv: &[PyStr], read: impl FnOnce(Option<&Path>) -> Value) -> ExitCode {
    ExitCode::from(execute(argv, read).unwrap_or(120))
}
