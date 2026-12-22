use crate::cli::{CliError, Inputs, Result};
use crate::doctor::{self, BindOption};
use crate::json::{PyStr, Value};
use crate::peer_link::{self, cli::LocalRuntime, storage};
use crate::py_int::PyInt;
use crate::python_str::strip;
use crate::service::{CompletedProcess, ServiceError, ServiceIo};
use crate::service_live::LiveServiceIo;
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

mod serve;
mod studio;
pub use serve::serve_with;
pub use studio::read_models;

pub const CONTROL_LIMIT: usize = (peer_link::MAX_PEERS + 1) * peer_link::MAX_STATUS_BYTES;
pub const CONTROL_DEADLINE: Duration = Duration::from_secs(20);

pub type Prompt = Box<dyn FnMut(&str) -> PeerResult<PyStr>>;
pub type ResolveService = Box<dyn Fn(&PyInt) -> PeerResult<u16>>;
pub type Bind = Box<dyn FnOnce(&str, u16, BindOption) -> io::Result<()>>;
pub type Socket = Box<dyn Fn(bool) -> io::Result<Bind>>;
type PeerResult<T> = std::result::Result<T, peer_link::Error>;

pub struct LiveInputs {
    io: LiveServiceIo,
    prompt: Prompt,
    wait_for_interrupt: Box<dyn FnMut()>,
    socket: Socket,
    resolve_service: ResolveService,
    bind_address: String,
}

impl LiveInputs {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    pub fn new(
        prompt: Prompt,
        wait_for_interrupt: Box<dyn FnMut()>,
        socket: Socket,
        resolve_service: ResolveService,
    ) -> Self {
        Self {
            io: LiveServiceIo,
            prompt,
            wait_for_interrupt,
            socket,
            resolve_service,
            bind_address: Ipv4Addr::UNSPECIFIED.to_string(),
        }
    }

    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    pub fn with_address(mut self, address: Ipv4Addr) -> Self {
        self.bind_address = address.to_string();
        self
    }
}

impl ServiceIo for LiveInputs {
    // agiw/service.py: def real_runner(argv)
    fn run(&mut self, argv: &[String]) -> std::result::Result<CompletedProcess, ServiceError> {
        self.io.run(argv)
    }

    // agiw/service.py: def _write_definition(self)
    fn write_definition(
        &mut self,
        path: &Path,
        data: &[u8],
        atomic: bool,
    ) -> std::result::Result<(), ServiceError> {
        self.io.write_definition(path, data, atomic)
    }

    // agiw/service.py: def uninstall(self)
    fn remove_definition(&mut self, path: &Path) -> std::result::Result<bool, ServiceError> {
        self.io.remove_definition(path)
    }

    // agiw/service.py: def install(self)
    fn mkdir(&mut self, path: &Path) -> std::result::Result<(), ServiceError> {
        self.io.mkdir(path)
    }

    // agiw/service.py: def _confirm_windows_running(self, task)
    fn sleep(&mut self, seconds: f64) {
        if Duration::try_from_secs_f64(seconds).is_ok() {
            self.io.sleep(seconds);
        }
    }
}

impl Inputs for LiveInputs {
    // agiw/cli.py: def cmd_status(args, out)
    fn status_sample(&self, _: &crate::cli::Context<'_>) -> Result<(String, Value)> {
        let hostname = agiw_posix_sys::peer_socket::hostname().map_err(io_cli)?;
        Ok((hostname, Value::Float(peer_link::wall_time())))
    }

