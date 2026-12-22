use crate::argparse::{ArgumentParser, Help, Kind, Parsed};
use crate::eci_fast_check::values::{array, get, num, s};
use crate::fleet_state::{build_fleet_state, text};
use crate::http_client::{parse_headers, parse_status, MAX_LINE};
use crate::inference_collect::{read_body, read_headers, ProbeError};
use crate::inference_stats::public_map;
use crate::json::{self, Value};
use crate::json_bytes;
use crate::machine_state::{
    expire_machines, finite_number, machine_summary, observation_age, platform_name, TRUST_LEVELS,
};
use crate::mem_guard_common::{int_in, number, py_str, py_unicode};
use crate::peer_link::wall_time;
use crate::python_str::int_from_str;
use crate::remote_machines::{home_dir, valid_id};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use Value::{Array, Bool, Float, Integer, Null, Object};

pub const ENDPOINT_PATH: &str = ".local/state/inference-monitor/endpoint.json";
pub const MAX_ENDPOINT: usize = 4096;
pub const MAX_SNAPSHOT: usize = 1024 * 1024;
pub const MAX_MACHINES: usize = 65;
pub const TIMEOUT: f64 = 2.0;
pub const PLATFORMS: [&str; 3] = ["mac", "windows", "linux"];
pub const REQUIRED_PLATFORMS: [&str; 2] = ["mac", "windows"];
const DESCRIPTION: &str = "Read the local monitor's Mac and PC summary without starting any observer.\n\nLinux is retired. A snapshot may still carry an optional Linux row, but a\nsummary of the Mac and the Windows PC is complete without one.\n";

#[derive(Debug, PartialEq, Eq)]
// agiw_status.py: class StatusUnavailable(ValueError)
pub struct StatusUnavailable {
    pub code: &'static str,
    pub message: Cow<'static, str>,
}
pub type Outcome<T> = Result<T, StatusUnavailable>;

// agiw_status.py: def _snapshot(port, timeout)
const fn unavailable(message: &'static str) -> StatusUnavailable {
    StatusUnavailable {
        code: "STATUSUNAVAILABLE",
        message: Cow::Borrowed(message),
    }
}

const SCHEMA: StatusUnavailable = unavailable("schema_invalid");
const UNTRUSTED: StatusUnavailable = unavailable("untrusted");
const UNAVAILABLE: StatusUnavailable = unavailable("unavailable");
const OVERSIZE: StatusUnavailable = unavailable("oversize");
const NON_JSON: StatusUnavailable = unavailable("non_json");

impl From<io::Error> for StatusUnavailable {
    // agiw_status.py: def _snapshot(port, timeout)
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::ConnectionRefused => unavailable("refused"),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => unavailable("timeout"),
            _ => UNAVAILABLE,
        }
    }
}

impl From<ProbeError> for StatusUnavailable {
    // agiw_status.py: def _snapshot(port, timeout)
    fn from(error: ProbeError) -> Self {
        match error.message.as_str() {
            Some("oversize") => OVERSIZE,
            Some("timeout") => unavailable("timeout"),
            Some("refused") => unavailable("refused"),
            _ => UNAVAILABLE,
        }
    }
}

// agiw_status.py: def finite(value)
fn finite_literals(valid_json: &str) -> bool {
    let bytes = valid_json.as_bytes();
    let mut cursor = 0;
    let mut quoted = false;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'"' => quoted = !quoted,
            b'\\' if quoted => cursor += 1,
            b'-' | b'0'..=b'9' if !quoted => {
                let start = cursor;
                while cursor < bytes.len()
                    && matches!(
                        bytes[cursor],
                        b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
                    )
                {
                    cursor += 1;
                }
                let literal = &valid_json[start..cursor];
                if (literal.contains(['e', 'E']) || (literal.len() > 308 && literal.contains('.')))
                    && !literal
                        .parse::<f64>()
                        .expect("validated number")
                        .is_finite()
                {
                    return false;
                }
                continue;
            }
            _ => (),
        }
        cursor += 1;
    }
    true
}

