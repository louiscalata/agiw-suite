use crate::argparse::Parsed;
use crate::cli::{self, Args, CliError, Context, EXIT_FAILED};
use crate::cli_live::{Bind, LiveInputs};
use crate::doctor::BindOption;
use crate::json::{PyStr, Value};
use crate::peer_link::{self, Error};
use crate::python_str::{fs_text, fsdecode, int_from_str};
use crate::redact::redact_text;
use agiw_posix_sys::{gap_getpass, interrupted};
use std::cell::Cell;
use std::env;
use std::io::{self, BufRead, BufWriter, IsTerminal, Write};
use std::net::SocketAddrV4;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

#[cfg(test)]
#[path = "../tests/r6_terminal/mod.rs"]
pub mod r6_terminal;

type BindV4 = Box<dyn FnOnce(SocketAddrV4) -> io::Result<()>>;
pub type TcpProbe = Box<dyn Fn() -> io::Result<BindV4>>;

// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
pub fn socket(tcp: bool, open: &TcpProbe) -> io::Result<Bind> {
    socket_with(tcp, open, agiw_posix_sys::gap_tcp_probe::udp_probe_socket)
}

// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
fn socket_with(
    tcp: bool,
    open: &TcpProbe,
    udp: impl FnOnce() -> io::Result<BindV4>,
) -> io::Result<Bind> {
    let (bind, expected) = if tcp {
        (open()?, BindOption::Reuse)
    } else {
        (udp()?, BindOption::Default)
    };
    Ok(Box::new(move |address, port, option| {
        let ip = address.parse().map_err(|_| io::ErrorKind::InvalidInput)?;
        let addr = SocketAddrV4::new(ip, port);
        if option != expected {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        bind(addr)
    }))
}

// CPython 3.13, Lib/socket.py: def getaddrinfo(host, port, family=0, type=0, proto=0, flags=0)
fn resolve_service(port: &crate::py_int::PyInt) -> Result<u16, Error> {
    port.lexeme().parse().map_err(|_| {
        Error::new(
            "GAIERROR",
            "[Errno 8] nodename nor servname provided, or not known",
        )
    })
}

// CPython 3.13, Lib/getpass.py: def fallback_getpass(prompt="Password: ", stream=None)
fn fallback(
    prompt: &str,
    mut input: impl BufRead,
    mut err: impl Write,
    ready: impl Fn() -> io::Result<bool>,
) -> io::Result<PyStr> {
    writeln!(err, "GetPassWarning: Can not control echo on the terminal.")?;
    write!(err, "Warning: Password input may be echoed.\n{prompt}")?;
    err.flush()?;
    let mut line = Vec::new();
    loop {
        if interrupted() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !ready()? {
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|b| *b == b'\n');
        let count = newline.map_or(chunk.len(), |n| n + 1);
        line.extend_from_slice(&chunk[..count]);
        input.consume(count);
        if newline.is_some() {
            break;
        }
    }
    if line.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    writeln!(err)?;
    Ok(fsdecode(std::os::unix::ffi::OsStrExt::from_bytes(&line)))
}

// agiw/cli.py: def cmd_accept(args, out, read_pin)
fn prompt(text: &str) -> Result<PyStr, Error> {
    const ENOTTY: i32 = 25;
    match gap_getpass::getpass_checked(text) {
        Err(gap_getpass::PasswordError::Io(e))
            if e.raw_os_error() == Some(ENOTTY) && !io::stdin().is_terminal() =>
        {
            fallback(text, io::stdin().lock(), io::stderr().lock(), || {
                agiw_posix_sys::pipe_ready(&io::stdin())
            })
            .map_err(Into::into)
        }
        result => result.map(PyStr::from),
    }
    .map_err(prompt_error)
}

// agiw/cli.py: def cmd_accept(args, out, read_pin)
fn prompt_error(error: gap_getpass::PasswordError) -> Error {
    use gap_getpass::PasswordError;
    match error {
        PasswordError::Decode(error) => {
            let message = crate::python_str::utf8_decode(error.as_bytes())
                .err()
                .unwrap_or_default();
            Error::new("UNICODEDECODEERROR", message)
        }
        PasswordError::Restore(error) => {
            let message = match error.raw_os_error() {
                Some(errno) => format!(
                    "({errno}, {})",
                    crate::python_str::repr(&agiw_posix_sys::strerror(errno))
                ),
                None => error.to_string(),
            };
            Error::new("termios.error", message)
        }
        PasswordError::Io(e) if gap_getpass::is_keyboard_interrupt(&e) || interrupted() => {
            Error::new("KEYBOARDINTERRUPT", "")
        }
        PasswordError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            Error::new("EOFERROR", "")
        }
        PasswordError::Io(e) => {
            let (code, message) = crate::mem_guard_common::io_error_parts(&e, None);
            Error::new(code, message)
        }
    }
}