    // agiw/cli.py: def control(state_dir, port, method, path, body=None)
    fn control_request(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(i32, Value)> {
        let token = storage::load_control_token(state_dir).map_err(raised)?;
        let resolved = match port.lexeme().parse::<u16>() {
            Ok(valid) => valid,
            Err(_) => (self.resolve_service)(port).map_err(raised)?,
        };
        let response = peer_link::client::control_request_loaded(
            token,
            resolved,
            method,
            path,
            body.as_ref(),
            CONTROL_LIMIT,
            CONTROL_DEADLINE,
        );
        match response {
            Ok((status, value)) => Ok((i32::from(status), value)),
            Err(error)
                if &PyInt::from_i128(resolved.into()) != port
                    && error.code == "PERMISSIONERROR" =>
            {
                Err(CliError::raised(
                    error.code,
                    format!(
                    "the process on 127.0.0.1:{port} is not your peer link; nothing was sent to it"
                ),
                ))
            }
            Err(error) => Err(raised(error)),
        }
    }

    // agiw/cli.py: def cmd_accept(args, out, read_pin)
    fn read_pin(&mut self, prompt: &str) -> Result<PyStr> {
        (self.prompt)(prompt).map_err(raised)
    }

    // agiw/cli.py: def cmd_serve(args, out)
    fn serve(&mut self, argv: &[PyStr]) -> Result<i32> {
        let home = std::env::home_dir().ok_or_else(|| {
            CliError::raised("RUNTIMEERROR", "Could not determine home directory.")
        })?;
        let defaults = peer_link::cli::Defaults {
            state_dir: storage::state_dir(&home, "darwin", None),
            host: "mac".into(),
            hostname: agiw_posix_sys::peer_socket::hostname().map_err(io_cli)?,
        };
        let failed = std::cell::Cell::new(false);
        let mut wait = || {
            if !failed.get() {
                (self.wait_for_interrupt)();
            }
        };
        let mut runtime = LocalRuntime {
            get: std::sync::Arc::new(studio::fetch_lmstudio),
            prompt: &mut |text| {
                (self.prompt)(text)?
                    .into_string()
                    .map_err(|code| peer_link::Error::new(code, "invalid Unicode input"))
            },
            wait_for_interrupt: &mut wait,
            resolve: &mut peer_link::resolve_ipv4,
        };
        serve_with(
            argv,
            &defaults,
            std::env::var("COLUMNS").ok().as_deref(),
            &mut runtime,
            &mut io::stdout(),
            &mut io::stderr(),
            &failed,
        )
    }

    // peer_link.py: def restore_identity(state_dir)
    fn restore_identity(&mut self, state_dir: &Path) -> Result<String> {
        storage::restore_identity(state_dir).map_err(raised)
    }

    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    fn probe(&self, port: &PyInt, proto: &str) -> Result<String> {
        let bind = (self.socket)(proto == "tcp").map_err(io_cli)?;
        let port = port.lexeme().parse::<i64>().map_err(|_| {
            CliError::raised("OVERFLOWERROR", "Python int too large to convert to C long")
        })?;
        let number = u16::try_from(port).map_err(|_| {
            let message = if port > i64::from(i32::MAX) {
                "signed integer is greater than maximum"
            } else if port < i64::from(i32::MIN) {
                "signed integer is less than minimum"
            } else {
                "bind(): port must be 0-65535."
            };
            CliError::raised("OVERFLOWERROR", message)
        })?;
        Ok(doctor::probe_port(
            port,
            proto,
            &self.bind_address,
            false,
            |addr, _, _, option| bind(addr, number, option),
        )
        .to_owned())
    }

    // peer_link.py: def _only_me(path, is_dir)
    fn acl(&self, path: &Path, directory: bool) -> std::result::Result<(), &'static str> {
        storage::only_me(path, directory).map_err(|error| crate::cli::class(error.code))
    }

    // agiw/cli.py: def _link_or_reparse(path, info)
    fn is_reparse(&self, _path: &Path, _info: &std::fs::Metadata) -> bool {
        false
    }

    // agiw/cli.py: def _purge_token(state_dir)
    fn unseal_private(&self, path: &Path, _purpose: &str) -> Result<String> {
        storage::read_private(path, true)
            .map(|text| strip(&text).to_owned())
            .map_err(raised)
    }

    // agiw/cli.py: def _cmd_uninstall(args, out, manager, probe=None)
    fn revoke_all(&mut self) -> Result<()> {
        Ok(())
    }
}

// agiw/cli.py: def control(state_dir, port, method, path, body=None)
fn raised(error: peer_link::Error) -> CliError {
    CliError::raised(error.code, error.message)
}

// agiw/cli.py: def cmd_serve(args, out)
pub(crate) fn io_cli(error: io::Error) -> CliError {
    let (code, message) = crate::mem_guard_common::io_error_parts(&error, None);
    CliError::raised(code, message)
}
