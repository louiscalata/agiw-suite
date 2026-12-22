use super::{io_cli, raised, CliError, PeerResult, PyStr, Result, Value};
use crate::peer_link::cli::{self, Defaults, RunArgs, Runtime};
use crate::py_int::PyInt;
use crate::python_str::fsencode_with_message;
use std::cell::Cell;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

struct Streaming<'a, R, W> {
    runtime: &'a mut R,
    stdout: &'a mut W,
    failed: &'a Cell<bool>,
}

impl<R: Runtime, W: Write> Runtime for Streaming<'_, R, W> {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &RunArgs,
        _started: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> PeerResult<()> {
        let mut written = Ok(());
        self.runtime
            .run(args, &mut |name, node, tcp, udp, paired| {
                written = writeln!(
                    self.stdout,
                    "agiw peer link: {name} {node} ({}); tcp/{tcp} udp/{udp}; {paired} paired",
                    args.host
                )
                .and_then(|()| self.stdout.flush());
                self.failed.set(written.is_err());
            })?;
        written.map_err(|error| {
            let error = io_cli(error);
            crate::peer_link::Error::new(error.code, error.message)
        })
    }

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> PeerResult<(u16, Value)> {
        self.runtime.control(state_dir, port, method, path, body)
    }

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, prompt: &str) -> PeerResult<String> {
        self.runtime.getpass(prompt)
    }
}

// agiw/cli.py: def cmd_serve(args, out)
pub fn serve_with(
    argv: &[PyStr],
    defaults: &Defaults,
    columns: Option<&str>,
    runtime: &mut impl Runtime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    failed: &Cell<bool>,
) -> Result<i32> {
    let path_defaults;
    let (argv, defaults) = match argv {
        [flag, path, rest @ ..] if flag == "--state-dir" && path.as_str().is_none() => {
            let state_dir = fsencode_with_message(path)
                .map_err(|(code, message)| CliError::raised(code, message))?;
            path_defaults = Defaults {
                state_dir: state_dir.into(),
                host: defaults.host.clone(),
                hostname: defaults.hostname.clone(),
            };
            (rest, &path_defaults)
        }
        _ => (argv, defaults),
    };
    let args = argv
        .iter()
        .map(|arg| {
            arg.as_str().map(str::to_owned).ok_or_else(|| {
                CliError::raised("UNICODEDECODEERROR", "command argument is not Unicode")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut streaming = Streaming {
        runtime,
        stdout,
        failed,
    };
    let (code, out, err) = cli::main(&args, columns, defaults, &mut streaming).map_err(raised)?;
    write_output(&out, stdout)?;
    write_output(&err, stderr)?;
    Ok(i32::from(code))
}

// peer_link.py: def main(argv=None)
fn write_output(text: &PyStr, stream: &mut impl Write) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let bytes =
        fsencode_with_message(text).map_err(|(code, message)| CliError::raised(code, message))?;
    stream
        .write_all(bytes.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(io_cli)
}
