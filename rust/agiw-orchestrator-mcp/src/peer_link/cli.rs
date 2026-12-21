use super::{detect_host_kind, storage, Error, BEACON_PORT, HOST_KINDS, STATUS_PORT};
use crate::argparse::{
    terminal_columns, ArgumentParser, Help, Kind, Namespace, Parsed, Type, Value as Arg,
};
use crate::inference_stats::type_name;
use crate::json::{PyStr, Value};
use crate::mem_guard_common::py_unicode;
use crate::posix_path::pure;
use crate::py_int::PyInt;
use crate::python_str::{repr, strip};
use std::fmt::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE: &str = "http://127.0.0.1:1234";
const DESCRIPTION: &str = "AGIW peer link: discover AGIW machines on the LAN, pair them with a 6-digit PIN, auto-connect.";

pub struct Defaults {
    pub state_dir: PathBuf,
    pub host: String,
    pub hostname: String,
}

impl Defaults {
    // peer_link.py: def _build_parser()
    pub fn new(hostname: &str) -> Self {
        Self {
            state_dir: storage::default_state_dir(),
            host: detect_host_kind(None, None).into(),
            hostname: hostname.into(),
        }
    }
}

pub enum Provider {
    File(PathBuf),
    LmStudio(String),
    Linux,
}

pub struct RunArgs {
    pub state_dir: PathBuf,
    pub host: String,
    pub name: String,
    pub provider: Provider,
    pub status_port: PyInt,
    pub beacon_port: PyInt,
}

pub trait Runtime {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &RunArgs,
        started: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> Result<(), Error>;

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), Error>;

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, prompt: &str) -> Result<String, Error>;
}

type Output = (u8, PyStr, PyStr);