// agiw_status.py: def _json(raw)
pub fn parse_json(raw: &[u8]) -> Outcome<Value> {
    let decoded = json_bytes::decode_unicode(raw).map_err(|_| NON_JSON)?;
    let json::Parsed::Value(data) = json::loads_unicode(
        &decoded,
        json::Grammar {
            constants: false,
            unique_keys: false,
        },
    ) else {
        return Err(NON_JSON);
    };
    if !finite_literals(&crate::python_str::fs_text(
        &decoded,
        Some(char::REPLACEMENT_CHARACTER),
    )) {
        return Err(NON_JSON);
    }
    let mut pending = vec![(&data, 0)];
    while let Some((item, depth)) = pending.pop() {
        if depth > 32 {
            return Err(SCHEMA);
        }
        match item {
            Object(fields) => pending.extend(fields.iter().map(|(_, v)| (v, depth + 1))),
            Array(values) => pending.extend(values.iter().map(|v| (v, depth + 1))),
            _ => (),
        }
    }
    Ok(data)
}

// agiw_status.py: def _endpoint_port(path)
pub fn endpoint_port(path: &Path) -> Outcome<u16> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            let eloop = if cfg!(target_os = "macos") { 62 } else { 40 };
            if e.raw_os_error() == Some(eloop) {
                UNTRUSTED
            } else {
                UNAVAILABLE
            }
        })?;
    let info = file.metadata().map_err(|_| UNAVAILABLE)?;
    if !info.is_file() || info.mode() & 0o022 != 0 || info.uid() != agiw_posix_sys::getuid() {
        return Err(UNTRUSTED);
    }
    if info.len() > MAX_ENDPOINT as u64 {
        return Err(OVERSIZE);
    }
    let mut raw = [0; MAX_ENDPOINT + 1];
    let count = file.read(&mut raw).map_err(|_| UNAVAILABLE)?;
    if count > MAX_ENDPOINT {
        return Err(OVERSIZE);
    }
    let data = parse_json(&raw[..count])?;
    let port = int_in(data.get("port"), 1, 65535).ok_or(SCHEMA)?;
    if data
        .get("host")
        .is_some_and(|h| text(h) != Some("127.0.0.1"))
    {
        return Err(UNTRUSTED);
    }
    if data
        .get("pid")
        .is_some_and(|pid| !matches!(pid, Integer(t) if t != "0" && !t.starts_with('-')))
        || data
            .get("startedUnix")
            .is_some_and(|v| !finite_number(v) || number(Some(v)) < Some(0.0))
    {
        return Err(SCHEMA);
    }
    Ok(port as u16)
}

// agiw_status.py: def _remaining(deadline)
pub fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(io::ErrorKind::TimedOut.into())
}

pub trait Socket: Read + Write {
    // agiw_status.py: def readinto(self, buffer)
    fn timeout(&self, duration: Duration) -> io::Result<()>;
}

impl Socket for TcpStream {
    // agiw_status.py: def readinto(self, buffer)
    fn timeout(&self, duration: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(duration))?;
        self.set_write_timeout(Some(duration))
    }
}

// agiw_status.py: class _DeadlineReader(io.RawIOBase), agiw_status.py: class _DeadlineSocket
struct DeadlineReader<S> {
    raw: S,
    deadline: Instant,
}

impl<S: Socket> Read for DeadlineReader<S> {
    // agiw_status.py: def readinto(self, buffer)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.raw.timeout(remaining(self.deadline)?)?;
        let count = self.raw.read(buf)?;
        remaining(self.deadline)?;
        Ok(count)
    }
}

