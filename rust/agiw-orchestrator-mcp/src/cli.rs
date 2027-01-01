mod parser;
mod purge;

pub use parser::build_parser;
pub use purge::{cmd_uninstall, peer_link_answers, purge_plan, purge_token, PurgePlan};

use crate::argparse::{Namespace, Parsed, Value as Arg};
use crate::contract::{self, status_document, PROTOCOL};
use crate::doctor;
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{number, py_str, py_unicode};
use crate::posix_path::pure_text;
use crate::py_int::PyInt;
use crate::python_str::{fs_text, fsdecode, fsencode_with_message, isspace};
use crate::redact::{redact_text, show_path, show_path_in};
use crate::service::{os_error_class, ServiceError, ServiceIo, ServiceManager};
use crate::state_lock::{self, StateLock};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const EXIT_FAILED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_RUNNING: i32 = 3;
pub const EXIT_TEMPFAIL: i32 = 75;
pub const STATUS_PORT: i64 = 8768;
pub const BEACON_PORT: i64 = 8769;
pub const SUPPORTED_KINDS: [&str; 2] = contract::PLATFORMS;
pub const NOT_RUNNING: &str = "the peer link is not running on this machine; start it with `agiw serve` (or `agiw service install` to start it at login)";
pub const WINDOWS_SOURCE: &str = r"on Windows, pass --status-file with the Windows observer's status file (<observer folder>\state\peer-link-status.json)";

#[derive(Debug, PartialEq, Eq)]
pub struct CliError {
    pub code: &'static str,
    pub message: PyStr,
    pub exit: i32,
    pub reason: Option<&'static str>,
    pub may_have_applied: bool,
}

pub type Result<T> = std::result::Result<T, CliError>;

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub(crate) fn class(code: &str) -> &str {
    match code {
        "LOOSESECRET" => "LooseSecret",
        "IDENTITYDAMAGED" => "IdentityDamaged",
        "OVERFLOWERROR" => "OverflowError",
        "EOFERROR" => "EOFError",
        "VALUEERROR" => "ValueError",
        "UNICODEDECODEERROR" => "UnicodeDecodeError",
        "SUBPROCESSERROR" => "SubprocessError",
        "CALLEDPROCESSERROR" => "CalledProcessError",
        "TIMEOUTEXPIRED" => "TimeoutExpired",
        _ => os_error_class(code).unwrap_or(code),
    }
}

impl CliError {
    // agiw/cli.py: def __init__(self, message, code=EXIT_FAILED)
    pub fn new(message: impl Into<PyStr>, exit: i32) -> Self {
        Self {
            code: "CLIERROR",
            message: message.into(),
            exit,
            reason: None,
            may_have_applied: false,
        }
    }

    // agiw/cli.py: def control(state_dir, port, method, path, body=None)
    pub fn raised(code: &'static str, message: impl Into<PyStr>) -> Self {
        Self {
            code,
            ..Self::new(message, EXIT_FAILED)
        }
    }

    // agiw/cli.py: def __init__(self, reason, *, may_have_applied=False)
    pub fn unreachable(reason: &'static str, may_have_applied: bool) -> Self {
        let detail = if reason == "timeout" {
            "timeout"
        } else {
            "read error"
        };
        let mut message = format!("the peer link is running but did not answer: {detail}");
        if may_have_applied {
            message.push_str(
                "; the request may or may not have taken effect; run `agiw peers` to see",
            );
        }
        Self {
            code: "CONTROLUNREACHABLE",
            reason: Some(reason),
            may_have_applied,
            ..Self::new(message, EXIT_FAILED)
        }
    }
}

impl From<ServiceError> for CliError {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn from(e: ServiceError) -> Self {
        Self::raised(e.code, e.message)
    }
}

impl From<(&'static str, String)> for CliError {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn from((code, message): (&'static str, String)) -> Self {
        Self::raised(code, message)
    }
}

impl From<state_lock::Error> for CliError {
    // agiw/cli.py: def hold_state_lock(state_dir, *, busy_code=EXIT_FAILED)
    fn from(e: state_lock::Error) -> Self {
        Self::raised(e.code, e.message)
    }
}

pub struct Context<'a> {
    pub kind: &'a str,
    pub detected: &'a str,
    pub hostname: &'a str,
    pub platform: &'a str,
    pub version: &'a [i64],
    pub home: &'a Path,
    pub python: &'a str,
    pub env: BTreeMap<String, String>,
    pub now: Value,
    pub columns: Option<&'a str>,
}