// peer_link.py: def _control(state_dir, port, method, path, body=None)
pub fn control(
    runtime: &mut impl Runtime,
    state_dir: &Path,
    port: &PyInt,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, Error> {
    let (status, doc) = runtime.control(state_dir, port, method, path, body)?;
    if status != 200 {
        let message = doc.get("error").filter(|v| v.truthy()).map_or_else(
            || format!("peer link answered {status}").into(),
            |v| py_unicode(Some(v)),
        );
        return Err(Error::new("SYSTEMEXIT", message));
    }
    Ok(doc)
}

// peer_link.py: def _build_parser()
fn port_option(parser: &mut ArgumentParser, name: &str, port: u16) {
    let action = parser.add_argument(&[name], Kind::Store);
    action.type_func = Type::Int;
    action.default = Some(Arg::Int(PyInt::from_i128(i128::from(port))));
}

// peer_link.py: def _build_parser()
fn build_parser(defaults: &Defaults) -> ArgumentParser {
    let mut parser = ArgumentParser::new("peer_link", Some(DESCRIPTION));
    parser.add_argument(&["--state-dir"], Kind::Store).default = Some(Arg::Str(
        crate::python_str::fsdecode(defaults.state_dir.as_os_str()),
    ));
    port_option(&mut parser, "--status-port", STATUS_PORT);
    parser.add_subparsers("command", true);
    let run = parser.add_parser(
        "run",
        Some("announce this machine and auto-connect to paired machines"),
    );
    let host = run.add_argument(&["--host"], Kind::Store);
    host.choices = Some(HOST_KINDS.into_iter().map(str::to_owned).collect());
    host.default = Some(Arg::Str((&defaults.host).into()));
    run.add_argument(&["--name"], Kind::Store).default = Some(Arg::Str(
        defaults
            .hostname
            .split('.')
            .next()
            .expect("hostname")
            .into(),
    ));
    let file = run.add_argument(&["--status-file"], Kind::Store);
    file.help = Help::Text("schema-1 status JSON kept fresh by the local monitor".into());
    file.exclusive_group = Some("source");
    let studio = run.add_argument(&["--lmstudio"], Kind::Store);
    studio.help = Help::Text(format!(
        "local LM Studio base URL, e.g. {BASE} (Mac default)"
    ));
    studio.exclusive_group = Some("source");
    port_option(run, "--beacon-port", BEACON_PORT);
    parser.add_parser("peers", Some("list discovered and paired machines"));
    let invite = parser.add_parser(
        "invite",
        Some("pair with a discovered machine: shows a 6-digit PIN here"),
    );
    invite.add_argument(&["peer"], Kind::Store).help =
        Help::Text("its name or uuid, as listed by `peers`".into());
    let accept = parser.add_parser("accept", Some("type the PIN another machine is showing"));
    let peer = accept.add_argument(&["peer"], Kind::Store);
    peer.required = false;
    peer.default = Some(Arg::Str("".into()));
    peer.help = Help::Text("needed only when several invites wait".into());
    parser
        .add_parser("unpair", Some("forget a paired machine"))
        .add_argument(&["peer"], Kind::Store);
    parser
}

// peer_link.py: def _build_parser()
fn error(parser: &ArgumentParser, columns: i128, message: &str) -> Parsed {
    Parsed::Exit {
        code: 2,
        stdout: String::new(),
        stderr: format!(
            "{}{}: error: {message}\n",
            parser.format_usage(columns),
            parser.prog
        ),
    }
}

// peer_link.py: def _cmd_run(args, parser)
fn cmd_run(
    args: &Namespace,
    parser: &ArgumentParser,
    columns: Option<&str>,
    state_dir: PathBuf,
    runtime: &mut impl Runtime,
) -> Result<Output, Error> {
    let host = args["host"].as_str().expect("host");
    let lm = args["lmstudio"].as_str().filter(|v| !v.is_empty());
    let provider = if let Some(path) = args["status_file"].as_str() {
        Provider::File(pure(path).into())
    } else if lm.is_some() || host == "mac" {
        Provider::LmStudio(lm.unwrap_or(BASE).to_owned())
    } else if host == "linux" {
        Provider::Linux
    } else {
        let message=format!("--status-file is required on {host}: serve the observer's own status, not whatever LM Studio happens to list");
        let Parsed::Exit {
            code,
            stdout,
            stderr,
        } = error(parser, terminal_columns(columns), &message)
        else {
            unreachable!()
        };
        return Ok((code, stdout.into(), stderr.into()));
    };
    let mut stdout = String::new();
    let run = RunArgs {
        state_dir,
        host: host.to_owned(),
        name: args["name"].as_str().expect("name").to_owned(),
        provider,
        status_port: args["status_port"].as_int().clone(),
        beacon_port: args["beacon_port"].as_int().clone(),
    };
    runtime.run(&run, &mut |name, node, tcp, udp, paired| {
        writeln!(
            stdout,
            "agiw peer link: {name} {node} ({host}); tcp/{tcp} udp/{udp}; {paired} paired"
        )
        .expect("string");
    })?;
    Ok((0, stdout.into(), PyStr::new()))
}

// peer_link.py: def _cmd_peers(args)
fn field<'a>(doc: &'a Value, name: &str) -> Result<&'a Value, Error> {
    match doc {
        Value::Object(_) => doc
            .get(name)
            .ok_or_else(|| Error::new("KEYERROR", repr(name))),
        Value::Array(_) => Err(Error::new(
            "TYPEERROR",
            "list indices must be integers or slices, not str",
        )),
        Value::String(_) => Err(Error::new(
            "TYPEERROR",
            "string indices must be integers, not 'str'",
        )),
        _ => Err(Error::new(
            "TYPEERROR",
            format!("'{}' object is not subscriptable", type_name(doc)),
        )),
    }
}

// peer_link.py: def _cmd_peers(args)
fn cmd_peers(doc: &Value) -> Result<PyStr, Error> {
    let rows = field(doc, "peers")?;
    let Value::Array(rows) = rows else {
        return Err(Error::new(
            "TYPEERROR",
            format!("'{}' object is not iterable", type_name(rows)),
        ));
    };
    if rows.is_empty() {
        return Ok("no AGIW machines seen yet\n".into());
    }
    let mut stdout = PyStr::new();
    for row in rows {
        let extra = if field(row, "inviteWaiting")?.truthy() {
            " (invite waiting: run `accept`)"
        } else {
            ""
        };
        let display = |key: &str| -> Result<PyStr, Error> {
            let v = field(row, key)?;
            Ok(if v.truthy() {
                py_unicode(Some(v))
            } else {
                "?".into()
            })
        };
        let state = py_unicode(Some(field(row, "state")?));
        let name = display("name")?;
        let host = display("host")?;
        let node = py_unicode(Some(field(row, "node")?));
        for (value, width) in [(state, 10usize), (name, 24), (host, 8)] {
            stdout.append(&value);
            stdout.push_str(&" ".repeat(width.saturating_sub(value.len()) + 1));
        }
        stdout.append(&node);
        stdout.push_str(extra);
        stdout.push('\n');
    }
    Ok(stdout)
}