// agiw_status.py: def _snapshot(port, timeout)
fn response(reader: &mut impl BufRead, deadline: Instant) -> Outcome<Value> {
    let headers = loop {
        let mut line = Vec::new();
        reader
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if line.len() > MAX_LINE {
            return Err(UNAVAILABLE);
        }
        let (version, status) = parse_status(&line).ok_or(UNAVAILABLE)?;
        if status == 100 {
            read_headers(reader)?;
            continue;
        }
        if version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(UNAVAILABLE);
        }
        let headers = parse_headers(&read_headers(reader)?);
        remaining(deadline)?;
        if status != 200 {
            return Err(UNAVAILABLE);
        }
        break headers;
    };
    let header = |name: &str| {
        let values = headers
            .iter()
            .filter_map(|(key, val)| key.eq_ignore_ascii_case(name).then_some(val.as_str()))
            .collect::<Vec<_>>();
        (!values.is_empty()).then(|| values.join(", "))
    };
    if header("Content-Encoding").is_some_and(|value| value != "identity") {
        return Err(NON_JSON);
    }
    if let Some(length) = header("Content-Length") {
        let size = int_from_str(&length).ok_or(SCHEMA)?;
        if size < 0 {
            return Err(SCHEMA);
        }
        if size > MAX_SNAPSHOT as i128 {
            return Err(OVERSIZE);
        }
    }
    let raw = read_body(reader, 200, &headers, MAX_SNAPSHOT, false)?;
    remaining(deadline)?;
    parse_json(&raw)
}

// agiw_status.py: def _snapshot(port, timeout), _DeadlineSocket: def makefile(self, mode), _DeadlineReader: def __init__(self, raw, sock, deadline), def close(self)
pub fn snapshot_with<S: Socket>(
    port: u16,
    timeout: f64,
    connect: impl FnOnce(u16, Duration) -> io::Result<S>,
) -> Outcome<Value> {
    if timeout <= 0.0 {
        return Err(unavailable("timeout"));
    }
    if timeout.is_nan() {
        return Err(StatusUnavailable {
            code: "VALUEERROR",
            message: "Invalid value NaN (not a number)".into(),
        });
    }
    let deadline = Duration::try_from_secs_f64(timeout)
        .ok()
        .filter(|_| timeout * 1e9 < i64::MAX as f64)
        .and_then(|duration| Instant::now().checked_add(duration))
        .ok_or(StatusUnavailable {
            code: "OVERFLOWERROR",
            message: crate::peer_link::client::TIMEOUT_OVERFLOW.into(),
        })?;
    let mut raw = connect(port, remaining(deadline)?)?;
    raw.timeout(remaining(deadline)?)?;
    let suffix = if port == 80 {
        String::new()
    } else {
        format!(":{port}")
    };
    write!(raw, "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1{suffix}\r\nAccept-Encoding: identity\r\nAccept: application/json\r\n\r\n")?;
    remaining(deadline)?;
    let mut reader = BufReader::new(DeadlineReader { raw, deadline });
    response(&mut reader, deadline)
}

// agiw_status.py: def _snapshot(port, timeout)
pub fn snapshot(port: u16, timeout: f64) -> Outcome<Value> {
    snapshot_with(port, timeout, |port, timeout| {
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)
    })
}

// agiw_status.py: def _unknown(reason, now)
pub fn unknown(reason: &str, now: f64) -> Value {
    let machines = REQUIRED_PLATFORMS
        .into_iter()
        .map(|name| {
            machine_summary(
                &s(name),
                &s(name),
                &Null,
                &Float(now),
                &s("unverified"),
                &s(reason),
                &Null,
            )
            .expect("unknown platform row")
        })
        .collect();
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("sampledAt", Null),
        ("machines", Array(machines)),
    ])
}