impl Context<'_> {
    // agiw/cli.py: def make_manager(args, runner=None, kind=None, home=None, env=None)
    fn host_kind(&self) -> &str {
        if self.kind.is_empty() {
            self.detected
        } else {
            self.kind
        }
    }

    // peer_link.py: def default_state_dir()
    fn default_state_dir(&self) -> PathBuf {
        let base = |key: &str, fallback: &str| {
            self.env
                .get(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| self.home.join(fallback))
        };
        match self.platform {
            "win32" => base("LOCALAPPDATA", "AppData/Local").join("AGIW/peer-link"),
            platform if platform.starts_with("linux") => {
                base("XDG_STATE_HOME", ".local/state").join("agiw/peer-link")
            }
            _ => self.home.join("Library/Application Support/AGIW/peer-link"),
        }
    }
}

pub trait Inputs: ServiceIo {
    // agiw/cli.py: def cmd_status(args, out)
    fn status_sample(&self, ctx: &Context<'_>) -> Result<(String, Value)> {
        Ok((ctx.hostname.into(), ctx.now.clone()))
    }
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn uncaught(&self, name: &str, message: &PyStr) -> PyStr {
        PyStr::from(name) + ": " + message
    }
    // agiw/cli.py: def hold_state_lock(state_dir, *, busy_code=EXIT_FAILED)
    fn state_lock(&self, path: &Path) -> std::result::Result<StateLock, state_lock::Error> {
        StateLock::new(path)
    }
    // agiw/cli.py: def control(state_dir, port, method, path, body=None)
    fn control_request(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(i32, Value)>;
    // agiw/cli.py: def cmd_accept(args, out, read_pin)
    fn read_pin(&mut self, prompt: &str) -> Result<PyStr>;
    // agiw/cli.py: def cmd_serve(args, out)
    fn serve(&mut self, argv: &[PyStr]) -> Result<i32>;
    // agiw/cli.py: def cmd_restore_identity(args, out)
    fn restore_identity(&mut self, state_dir: &Path) -> Result<String>;
    // agiw/cli.py: def peer_link_answers(state_dir, port, probe=None)
    fn probe(&self, port: &PyInt, proto: &str) -> Result<String>;
    // agiw/cli.py: def cmd_doctor(args, out, manager)
    fn acl(&self, path: &Path, directory: bool) -> std::result::Result<(), &'static str>;
    // agiw/cli.py: def _link_or_reparse(path, info)
    fn is_reparse(&self, path: &Path, info: &std::fs::Metadata) -> bool;
    // agiw/cli.py: def _purge_token(state_dir)
    fn unseal_private(&self, path: &Path, purpose: &str) -> Result<String>;
    // agiw/cli.py: def _cmd_uninstall(args, out, manager, probe=None)
    fn revoke_all(&mut self) -> Result<()>;
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: PyStr,
    pub stderr: PyStr,
    pub exception: Option<CliError>,
}

pub trait Printer {
    // CPython 3.13, Lib/argparse.py: def _print_message(self, message, file=None)
    fn message(&mut self, message: &str);

    // agiw/cli.py: def _table(rows)
    fn unicode_line(&mut self, line: &PyStr) -> Result<()>;

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn line(&mut self, line: &str) -> Result<()>;

    // agiw/cli.py: def cmd_status(args, out)
    fn json(&mut self, doc: &Value) -> Result<()> {
        self.line(&json::dumps(
            doc,
            json::Dumps {
                sort_keys: true,
                ..json::DUMPS_INDENT_1
            },
        ))
    }
}

impl Printer for Output {
    // CPython 3.13, Lib/argparse.py: def _print_message(self, message, file=None)
    fn message(&mut self, message: &str) {
        self.stdout.push_str(message);
    }

    // agiw/cli.py: def _table(rows)
    fn unicode_line(&mut self, line: &PyStr) -> Result<()> {
        self.stdout.append(line);
        self.stdout.push('\n');
        Ok(())
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn line(&mut self, line: &str) -> Result<()> {
        self.stdout.push_str(line);
        self.stdout.push('\n');
        Ok(())
    }
}

impl<W: Write> Printer for W {
    // CPython 3.13, Lib/argparse.py: def _print_message(self, message, file=None)
    fn message(&mut self, message: &str) {
        print_message(self, message);
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn line(&mut self, line: &str) -> Result<()> {
        self.unicode_line(&line.into())
    }

    // agiw/cli.py: def _table(rows)
    fn unicode_line(&mut self, line: &PyStr) -> Result<()> {
        let bytes = fsencode_with_message(line)
            .map_err(|(code, message)| CliError::raised(code, message))?;
        self.write_all(bytes.as_bytes())
            .and_then(|_| self.write_all(b"\n"))
            .and_then(|_| self.flush())
            .map_err(|e| {
                if e.raw_os_error().is_some() {
                    return state_lock::Error::io(e, None).into();
                }
                CliError::raised(crate::http::socket_code(&e), e.to_string())
            })
    }
}

pub struct Args {
    pub state_dir: PyStr,
    pub values: Namespace,
}

impl Args {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    pub fn new(mut values: Namespace, ctx: &Context<'_>) -> Self {
        for key in ["state_dir", "status_file"] {
            if let Some(Arg::Str(path)) = values.get_mut(key) {
                *path = pure_text(path);
            }
        }
        let state_dir = values["state_dir"]
            .as_pystr()
            .cloned()
            .unwrap_or_else(|| fsdecode(ctx.default_state_dir().as_os_str()));
        Self { state_dir, values }
    }