// peer_link.py: def _cmd_invite(args)
fn cmd_invite(doc: &Value) -> Result<PyStr, Error> {
    Ok(PyStr::from("PIN ")
        + &py_unicode(Some(field(doc, "pin")?))
        + "  -  "
        + &py_unicode(Some(field(doc, "say")?))
        + "\n")
}

// peer_link.py: def _cmd_accept(args)
fn cmd_accept(doc: &Value) -> Result<PyStr, Error> {
    Ok(PyStr::from("paired with ") + &py_unicode(Some(field(doc, "peer")?)) + "\n")
}

// peer_link.py: def _cmd_unpair(args)
fn cmd_unpair(doc: &Value) -> Result<PyStr, Error> {
    let (prefix, peer) = if let Some(cancelled) = doc.get("cancelled") {
        ("cancelled the pending pairing with ", cancelled)
    } else {
        ("unpaired ", field(doc, "unpaired")?)
    };
    Ok(PyStr::from(prefix) + &py_unicode(Some(peer)) + "\n")
}

// peer_link.py: def main(argv=None)
pub fn main(
    argv: &[String],
    columns: Option<&str>,
    defaults: &Defaults,
    runtime: &mut impl Runtime,
) -> Result<Output, Error> {
    let parser = build_parser(defaults);
    let args = match parser.parse_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return Ok((code, stdout.into(), stderr.into())),
        Parsed::Namespace(args) => args,
    };
    let path = crate::posix_path::pure_text(args["state_dir"].as_pystr().expect("state dir"));
    let state_dir = PathBuf::from(
        crate::python_str::fsencode_with_message(&path)
            .map_err(|(code, message)| Error::new(code, message))?,
    );
    let command = args["command"].as_str().expect("command");
    if command == "run" {
        return cmd_run(&args, &parser, columns, state_dir, runtime);
    }
    let body = if command == "peers" {
        None
    } else {
        let mut object = Value::object(vec![(
            "peer",
            Value::string(args["peer"].as_str().expect("peer")),
        )]);
        if command == "accept" {
            let pin = runtime.getpass("PIN shown on the other machine: ")?;
            object.set("pin", Value::string(strip(&pin)));
        }
        Some(object)
    };
    let method = if command == "peers" { "GET" } else { "POST" };
    let response = control(
        runtime,
        &state_dir,
        args["status_port"].as_int(),
        method,
        &format!("/control/{command}"),
        body.as_ref(),
    );
    let doc = match response {
        Err(e) if e.code == "SYSTEMEXIT" => return Ok((1, PyStr::new(), e.message + "\n")),
        result => result?,
    };
    let stdout = match command {
        "peers" => cmd_peers(&doc)?,
        "invite" => cmd_invite(&doc)?,
        "accept" => cmd_accept(&doc)?,
        "unpair" => cmd_unpair(&doc)?,
        _ => unreachable!(),
    };
    Ok((0, stdout, PyStr::new()))
}

pub type StatusGet = Arc<dyn Fn(&str, Duration, usize) -> Result<Vec<u8>, Error> + Send + Sync>;

pub struct LocalRuntime<'a> {
    pub get: StatusGet,
    pub prompt: &'a mut dyn FnMut(&str) -> Result<String, Error>,
    pub wait_for_interrupt: &'a mut dyn FnMut(),
    pub resolve: &'a mut dyn FnMut(&str) -> std::io::Result<Vec<Ipv4Addr>>,
}

#[cfg(test)]
#[path = "../../tests/r6_peer/mod.rs"]
pub mod r6_peer;

// peer_link.py: def _build_parser()
fn hostname() -> Result<String, Error> {
    agiw_posix_sys::peer_socket::hostname().map_err(|e| {
        if e.raw_os_error().is_none() {
            return Error::new("OSERROR", e.to_string());
        }
        let os = crate::mem_guard_common::os_error(&e, None, None);
        Error::new(os.code(), os.text())
    })
}

// peer_link.py: def _cmd_run(args, parser)
fn now() -> f64 {
    unix_seconds(SystemTime::now())
}

// peer_link.py: def _cmd_run(args, parser)
pub fn unix_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
}