// agiw_status.py: def _summary(data, now)
fn registry_row<'a>(row: &'a Value, ids: &mut HashSet<&'a str>) -> Outcome<Value> {
    let id = text(get(row, "id")).ok_or(SCHEMA)?;
    if !id.strip_prefix("registry:").is_some_and(valid_id)
        || text(get(row, "host")) != Some(id)
        || text(get(row, "platform")) != Some("remote")
        || text(get(row, "trust")) != Some("registry")
        || !ids.insert(id)
        || !matches!(text(get(row, "state")), Some("up" | "down" | "unknown"))
        || (get(row, "replaces") != &Null && text(get(row, "replaces")) != Some("legacy-pc"))
    {
        return Err(SCHEMA);
    }
    let mut member = Value::object(vec![]);
    for k in [
        "id",
        "host",
        "platform",
        "label",
        "observationSource",
        "replaces",
        "observedAt",
    ] {
        if let Some(v) = row.get(k) {
            member.set(k, v.clone())
        }
    }
    member.set("state", s("unknown"));
    member.set("reasonCode", s("host_not_measured"));
    member.set("modelsComplete", Bool(false));
    for key in [
        "loadedCount",
        "busyCount",
        "promptTokensPerSecond",
        "generationTokensPerSecond",
        "handsOff",
    ] {
        member.set(key, Null)
    }
    Ok(member)
}

// agiw_status.py: def _summary(data, now)
fn project_row(row: &Value, now: &Value, age: f64) -> Outcome<Value> {
    let state = text(get(row, "state"));
    if !matches!(state, Some("up" | "down" | "unknown"))
        || !get(row, "reasonCode")
            .as_pystr()
            .is_some_and(|v| !v.is_empty())
    {
        return Err(SCHEMA);
    }
    let unknown = state == Some("unknown");
    let trust = text(get(row, "trust"))
        .filter(|t| TRUST_LEVELS.contains(t))
        .ok_or(SCHEMA)?;
    if !unknown && trust == "unverified" {
        return Err(UNTRUSTED);
    }
    let row_age = get(row, "ageSeconds");
    if row_age != &Null && (!finite_number(row_age) || number(Some(row_age)) < Some(0.0))
        || !unknown && row_age == &Null
    {
        return Err(SCHEMA);
    }
    for key in [
        "loadedCount",
        "busyCount",
        "promptTokensPerSecond",
        "generationTokensPerSecond",
    ] {
        let value = get(row, key);
        if value != &Null
            && (unknown
                || !finite_number(value)
                || number(Some(value)) < Some(0.0)
                || key.ends_with("Count") && !matches!(value, Integer(_)))
        {
            return Err(SCHEMA);
        }
    }
    let current = if get(row, "observedAt") != &Null {
        observation_age(row, now)
            .expect("machine row")
            .unwrap_or(Null)
    } else if age > 0.0 {
        number(Some(row_age)).map_or(Null, |value| Float(value + age))
    } else {
        row_age.clone()
    };
    if !unknown && current == Null {
        return Err(SCHEMA);
    }
    let mut projected = row.clone();
    projected.set("ageSeconds", current);
    if get(row, "modelsComplete") != &Bool(true) {
        projected.set("modelsComplete", Bool(false));
        projected.set("loadedCount", Null);
        projected.set("busyCount", Null)
    }
    if unknown {
        projected.set("handsOff", Null)
    }
    Ok(projected)
}