// peer_link.py: def _cmd_run(args, parser)
fn wait_for_interrupt(stopped: &Cell<bool>) {
    if interrupted() {
        return;
    }
    while !interrupted() {
        std::thread::sleep(Duration::from_millis(25));
    }
    stopped.set(true);
}

// agiw/doctor.py: def run(state_dir, tcp, udp, *, kind, probe, service_installed, write, home, version)
fn version(python: &str) -> cli::Result<Vec<i64>> {
    let failure = || CliError::new("could not determine the Python version", EXIT_FAILED);
    let crate::process::Output::Exited {
        code: Some(0),
        stdout,
        ..
    } = crate::process::run_interruptible(
        &[python, "-I", "-S", "--version"],
        Duration::from_secs(3),
        None,
    )
    else {
        return Err(failure());
    };
    stdout
        .trim()
        .strip_prefix("Python ")
        .ok_or_else(failure)?
        .split('.')
        .take(3)
        .map(|n| n.parse().map_err(|_| failure()))
        .collect()
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn execute(
    values: crate::argparse::Namespace,
    columns: Option<&str>,
    out: &mut impl Write,
    inputs: &mut LiveInputs,
) -> cli::Result<i32> {
    let detected = peer_link::detect_host_kind(None, None);
    let state_needs_home = matches!(values.get("state_dir"), Some(crate::argparse::Value::None))
        && !(cfg!(target_os = "linux")
            && env::var_os("XDG_STATE_HOME")
                .is_some_and(|p| std::path::Path::new(&p).is_absolute()));
    let home = env::home_dir()
        .filter(|path| !state_needs_home || !path.as_os_str().as_encoded_bytes().starts_with(b"~"))
        .ok_or_else(|| CliError::raised("RUNTIMEERROR", "Could not determine home directory."))?;
    let command = values
        .get("command")
        .and_then(crate::argparse::Value::as_str);
    let mut python = String::new();
    let mut version_info = Vec::new();
    if detected == "mac"
        && (command == Some("doctor")
            || values
                .get("action")
                .and_then(crate::argparse::Value::as_str)
                == Some("install"))
    {
        python = crate::service_python::resolve(
            &home,
            env::current_exe().ok().as_deref(),
            env::var("PATH").ok().as_deref(),
        )?;
        if command == Some("doctor") {
            version_info = version(&python)?;
        }
    }
    let context = Context {
        kind: "",
        detected,
        hostname: "",
        platform: if cfg!(target_os = "macos") {
            "darwin"
        } else {
            env::consts::OS
        },
        version: &version_info,
        home: &home,
        python: &python,
        env: Default::default(),
        now: Value::Null,
        columns,
    };
    cli::dispatch(&Args::new(values, &context), &context, out, inputs)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn diagnostic(e: CliError, stderr: &mut impl Write) -> io::Result<i32> {
    let message = match e.code {
        "KEYBOARDINTERRUPT" => return Ok(130),
        "CLIERROR" | "CONTROLUNREACHABLE" | "SERVICEERROR" => e.message,
        code if crate::service::os_error_class(code).is_some() || code == "LOOSESECRET" => {
            PyStr::from(cli::class(code)) + ": " + &e.message
        }
        code => {
            let name = match code {
                "IDENTITYDAMAGED" => "peer_link.IdentityDamaged",
                "JSONDECODEERROR" => "json.decoder.JSONDecodeError",
                "ERROR" => "_csv.Error",
                _ => cli::exception_name(code),
            };
            if e.message.is_empty() {
                writeln!(stderr, "{name}")?;
            } else {
                writeln!(stderr, "{name}: {}", fs_text(&e.message, None))?;
            }
            return Ok(EXIT_FAILED);
        }
    };
    let redacted = match redact_text(&message, None) {
        Ok(text) => text,
        Err((code, detail)) => {
            let prefix = match e.code {
                "CLIERROR" => "agiw.cli.CliError: ",
                "CONTROLUNREACHABLE" => "agiw.cli.ControlUnreachable: ",
                "SERVICEERROR" => "agiw.service.ServiceError: ",
                "LOOSESECRET" => "peer_link.",
                _ => "",
            };
            writeln!(stderr, "{prefix}{}\n", fs_text(&message, None))?;
            writeln!(
                stderr,
                "During handling of the above exception, another exception occurred:\n"
            )?;
            writeln!(stderr, "{}: {detail}", cli::exception_name(code))?;
            return Ok(EXIT_FAILED);
        }
    };
    writeln!(stderr, "agiw: {}", fs_text(&redacted, None))?;
    Ok(e.exit)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn run(open: TcpProbe, stderr: &mut impl Write) -> io::Result<i32> {
    let argv = env::args_os()
        .skip(1)
        .map(|s| fsdecode(&s))
        .collect::<Vec<_>>();
    let columns = env::var("COLUMNS")
        .ok()
        .filter(|s| int_from_str(s).is_some_and(|n| n > 0))
        .or_else(|| agiw_posix_sys::terminal_columns(&io::stdout()).map(|n| n.to_string()));
    let mut out = BufWriter::new(io::stdout());
    let stopped = Rc::new(Cell::new(false));
    let mut serve_pipe = false;
    let code = match cli::build_parser().parse_py_args(&argv, columns.as_deref()) {
        Parsed::Exit {
            code,
            stdout,
            stderr: text,
        } => {
            out.write_all(stdout.as_bytes())?;
            stderr.write_all(text.as_bytes())?;
            i32::from(code)
        }
        Parsed::Namespace(values) => {
            let flag = Rc::clone(&stopped);
            let mut inputs = LiveInputs::new(
                Box::new(prompt),
                Box::new(move || wait_for_interrupt(&flag)),
                Box::new(move |tcp| socket(tcp, &open)),
                Box::new(resolve_service),
            );
            let serving = values
                .get("command")
                .and_then(crate::argparse::Value::as_str)
                == Some("serve");
            let result = execute(values, columns.as_deref(), &mut out, &mut inputs);
            if interrupted() && !stopped.get() {
                return Ok(130);
            }
            match result {
                Ok(code) => code,
                Err(e) => {
                    serve_pipe = serving && e.code == "BROKENPIPEERROR";
                    diagnostic(e, stderr)?
                }
            }
        }
    };
    let flush = if serve_pipe {
        Err(io::Error::from_raw_os_error(32))
    } else {
        out.flush()
    };
    if let Err(error) = flush {
        return flush_error(&error, stderr).map(i32::from);
    }
    Ok(code)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub(crate) fn flush_error(error: &io::Error, stderr: &mut dyn Write) -> io::Result<u8> {
    let (code, text) = crate::mem_guard_common::io_error_parts(error, None);
    let class = cli::class(code);
    writeln!(
        stderr,
        "Exception ignored on flushing sys.stdout:\n{class}: {text}"
    )?;
    Ok(120)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn main(open: TcpProbe) -> ExitCode {
    agiw_posix_sys::record_sigint();
    let mut stderr = io::stderr();
    let code = run(open, &mut stderr)
        .or_else(|error| diagnostic(crate::cli_live::io_cli(error), &mut stderr))
        .unwrap_or(EXIT_FAILED);
    match u8::try_from(code) {
        Ok(code) => ExitCode::from(code),
        Err(_) => crate::tool_programs::failure(&format!("agiw: invalid exit code {code}")),
    }
}

#[cfg(test)]
#[path = "../tests/agiw_program/faults.rs"]
mod faults;