    // agiw/cli.py: def hold_state_lock(state_dir, *, busy_code=EXIT_FAILED)
    fn state_path(&self) -> Result<PathBuf> {
        fsencode_with_message(&self.state_dir)
            .map(PathBuf::from)
            .map_err(|(code, message)| CliError::raised(code, message))
    }

    // agiw/cli.py: def build_parser()
    fn flag(&self, name: &str) -> bool {
        self.values.get(name).is_some_and(Arg::as_bool)
    }

    // agiw/cli.py: def build_parser()
    fn text(&self, name: &str) -> PyStr {
        self.values
            .get(name)
            .and_then(Arg::as_pystr)
            .cloned()
            .unwrap_or_default()
    }

    // agiw/cli.py: def build_parser()
    fn port(&self, name: &str) -> &PyInt {
        self.values[name].as_int()
    }

    // agiw/cli.py: def control(state_dir, port, method, path, body=None)
    fn request(&self, io: &mut impl Inputs, path: &str, body: Option<Value>) -> Result<Value> {
        control(
            io,
            &self.state_path()?,
            self.port("status_port"),
            if body.is_none() { "GET" } else { "POST" },
            path,
            body,
        )
    }
}

// agiw/cli.py: def control(state_dir, port, method, path, body=None)
pub fn control(
    io: &mut impl Inputs,
    state_dir: &Path,
    port: &PyInt,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let unreachable = |reason| CliError::unreachable(reason, method != "GET");
    let (status, doc) = io
        .control_request(state_dir, port, method, path, body)
        .map_err(|e| match e.code {
            "PERMISSIONERROR" | "LOOSESECRET" => CliError::new(e.message, EXIT_FAILED),
            "CONNECTIONREFUSEDERROR" | "FILENOTFOUNDERROR" => {
                CliError::new(NOT_RUNNING, EXIT_NOT_RUNNING)
            }
            "TIMEOUTERROR" => unreachable("timeout"),
            "HTTPEXCEPTION"
            | "BADSTATUSLINE"
            | "INCOMPLETEREAD"
            | "LINETOOLONG"
            | "INVALIDURL"
            | "NOTCONNECTED"
            | "UNKNOWNPROTOCOL"
            | "UNKNOWNTRANSFERENCODING"
            | "CANNOTSENDREQUEST"
            | "CANNOTSENDHEADER"
            | "RESPONSENOTREADY"
            | "IMPROPERCONNECTIONSTATE"
            | "UNIMPLEMENTEDFILEMODE"
            | "VALUEERROR"
            | "JSONDECODEERROR"
            | "UNICODEERROR"
            | "UNICODEDECODEERROR"
            | "UNICODETRANSLATEERROR"
            | "UNICODEENCODEERROR" => unreachable("read_error"),
            code if os_error_class(code).is_some() => unreachable("read_error"),
            _ => e,
        })?;
    if status != 200 {
        return Err(CliError::new(
            doc.get("error").filter(|v| v.truthy()).map_or_else(
                || format!("the peer link answered {status}").into(),
                |v| py_unicode(Some(v)),
            ),
            EXIT_FAILED,
        ));
    }
    if !matches!(doc, Value::Object(_)) {
        return Err(unreachable("read_error"));
    }
    Ok(doc)
}

// agiw/cli.py: def machine_rows(snapshot, *, now=None)
pub fn machine_rows(
    snapshot: &Value,
    now: &Value,
) -> std::result::Result<Vec<Value>, &'static str> {
    let doc = status_document(Some(snapshot), now, false, None, PROTOCOL, None)?;
    Ok(items(&doc, "machines").map_err(|e| e.code)?.to_vec())
}

// agiw/cli.py: def _table(rows)
pub fn table(rows: &[Vec<PyStr>]) -> Vec<PyStr> {
    let widths = (0..rows[0].len())
        .map(|i| {
            rows.iter()
                .map(|r| json::text::codepoints(&r[i]).count())
                .max()
                .expect("rows")
        })
        .collect::<Vec<_>>();
    rows.iter()
        .map(|row| {
            let cells = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| {
                    let padding = width - json::text::codepoints(cell).count();
                    cell.clone() + " ".repeat(padding).as_str()
                })
                .collect::<Vec<_>>();
            let line = PyStr::join(&cells, "  ");
            let suffix = line
                .codepoints()
                .rev()
                .take_while(|&c| char::from_u32(c).is_some_and(isspace))
                .count();
            line.slice(0, line.len() - suffix)
        })
        .collect()
}

// agiw/cli.py: def needs_status_file(args)
pub fn needs_status_file(args: &Args, detected: &str) -> bool {
    let host = args.text("host");
    (if host.is_empty() {
        detected == "windows"
    } else {
        host == "windows"
    }) && args.text("status_file").is_empty()
        && args.text("lmstudio").is_empty()
}

// agiw/cli.py: def hold_state_lock(state_dir, *, busy_code=EXIT_FAILED)
pub fn hold_state_lock(io: &impl Inputs, state_dir: &Path, busy_code: i32) -> Result<StateLock> {
    let mut lock = io.state_lock(state_dir)?;
    lock.acquire().map_err(|e| {
        if e.code == "STATELOCKBUSY" {
            CliError::new(
                "the peer link is running with this state folder; stop it first; nothing was deleted",
                busy_code,
            )
        } else {
            CliError::new(
                format!("the state folder could not be locked ({}); nothing was deleted", class(e.code)),
                EXIT_FAILED,
            )
        }
    })?;
    Ok(lock)
}

// agiw/cli.py: def cmd_serve(args, out)
pub fn cmd_serve(args: &Args, detected: &str, io: &mut impl Inputs) -> Result<i32> {
    if needs_status_file(args, detected) {
        return Err(CliError::new(WINDOWS_SOURCE, EXIT_USAGE));
    }
    let mut argv = vec![
        "--state-dir".into(),
        args.state_dir.clone(),
        "--status-port".into(),
        args.values["status_port"].as_int().lexeme().into(),
        "run".into(),
        "--beacon-port".into(),
        args.values["beacon_port"].as_int().lexeme().into(),
    ];
    for key in ["host", "name", "status_file", "lmstudio"] {
        let value = args.text(key);
        if !value.is_empty() {
            argv.extend([format!("--{}", key.replace('_', "-")).into(), value]);
        }
    }
    let mut lock = hold_state_lock(
        io,
        &args.state_path()?,
        if args.flag("service") {
            0
        } else {
            EXIT_TEMPFAIL
        },
    )?;
    let result = io.serve(&argv);
    lock.release()?;
    result
}

// agiw/cli.py: def cmd_pair(args, out)
fn invite_minutes(seconds: &Value) -> Result<String> {
    Ok(match seconds {
        Value::Integer(s) => PyInt::from_digits(s.starts_with('-'), s.trim_start_matches('-'))
            .divmod(&PyInt::from_i128(60))
            .0
            .lexeme(),
        Value::Bool(_) => "0".into(),
        Value::Float(s) => {
            let remainder = s % 60.0;
            let mut quotient = (s - remainder) / 60.0;
            if remainder < 0.0 {
                quotient -= 1.0;
            }
            let floor = quotient.floor();
            let minutes = if quotient == 0.0 {
                0.0_f64.copysign(*s)
            } else if quotient - floor > 0.5 {
                floor + 1.0
            } else {
                floor
            };
            py_str(Some(&Value::Float(minutes)))
        }
        _ => {
            return Err(CliError::raised(
                "TYPEERROR",
                format!(
                    "unsupported operand type(s) for //: '{}' and 'int'",
                    crate::inference_stats::type_name(seconds)
                ),
            ))
        }
    })
}

// agiw/cli.py: def cmd_pair(args, out)
fn field<'a>(doc: &'a Value, name: &str) -> Result<&'a Value> {
    doc.get(name)
        .ok_or_else(|| CliError::raised("KEYERROR", format!("'{name}'")))
}