// agiw_status.py: def _summary(data, now)
pub fn summarize(data: &Value, now: f64) -> Outcome<Value> {
    let sampled_at = get(data, "sampledAt");
    if get(data, "schemaVersion") != &num(1) || !finite_number(sampled_at) {
        return Err(SCHEMA);
    }
    let age = now - number(Some(sampled_at)).expect("sample time");
    if age < -2.0 {
        return Err(unavailable("clock_skew"));
    }
    let Array(machines) = get(data, "machines") else {
        return Err(SCHEMA);
    };
    if !(REQUIRED_PLATFORMS.len()..=MAX_MACHINES).contains(&machines.len()) {
        return Err(SCHEMA);
    }
    let mut seen = HashSet::new();
    let mut registry_ids = HashSet::new();
    let mut windows = false;
    let mut result = Vec::new();
    let clock = Float(now);
    for row in machines {
        if text(get(row, "observationSource")) == Some("registry") {
            result.push(registry_row(row, &mut registry_ids)?);
            windows |= get(row, "replaces") == &s("legacy-pc");
            continue;
        }
        let host = text(get(row, "host")).ok_or(SCHEMA)?;
        let platform = platform_name(get(row, "platform")).ok_or(SCHEMA)?;
        if host.len() > 63
            || !host.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || !seen.insert((platform, host))
        {
            return Err(SCHEMA);
        }
        windows |= platform == "windows";
        let mut rows = Array(vec![project_row(row, &clock, age)?]);
        expire_machines(&mut rows, &clock).expect("validated machine");
        let Array(rows) = &mut rows else {
            unreachable!()
        };
        result.append(rows);
    }
    if !windows || !seen.contains(&("mac", "mac")) {
        return Err(SCHEMA);
    }
    let mut doc = Value::object(vec![
        ("schemaVersion", num(1)),
        ("sampledAt", sampled_at.clone()),
        ("machines", Array(result)),
    ]);
    let inference = get(data, "inference");
    if let Some(map) = public_map(inference) {
        doc.set("inference", map)
    }
    if data.contains_key("fleetState")
        || !registry_ids.is_empty()
        || inference.contains_key("remoteMachines")
    {
        let built;
        let fleet = match data.get("fleetState") {
            Some(fleet) => fleet,
            None => {
                built = build_fleet_state(data, &Null, &clock).map_err(|e| StatusUnavailable {
                    code: e.code,
                    message: e.message.into(),
                })?;
                &built
            }
        };
        if !matches!(fleet, Object(_)) {
            return Err(SCHEMA);
        }
        let mut projection = Value::object(
            ["summary", "counts", "completeness"]
                .into_iter()
                .map(|k| (k, get(fleet, k).clone()))
                .collect(),
        );
        if let Some(registry @ Object(_)) = fleet.get("registry") {
            projection.set(
                "registry",
                Value::object(vec![("reason", get(registry, "reason").clone())]),
            )
        }
        doc.set("fleetState", projection);
    }
    Ok(doc)
}

// agiw_status.py: def summary(endpoint_path=None, timeout=TIMEOUT, now=None)
pub fn summary_with(
    path: Option<&Path>,
    timeout: f64,
    now: Option<f64>,
    fetch: impl FnOnce(u16, f64) -> Outcome<Value>,
) -> Outcome<Value> {
    summary_from(path, now, std::env::var_os("HOME"), |endpoint| {
        endpoint_port(endpoint).and_then(|port| fetch(port, timeout))
    })
}

// agiw_status.py: def summary(endpoint_path=None, timeout=TIMEOUT, now=None)
pub fn summary_from(
    path: Option<&Path>,
    now: Option<f64>,
    home: Option<std::ffi::OsString>,
    read: impl FnOnce(&Path) -> Outcome<Value>,
) -> Outcome<Value> {
    let default;
    let endpoint = match path {
        Some(path) => path,
        None => {
            let home =
                home.or_else(|| agiw_posix_sys::passwd_home(None))
                    .ok_or(StatusUnavailable {
                        code: "RUNTIMEERROR",
                        message: "Could not determine home directory.".into(),
                    })?;
            default = home_dir(Some(home)).join(ENDPOINT_PATH);
            &default
        }
    };
    let data = read(endpoint);
    let now = now.unwrap_or_else(wall_time);
    match data.and_then(|data| summarize(&data, now)) {
        Err(e) if e.code == "STATUSUNAVAILABLE" => Ok(unknown(&e.message, now)),
        result => result,
    }
}

// agiw_status.py: def summary(endpoint_path=None, timeout=TIMEOUT, now=None)
pub fn summary(path: Option<&Path>, timeout: f64, now: Option<f64>) -> Outcome<Value> {
    summary_with(path, timeout, now, snapshot)
}