// peer_link.py: def _cmd_run(args, parser)
fn port_number(value: &PyInt) -> Result<u16, Error> {
    value
        .lexeme()
        .parse()
        .map_err(|_| Error::new("OVERFLOWERROR", "bind(): port must be 0-65535."))
}

impl RunArgs {
    // peer_link.py: def _cmd_run(args, parser)
    pub fn prepare_with<T>(
        &self,
        options: super::Options,
        bind_status: impl FnOnce(&str, u16) -> std::io::Result<T>,
    ) -> Result<super::PeerLink, Error> {
        let mut link = super::PeerLink::initialize(options)?;
        link.options.status_port = port_number(&self.status_port)?;
        link.options.beacon_port = match port_number(&self.beacon_port) {
            Ok(port) => port,
            Err(error) => {
                let options = &link.options;
                let _listener = bind_status(&options.bind, options.status_port).map_err(|e| {
                    let (code, message) = crate::mem_guard_common::io_error_parts(&e, None);
                    Error::new(code, message)
                })?;
                return Err(Error::new(
                    crate::cli::exception_name(error.code),
                    error.message,
                ));
            }
        };
        Ok(link)
    }
}

impl LocalRuntime<'_> {
    // peer_link.py: def main(argv=None)
    pub fn execute(&mut self, argv: &[String], columns: Option<&str>) -> Result<Output, Error> {
        let defaults = Defaults::new(&hostname()?);
        main(argv, columns, &defaults, self)
    }

    // peer_link.py: def _cmd_run(args, parser)
    fn provider(&self, args: &RunArgs) -> Result<super::StatusProvider, Error> {
        self.provider_with(args, hostname, now, || {
            std::env::var_os("XDG_STATE_HOME").map(PathBuf::from)
        })
    }

    // peer_link.py: def _cmd_run(args, parser)
    fn provider_with(
        &self,
        args: &RunArgs,
        hostname: fn() -> Result<String, Error>,
        now: fn() -> f64,
        state: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<super::StatusProvider, Error> {
        Ok(match &args.provider {
            Provider::File(path) => {
                let path = path.clone();
                Arc::new(move || super::file_status(&path, 30.0, now()))
            }
            Provider::Linux => {
                let path = storage::linux_state_dir(state(), std::env::home_dir)?
                    .join("linux-status.json");
                Arc::new(move || super::linux_status_with(&path, hostname, now))
            }
            Provider::LmStudio(base) => {
                let get = self.get.clone();
                let base = base.clone();
                let host = args.host.clone();
                Arc::new(move || {
                    super::lmstudio_status_with(&host, hostname, now, |path| {
                        get(
                            &format!("{base}{path}"),
                            Duration::from_secs(2),
                            super::MAX_STATUS_BYTES + 1,
                        )
                    })
                })
            }
        })
    }

    // peer_link.py: def _cmd_run(args, parser)
    pub(super) fn prepare(
        &mut self,
        args: &RunArgs,
        hostname: impl FnOnce() -> Result<String, Error>,
    ) -> Result<super::PeerLink, Error> {
        let mut options = super::Options::new(
            args.state_dir.clone(),
            &args.host,
            &args.name,
            self.provider(args)?,
        );
        let addresses = match hostname() {
            Ok(host) => (self.resolve)(&host).unwrap_or_default(),
            Err(error) if error.os_error => Vec::new(),
            Err(error) => return Err(error),
        };
        options.broadcast = super::directed_broadcasts(addresses);
        let path = args.state_dir.join("peers.json");
        options.on_change = Some(Arc::new(move |doc| storage::write_snapshot(&path, doc)));
        args.prepare_with(options, crate::http::bind)
    }
}

impl Runtime for LocalRuntime<'_> {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &RunArgs,
        started: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> Result<(), Error> {
        let running = self.prepare(args, hostname)?.start()?;
        let link = &running.link;
        started(
            link.options.name.as_str().expect("UTF-8 command-line name"),
            &link.node,
            link.options.status_port,
            link.options.beacon_port,
            link.try_trusted()?.len(),
        );
        (self.wait_for_interrupt)();
        drop(running);
        Ok(())
    }

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), Error> {
        super::client::control_request(
            state_dir,
            port_number(port)?,
            method,
            path,
            body,
            (super::MAX_PEERS + 1) * super::MAX_STATUS_BYTES,
            Duration::from_secs(20),
        )
    }

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, prompt: &str) -> Result<String, Error> {
        (self.prompt)(prompt)
    }
}