// agiw/cli.py: def cmd_pair(args, out)
pub fn cmd_pair(args: &Args, out: &mut impl Printer, io: &mut impl Inputs) -> Result<i32> {
    let doc = args.request(
        io,
        "/control/invite",
        Some(Value::object(vec![(
            "peer",
            Value::string(args.text("name")),
        )])),
    )?;
    out.unicode_line(&(PyStr::from("PIN ") + &py_unicode(Some(field(&doc, "pin")?))))?;
    let peer = py_unicode(Some(field(&doc, "peer")?));
    let minutes = invite_minutes(field(&doc, "expiresInSeconds")?)?;
    out.unicode_line(
        &(PyStr::from("On ")
            + &peer
            + format!(", run `agiw accept` and type this PIN within {minutes} minutes.").as_str()),
    )?;
    Ok(0)
}

// agiw/cli.py: def cmd_accept(args, out, read_pin)
pub fn cmd_accept(args: &Args, out: &mut impl Printer, io: &mut impl Inputs) -> Result<i32> {
    args.request(io, "/control/peers", None)?;
    let pin = io.read_pin("PIN shown on the other machine: ")?;
    let doc = args.request(
        io,
        "/control/accept",
        Some(Value::object(vec![
            ("peer", Value::string(args.text("name"))),
            ("pin", Value::string(pin.strip())),
        ])),
    )?;
    out.unicode_line(&(PyStr::from("paired with ") + &py_unicode(Some(field(&doc, "peer")?))))?;
    Ok(0)
}