// agiw_status.py: def main(argv=None)
pub(crate) fn general(rate: f64) -> String {
    if !rate.is_finite() {
        return py_str(Some(&Float(rate)));
    }
    let scientific = format!("{rate:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("finite rate");
    let exponent = exponent.parse::<i32>().expect("decimal exponent");
    let trimmed = |s: &str| s.trim_end_matches('0').trim_end_matches('.').to_string();
    if !(-4..6).contains(&exponent) {
        format!("{}e{exponent:+03}", trimmed(mantissa))
    } else if exponent == 5 {
        mantissa.replace('.', "")
    } else {
        trimmed(&format!(
            "{rate:.digits$}",
            digits = (5 - exponent) as usize
        ))
    }
}

// agiw_status.py: def main(argv=None)
pub fn main_with(
    argv: &[String],
    columns: Option<&str>,
    read: impl FnOnce(Option<&Path>) -> Outcome<Value>,
) -> (u8, json::PyStr, String) {
    let argv = argv.iter().map(json::PyStr::from).collect::<Vec<_>>();
    let mut output = json::PyStr::new();
    let (code, help, error) = command(&argv, columns, read, |line| {
        output.append(&line);
        output.push('\n');
    });
    output.push_str(&help);
    (code, output, error)
}

// agiw_status.py: def main(argv=None)
pub(crate) fn command(
    argv: &[json::PyStr],
    columns: Option<&str>,
    read: impl FnOnce(Option<&Path>) -> Outcome<Value>,
    mut print: impl FnMut(json::PyStr),
) -> (u8, String, String) {
    let mut parser = ArgumentParser::new("agiw_status.py", Some(DESCRIPTION));
    parser.add_argument(&["--json"], Kind::StoreTrue).help =
        Help::Text("print the Mac and PC summary as JSON".into());
    parser.add_argument(&["--endpoint"], Kind::Store).help =
        Help::Text("read a different local endpoint.json".into());
    let args = match parser.parse_py_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout, stderr),
        Parsed::Namespace(args) => args,
    };
    let endpoint = args["endpoint"]
        .as_pystr()
        .map(crate::posix_path::pure_text)
        .and_then(|path| crate::python_str::fsencode(&path).ok())
        .map(PathBuf::from);
    let data = match read(endpoint.as_deref()) {
        Ok(data) => data,
        Err(error) => {
            let class = crate::server_peer_live::exception_class(error.code);
            let message = format!(
                "Traceback (most recent call last):\n{class}: {}\n",
                error.message
            );
            return (1, String::new(), message);
        }
    };
    if args["json"].as_bool() {
        print(json::dumps(&data, json::DUMPS_COMPACT).into());
    } else {
        if let Some(fleet) = data.get("fleetState") {
            print(py_unicode(fleet.get("summary")));
        }
        for row in array(get(&data, "machines")) {
            let mut output = py_unicode(row.get("host"));
            output.push_str(": ");
            output.append(&py_unicode(row.get("state")));
            output.push_str(" (");
            output.append(&py_unicode(row.get("reasonCode")));
            output.push(')');
            for (key, label) in [
                ("generationTokensPerSecond", "gen"),
                ("promptTokensPerSecond", "prompt"),
            ] {
                if let Some(rate) = number(row.get(key)).filter(|r| r.is_finite()) {
                    output.push_str(&format!(" {} {label} tok/s", general(rate)));
                }
            }
            print(output);
        }
    }
    (0, String::new(), String::new())
}

// agiw_status.py: def main(argv=None)
pub(crate) fn columns() -> Option<String> {
    std::env::var("COLUMNS")
        .ok()
        .filter(|s| int_from_str(s).is_some_and(|n| n > 0))
        .or_else(|| agiw_posix_sys::terminal_columns(&io::stdout()).map(|n| n.to_string()))
}

// agiw_status.py: def main(argv=None)
pub fn main(argv: &[String]) -> (u8, json::PyStr, String) {
    main_with(argv, columns().as_deref(), read_summary)
}

// agiw_status.py: def main(argv=None)
pub fn read_summary(path: Option<&Path>) -> Outcome<Value> {
    summary(path, TIMEOUT, None)
}