// agiw/cli.py: def cmd_unpair(args, out)
pub fn cmd_unpair(args: &Args, out: &mut impl Printer, io: &mut impl Inputs) -> Result<i32> {
    let name = args.text("name");
    args.request(
        io,
        "/control/unpair",
        Some(Value::object(vec![("peer", Value::string(&name))])),
    )?;
    out.unicode_line(
        &(PyStr::from("unpaired ")
            + &name
            + "; on that machine, run `agiw unpair <this machine's name>` for this one too"),
    )?;
    Ok(0)
}

// agiw/cli.py: def cmd_restore_identity(args, out)
pub fn cmd_restore_identity(
    args: &Args,
    out: &mut impl Printer,
    io: &mut impl Inputs,
) -> Result<i32> {
    let state = args.state_path()?;
    let mut lock = hold_state_lock(io, &state, EXIT_TEMPFAIL)?;
    let result = match io.restore_identity(&state) {
        Ok(node) => out.line(&format!(
            "this machine keeps node {node}; its pairings stay valid"
        )),
        Err(e) if e.code == "IDENTITYDAMAGED" => Err(CliError::new(e.message, EXIT_FAILED)),
        Err(e) => Err(e),
    };
    lock.release()?;
    result.map(|()| 0)
}

// agiw/cli.py: def cmd_peers(args, out)
fn items<'a>(doc: &'a Value, key: &str) -> Result<&'a [Value]> {
    doc.get(key)
        .map_or(Ok(&[][..]), crate::inference_stats::records)
        .map_err(row_error)
}

// agiw/cli.py: def cmd_peers(args, out)
fn row_error(error: crate::inference_stats::StatsError) -> CliError {
    let error = contract::ContractError::from(error);
    CliError::raised(error.code, error.message)
}

// CPython 3.13, Objects/object.c: PyObject_Str(v)
fn string_value(value: Option<&Value>) -> PyStr {
    value
        .and_then(Value::as_pystr)
        .cloned()
        .unwrap_or_else(|| py_str(value).into())
}

// agiw/cli.py: def cmd_peers(args, out)
fn cell(row: &Value, key: &str) -> PyStr {
    row.get(key)
        .filter(|v| v.truthy())
        .map_or_else(|| "?".into(), |v| string_value(Some(v)))
}

// agiw/cli.py: def cmd_peers(args, out)
pub fn cmd_peers(args: &Args, out: &mut impl Printer, io: &mut impl Inputs) -> Result<i32> {
    let doc = args.request(io, "/control/peers", None)?;
    if args.flag("json") {
        out.json(&doc)?;
        return Ok(0);
    }
    let empty = Value::Object(Vec::new());
    let me = doc.get("self").unwrap_or(&empty);
    crate::inference_stats::record(me).map_err(row_error)?;
    out.unicode_line(
        &(PyStr::from("this machine: ")
            + &string_value(me.get("name"))
            + " ("
            + &string_value(me.get("host"))
            + ")"),
    )?;
    let mut rows = vec![["STATE", "NAME", "KIND", "PAIRED", "NOTE"]
        .map(PyStr::from)
        .to_vec()];
    for row in items(&doc, "peers")? {
        crate::inference_stats::record(row).map_err(row_error)?;
        let note = if row.get("inviteWaiting").is_some_and(Value::truthy) {
            "invite waiting: run `agiw accept`"
        } else {
            ""
        };
        let paired = if row.get("paired").is_some_and(Value::truthy) {
            "yes"
        } else {
            "no"
        };
        rows.push(vec![
            string_value(row.get("state")),
            cell(row, "name"),
            cell(row, "host"),
            paired.into(),
            note.into(),
        ]);
    }
    if rows.len() == 1 {
        out.line("no AGIW machines seen yet (both machines need `agiw serve` on the same LAN, udp/8769 allowed)")?;
    } else {
        for line in table(&rows) {
            out.unicode_line(&line)?;
        }
    }
    for invite in items(&doc, "invitesShowingPin")? {
        crate::inference_stats::record(invite).map_err(row_error)?;
        out.unicode_line(&(PyStr::from("showing a PIN for ") + &string_value(invite.get("name"))))?;
    }
    let count = match doc.get("quarantined").filter(|v| v.truthy()) {
        None => 0,
        Some(Value::Array(items)) => items.len(),
        Some(Value::Object(fields)) => fields.len(),
        Some(Value::String(text)) => text.codepoints().count(),
        Some(value) => {
            return Err(CliError::raised(
                "TYPEERROR",
                format!(
                    "object of type '{}' has no len()",
                    crate::inference_stats::type_name(value)
                ),
            ))
        }
    };
    if count > 0 {
        out.line(&format!(
            "{count} pairing(s) set aside because their keys could have been read; pair again"
        ))?;
    }
    Ok(0)
}

// agiw/cli.py: def cmd_status(args, out)
pub fn cmd_status(
    args: &Args,
    out: &mut impl Printer,
    ctx: &Context<'_>,
    io: &mut impl Inputs,
) -> Result<i32> {
    let (snapshot, reason) = match args.request(io, "/control/status", None) {
        Ok(doc) => (Some(doc), None),
        Err(e) if args.flag("json") && (e.reason.is_some() || e.exit == EXIT_NOT_RUNNING) => {
            (None, e.reason)
        }
        Err(e) => return Err(e),
    };
    let (hostname, now) = io.status_sample(ctx)?;
    let local = Value::object(vec![
        ("node", Value::string(ctx.detected)),
        (
            "name",
            Value::string(hostname.split('.').next().unwrap_or_default()),
        ),
        ("host", Value::string(ctx.detected)),
    ]);
    let doc = contract::status_document_checked(
        snapshot.as_ref(),
        &now,
        args.flag("full"),
        Some(&local),
        PROTOCOL,
        reason,
    )
    .map_err(|e| CliError::raised(e.code, e.message))?;
    if args.flag("json") {
        out.json(&doc)?;
        return Ok(0);
    }
    let mut rows = vec![["MACHINE", "PLATFORM", "STATE", "REASON", "AGE", "MODELS"]
        .map(PyStr::from)
        .to_vec()];
    for row in items(&doc, "machines")? {
        let age = number(row.get("ageSeconds")).map_or_else(|| "?".into(), |n| format!("{n:.1}s"));
        let count = match row.get("loadedCount") {
            None | Some(Value::Null) => "?".into(),
            count => py_str(count),
        };
        let name = row
            .get("label")
            .filter(|v| v.truthy())
            .or_else(|| row.get("host"));
        rows.push(vec![
            string_value(name),
            cell(row, "platform"),
            string_value(row.get("state")),
            string_value(row.get("reasonCode")),
            age.into(),
            count.into(),
        ]);
    }
    for line in table(&rows) {
        out.unicode_line(&crate::redact::redact_text(&line, None)?)?;
    }
    if !items(
        &snapshot.ok_or_else(|| CliError::unreachable("read_error", false))?,
        "peers",
    )?
    .iter()
    .any(|p| p.get("paired").is_some_and(Value::truthy))
    {
        out.line("no paired machines yet: `agiw peers`, then `agiw pair <name>`")?;
    }
    Ok(0)
}

// agiw/cli.py: def cmd_doctor(args, out, manager)
pub fn cmd_doctor(
    args: &Args,
    out: &mut impl Printer,
    manager: &ServiceManager,
    ctx: &Context<'_>,
    io: &impl Inputs,
) -> Result<i32> {
    let mut error = None;
    let options = doctor::Options {
        kind: &manager.kind,
        home: manager.home.to_str(),
        service_installed: Some(manager.definition_path().exists()),
        version: ctx.version,
        os: ctx.platform,
    };
    let (code, lines) = doctor::run(
        &args.state_path()?,
        args.port("status_port"),
        args.port("beacon_port"),
        options,
        |port, proto| {
            if error.is_some() {
                return "unknown".into();
            }
            io.probe(port, proto).unwrap_or_else(|e| {
                error = Some(e);
                "unknown".into()
            })
        },
        |path, directory| io.acl(path, directory),
    )?;
    if let Some(e) = error {
        return Err(e);
    }
    for line in lines {
        out.unicode_line(&line)?;
    }
    Ok(code)
}

// agiw/cli.py: def serve_args(args)
fn absolute(path: &PyStr, home: &Path) -> Result<PyStr> {
    let path = PathBuf::from(
        fsencode_with_message(path).map_err(|(code, message)| CliError::raised(code, message))?,
    );
    let expanded = crate::eci_tuning::expand(&path, Some(home))
        .map_err(|e| CliError::raised("RUNTIMEERROR", e.to_string()))?;
    let resolved = crate::machine_state::resolve(&expanded)?;
    Ok(fsdecode(resolved.as_os_str()))
}

// agiw/cli.py: def serve_args(args)
pub fn serve_args(args: &Args, home: &Path) -> Result<Vec<PyStr>> {
    let mut result = vec!["--state-dir".into(), absolute(&args.state_dir, home)?];
    let port = args.values["status_port"].as_int().lexeme();
    if port != STATUS_PORT.to_string() {
        result.extend([PyStr::from("--status-port"), port.into()]);
    }
    Ok(result)
}

// agiw/cli.py: def serve_options(args)
pub fn serve_options(args: &Args, home: &Path) -> Result<Vec<PyStr>> {
    let mut result = Vec::new();
    for key in ["host", "name", "lmstudio"] {
        let value = args.text(key);
        if !value.is_empty() {
            result.extend([format!("--{key}").into(), value]);
        }
    }
    let file = args.text("status_file");
    if !file.is_empty() {
        result.extend(["--status-file".into(), absolute(&file, home)?]);
    }
    let port = args.values["beacon_port"].as_int().lexeme();
    if port != BEACON_PORT.to_string() {
        result.extend(["--beacon-port".into(), port.into()]);
    }
    Ok(result)
}

// agiw/cli.py: def make_manager(args, runner=None, kind=None, home=None, env=None)
pub fn make_manager(args: &Args, ctx: &Context<'_>) -> Result<ServiceManager> {
    let options = if args.text("action") == "install" {
        serve_options(args, ctx.home)?
    } else {
        Vec::new()
    };
    Ok(ServiceManager::new(
        ctx.host_kind(),
        serve_args(args, ctx.home)?,
        options,
        ctx.home,
        ctx.python,
        ctx.env.clone(),
    )?)
}

// agiw/cli.py: def cmd_service(args, out, manager)
pub fn cmd_service(
    args: &Args,
    out: &mut impl Printer,
    manager: &mut ServiceManager,
    io: &mut impl Inputs,
) -> Result<i32> {
    let steps = match args.values["action"].as_str() {
        Some("install") => {
            if needs_status_file(args, &manager.kind) {
                return Err(CliError::new(
                    format!("{WINDOWS_SOURCE}; nothing was installed"),
                    EXIT_USAGE,
                ));
            }
            manager.install(io)?
        }
        Some("uninstall") => manager.uninstall(io)?,
        Some("status") => {
            let mut state = manager.status(io)?;
            let path = show_path_in(&manager.definition_path(), &manager.home)?;
            if args.flag("json") {
                state.set("definition", Value::string(path));
                out.json(&state)?;
                return Ok(0);
            }
            let installed = if state.get("installed").is_some_and(Value::truthy) {
                "installed"
            } else {
                "not installed"
            };
            let answer = |key: &str| match state.get(key) {
                Some(Value::Bool(true)) => "yes",
                Some(Value::Bool(false)) => "no",
                _ => "unknown",
            };
            let heading = PyStr::from(format!(
                "service ({}): {installed}, definition ",
                manager.kind
            )) + &path;
            out.unicode_line(&redact_text(&heading, manager.home.to_str())?)?;
            vec![format!(
                "loaded: {}, running: {}",
                answer("loaded"),
                answer("running")
            )]
        }
        _ => unreachable!("service action"),
    };
    let home = manager.home.to_str();
    for step in steps {
        out.unicode_line(&redact_text(&show_paths_in(&step, home)?, home)?)?;
    }
    Ok(0)
}

// agiw/cli.py: def _show_paths_in(step, home=None)
pub fn show_paths_in(step: &str, home: Option<&str>) -> Result<PyStr> {
    for prefix in ["wrote ", "removed "] {
        if let Some(path) = step.strip_prefix(prefix) {
            return Ok(PyStr::from(prefix) + &show_path(Path::new(path), home)?);
        }
    }
    Ok(step.into())
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub(crate) fn dispatch(
    args: &Args,
    ctx: &Context<'_>,
    out: &mut impl Printer,
    io: &mut impl Inputs,
) -> Result<i32> {
    if !SUPPORTED_KINDS.contains(&ctx.host_kind()) {
        return Err(CliError::new(
            "agiw supports macOS and Windows only; Linux is not supported. Nothing was changed.",
            EXIT_USAGE,
        ));
    }
    if args.flag("yes") && !args.flag("purge_keys") {
        return Err(CliError::new(
            "--yes requires --purge-keys; nothing was changed",
            EXIT_USAGE,
        ));
    }
    match args.values["command"].as_str() {
        Some("serve") => cmd_serve(args, ctx.detected, io),
        Some("pair") => cmd_pair(args, out, io),
        Some("accept") => cmd_accept(args, out, io),
        Some("unpair") => cmd_unpair(args, out, io),
        Some("peers") => cmd_peers(args, out, io),
        Some("status") => cmd_status(args, out, ctx, io),
        Some("restore-identity") => cmd_restore_identity(args, out, io),
        command => {
            let mut manager = make_manager(args, ctx)?;
            match command {
                Some("doctor") => cmd_doctor(args, out, &manager, ctx, io),
                Some("service") => cmd_service(args, out, &mut manager, io),
                Some("uninstall") => {
                    cmd_uninstall(args, out, &mut manager, ctx.platform == "win32", io)
                }
                _ => unreachable!("parsed command"),
            }
        }
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub fn main(argv: &[String], ctx: &Context<'_>, io: &mut impl Inputs) -> Output {
    let mut output = Output::default();
    let mut stderr = Vec::new();
    let (code, message) = match run(argv, ctx, io, &mut output, &mut stderr) {
        Ok(result) => result,
        Err(error) => {
            output.code = error.exit;
            output.exception = Some(error);
            return output;
        }
    };
    output.code = code;
    output.stderr = match message {
        Some(error) => PyStr::from("agiw: ") + &error + "\n",
        None => String::from_utf8(stderr)
            .expect("UTF-8 argparse diagnostics")
            .into(),
    };
    output
}

// CPython 3.13, Lib/argparse.py: def _print_message(self, message, file=None)
fn print_message(writer: &mut impl Write, message: &str) {
    if !message.is_empty() {
        let _ = writer.write(message.as_bytes());
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub(crate) fn exception_name(code: &'static str) -> &'static str {
    match code {
        "ERROR" => "Error",
        "TYPEERROR" => "TypeError",
        "RUNTIMEERROR" => "RuntimeError",
        "KEYERROR" => "KeyError",
        "ATTRIBUTEERROR" => "AttributeError",
        "JSONDECODEERROR" => "JSONDecodeError",
        "UNICODEERROR" => "UnicodeError",
        "UNICODEENCODEERROR" => "UnicodeEncodeError",
        "UNICODETRANSLATEERROR" => "UnicodeTranslateError",
        code => class(code),
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
pub(crate) fn main_with_writers(
    argv: &[String],
    ctx: &Context<'_>,
    io: &mut impl Inputs,
    mut out: impl Write,
    mut err: impl Write,
) -> Result<i32> {
    let (code, message) = run(argv, ctx, io, &mut out, &mut err)?;
    if let Some(error) = message {
        if writeln!(err, "agiw: {}", fs_text(&error, None)).is_err() {
            return Ok(EXIT_FAILED);
        }
    }
    Ok(code)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn run(
    argv: &[String],
    ctx: &Context<'_>,
    io: &mut impl Inputs,
    out: &mut impl Printer,
    mut err: impl Write,
) -> Result<(i32, Option<PyStr>)> {
    let args = match build_parser().parse_args(argv, ctx.columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            out.message(&stdout);
            let boundary = stderr
                .split_once(": error: ")
                .and_then(|(prefix, _)| prefix.rfind('\n'));
            if let Some(end) = boundary {
                print_message(&mut err, &stderr[..=end]);
                print_message(&mut err, &stderr[end + 1..]);
            } else {
                print_message(&mut err, &stderr);
            }
            return Ok((code.into(), None));
        }
        Parsed::Namespace(values) => Args::new(values, ctx),
    };
    match dispatch(&args, ctx, out, io) {
        Ok(code) => Ok((code, None)),
        Err(e) if e.code == "KEYBOARDINTERRUPT" => Ok((130, None)),
        Err(e) if matches!(e.code, "ATTRIBUTEERROR" | "RUNTIMEERROR") => Err(e),
        Err(e) => {
            let (message, exit) = match e.code {
                "CLIERROR" | "CONTROLUNREACHABLE" => (e.message, e.exit),
                "SERVICEERROR" => (e.message, EXIT_FAILED),
                code => match os_error_class(code) {
                    Some(name) => (PyStr::from(name) + ": " + &e.message, EXIT_FAILED),
                    None => (io.uncaught(exception_name(code), &e.message), EXIT_FAILED),
                },
            };
            Ok((exit, Some(redact_text(&message, None)?)))
        }
    }
}
