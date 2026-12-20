pub mod cli;
pub mod client;
pub mod crypto;
mod link;
mod server;
mod status;
pub mod storage;
pub mod windows;

pub use link::*;
pub use server::*;
pub use status::*;

use crate::eci_fast_check::values::get as field;
use crate::ip_address::{ip_address, IpAddress};
use crate::json::{self, Value};
pub(crate) use crate::remote_machines::wall_time;
use crate::{json_bytes, mem_guard_common, python_str};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::Mutex;

pub const PROTOCOL: &str = "agiw-peer/2";
pub const BEACON_PORT: u16 = 8769;
pub const STATUS_PORT: u16 = 8768;
pub const PREFIX: &str = "/agiw-peer/v2";
pub const HOST_KINDS: [&str; 3] = ["mac", "windows", "linux"];
pub const MAX_DATAGRAM: usize = 1024;
pub const MAX_STATUS_BYTES: usize = 65536;
pub const MAX_MODELS: usize = 32;
pub const MAX_BODY: usize = 4096;
pub const CLOCK_WINDOW: f64 = 30.0;
pub const STATUS_MAX_AGE: f64 = 60.0;
pub const MAX_PEERS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
// peer_link.py: class LooseSecret(PermissionError), peer_link.py: class IdentityDamaged(RuntimeError)
pub struct Error {
    pub code: &'static str,
    pub message: json::PyStr,
    os_error: bool,
}

// peer_link.py: def lmstudio_status(base, host)
fn is_os_error(code: &str) -> bool {
    matches!(
        code,
        "OSERROR"
            | "BLOCKINGIOERROR"
            | "BROKENPIPEERROR"
            | "CHILDPROCESSERROR"
            | "CONNECTIONERROR"
            | "CONNECTIONABORTEDERROR"
            | "CONNECTIONREFUSEDERROR"
            | "CONNECTIONRESETERROR"
            | "FILEEXISTSERROR"
            | "FILENOTFOUNDERROR"
            | "INTERRUPTEDERROR"
            | "ISADIRECTORYERROR"
            | "NOTADIRECTORYERROR"
            | "PERMISSIONERROR"
            | "PROCESSLOOKUPERROR"
            | "TIMEOUTERROR"
            | "LOOSESECRET"
            | "GAIERROR"
            | "HERROR"
            | "REMOTEDISCONNECTED"
            | "URLERROR"
            | "HTTPERROR"
            | "CONTENTTOOSHORTERROR"
            | "BADGZIPFILE"
            | "UNSUPPORTEDOPERATION"
            | "SSLERROR"
            | "SSLCERTVERIFICATIONERROR"
            | "SSLEOFERROR"
            | "SSLSYSCALLERROR"
            | "SSLWANTREADERROR"
            | "SSLWANTWRITEERROR"
            | "SSLZERORETURNERROR"
    )
}

impl Error {
    // peer_link.py: def strict_json(raw)
    pub fn new(code: &'static str, message: impl Into<json::PyStr>) -> Self {
        Self {
            code,
            message: message.into(),
            os_error: is_os_error(code),
        }
    }

    // peer_link.py: def lmstudio_status(base, host)
    pub fn os_error(code: &'static str, message: impl Into<json::PyStr>) -> Self {
        Self {
            code,
            message: message.into(),
            os_error: true,
        }
    }

    // peer_link.py: def validate_status(doc, host, now=None)
    pub fn value(message: impl Into<json::PyStr>) -> Self {
        Self::new("VALUEERROR", message)
    }

    // peer_link.py: def _read_private(path, secret=True)
    pub fn io(error: &std::io::Error, path: &Path) -> Self {
        if error.raw_os_error().is_none() && path.as_os_str().as_encoded_bytes().contains(&0) {
            return Self::value("embedded null byte");
        }
        if error.raw_os_error().is_none() {
            return Self::os_error(crate::http::socket_code(error), error.to_string());
        }
        let err = mem_guard_common::os_error(error, Some(mem_guard_common::filename(path)), None);
        Self::os_error(err.code(), err.text())
    }
}

// peer_link.py: def project_status(doc)
fn required<'a>(doc: &'a Value, key: &'static str) -> Result<&'a Value, Error> {
    crate::inference_stats::required(doc, key).map_err(|error| match error {
        crate::inference_stats::StatsError::TypeError(message) => Error::new("TYPEERROR", message),
        _ => Error::new("KEYERROR", python_str::repr(key)),
    })
}

// peer_link.py: def canonical(obj)
pub fn try_canonical(obj: &Value) -> Result<Vec<u8>, Error> {
    let mut pending = vec![obj];
    while let Some(value) = pending.pop() {
        match value {
            Value::Array(values) => pending.extend(values.iter().rev()),
            Value::Object(pairs) => pending.extend(pairs.iter().rev().map(|(_, v)| v)),
            Value::Float(f) if !f.is_finite() => {
                return Err(Error::value(format!(
                    "Out of range float values are not JSON compliant: {}",
                    mem_guard_common::py_str(Some(value))
                )));
            }
            _ => {}
        }
    }
    Ok(json::dumps(obj, json::DUMPS_COMPACT_SORTED).into_bytes())
}

// peer_link.py: def invite(self, peer)
fn random_bytes<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    agiw_posix_sys::entropy::fill(&mut bytes).map_err(|e| {
        if e.raw_os_error().is_none() {
            return Error::os_error("OSERROR", e.to_string());
        }
        let error = mem_guard_common::os_error(&e, None, None);
        Error::os_error(error.code(), error.text())
    })?;
    Ok(bytes)
}

// peer_link.py: def new_control_challenge(self, nc, token)
fn random_hex<const N: usize>() -> Result<String, Error> {
    Ok(crypto::hex(&random_bytes::<N>()?))
}

// peer_link.py: def strict_json(raw)
fn json_error((code, message): (&'static str, String)) -> Error {
    match code {
        "OBJECT_PAIRS_HOOK" => Error::value("duplicate key"),
        "PARSE_CONSTANT" => Error::value(format!("non-finite number {message}")),
        _ => Error::new(code, message),
    }
}

// peer_link.py: def strict_json(raw)
pub fn strict_json(raw: &[u8]) -> Result<Value, Error> {
    json_bytes::decode_with_message(raw, json::LOADS_UNIQUE_FINITE).map_err(json_error)
}

// peer_link.py: def strict_json(raw)
pub fn strict_json_text(text: &str) -> Result<Value, Error> {
    json::decode_with_message(text, json::LOADS_UNIQUE_FINITE, false).map_err(json_error)
}

// peer_link.py: def lan_source(address, allow_loopback=False)
fn private_v4(ip: u32) -> bool {
    let [a, b, c, d] = ip.to_be_bytes();
    matches!(
        (a, b, c),
        (0 | 10 | 127 | 240..=255, _, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 168, _)
            | (192, 0, 2)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    ) || ((a, b, c) == (192, 0, 0) && !matches!(d, 9 | 10))
}

// peer_link.py: def lan_source(address, allow_loopback=False)
pub fn lan_source(address: &str, allow_loopback: bool) -> bool {
    let address = address.split('%').next().expect("first part");
    if address == "::" {
        return false;
    }
    let Some(ip) = ip_address(address) else {
        return false;
    };
    if ip.is_loopback() {
        return allow_loopback;
    }
    match ip {
        IpAddress::V4(ip) => ip != 0 && private_v4(ip),
        IpAddress::V6(ip) if ip >> 32 == 0xffff => ip as u32 != 0 && private_v4(ip as u32),
        IpAddress::V6(ip) => {
            let [a, b, c, _, _, _, _, _] = std::net::Ipv6Addr::from(ip).segments();
            matches!(
                (a,b,c),
                (0x64,0xff9b,1)
                |(0x2001,0xdb8,_)
                |(0x2002,_,_)
                |(0x3fff,0..=0xfff,_)
                |(0xfc00..=0xfdff|0xfe80..=0xfebf,_,_)
            ) || ip >> 64 == 0x0100_0000_0000_0000
                || (a == 0x2001
                    && b < 512
                    && !matches!(b, 3 | 0x20..=0x3f)
                    && (b, c) != (4, 0x112)
                    && !matches!(
                        ip,
                        0x20010001000000000000000000000001 | 0x20010001000000000000000000000002
                    ))
        }
    }
}

// peer_link.py: def directed_broadcasts()
pub(crate) fn resolve_ipv4(host: &str) -> std::io::Result<Vec<Ipv4Addr>> {
    let mut found = Vec::new();
    for address in (host, 0u16).to_socket_addrs()? {
        if let SocketAddr::V4(ip) = address {
            found.push(*ip.ip());
        }
    }
    Ok(found)
}

// peer_link.py: def directed_broadcasts()
pub fn directed_broadcasts(addresses: impl IntoIterator<Item = std::net::Ipv4Addr>) -> Vec<String> {
    let mut targets = vec!["255.255.255.255".into()];
    for ip in addresses {
        if private_v4(ip.into()) && !ip.is_loopback() {
            let broadcast = std::net::Ipv4Addr::from(u32::from(ip) | 255).to_string();
            if !targets.contains(&broadcast) {
                targets.push(broadcast)
            }
        }
    }
    targets
}

// peer_link.py: class NonceCache
pub struct NonceCache {
    ttl: f64,
    limit: usize,
    seen: Mutex<HashMap<String, f64>>,
}

impl NonceCache {
    // peer_link.py: def __init__(self, ttl=2 * CLOCK_WINDOW, limit=4096)
    pub fn new(ttl: f64, limit: usize) -> Self {
        Self {
            ttl,
            limit,
            seen: Mutex::default(),
        }
    }

    // peer_link.py: def fresh(self, nonce, now)
    pub fn fresh(&self, nonce: &str, now: f64) -> bool {
        let mut seen = self.seen.lock().expect("nonce cache");
        if seen.len() >= self.limit {
            seen.retain(|_, t| now - *t < self.ttl);
            if seen.len() >= self.limit {
                return false;
            }
        }
        if seen.get(nonce).is_some_and(|t| now - t < self.ttl) {
            return false;
        }
        seen.insert(nonce.to_owned(), now);
        true
    }
}

// peer_link.py: def read_hello(data)
fn text<'a>(doc: &'a Value, key: &str) -> Option<&'a str> {
    field(doc, key).as_str()
}

// peer_link.py: def read_hello(data)
fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// peer_link.py: def read_hello(data)
pub fn is_uuid(node: &str) -> bool {
    node.len() == 36
        && node.as_bytes()[14] == b'4'
        && matches!(node.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
        && node.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || matches!(b, b'a'..=b'f')
            }
        })
}

// peer_link.py: def make_hello(node, host, name, port, now)
fn rounded(now: f64) -> Value {
    Value::Float(format!("{now:.3}").parse().expect("timestamp"))
}

// peer_link.py: def make_hello(node, host, name, port, now)
pub fn make_hello(
    node: &str,
    host: &str,
    name: impl Into<json::PyStr>,
    port: i64,
    now: f64,
) -> Result<Vec<u8>, Error> {
    try_canonical(&Value::object(vec![
        ("p", Value::string(PROTOCOL)),
        ("node", Value::string(node)),
        ("host", Value::string(host)),
        ("name", Value::String(json::text::take(&name.into(), 64))),
        ("port", Value::integer(port.into())),
        ("ts", rounded(now)),
    ]))
}

// peer_link.py: def read_hello(data)
fn hello_fields(body: &Value) -> Option<(&str, &str, &str, u16)> {
    let node = text(body, "node")?;
    let host = text(body, "host")?;
    let name = text(body, "name")?;
    let Value::Integer(port) = field(body, "port") else {
        return None;
    };
    let port = port.parse::<u16>().ok()?;
    (is_uuid(node)
        && HOST_KINDS.contains(&host)
        && !name.is_empty()
        && json::text::codepoints(name).count() <= 64
        && python_str::text_isprintable(name)
        && port >= 1024)
        .then_some((node, host, name, port))
}

// peer_link.py: def read_hello(data)
pub fn read_hello(data: &[u8]) -> Option<Value> {
    if data.len() > MAX_DATAGRAM || !data.is_ascii() {
        return None;
    }
    let body = strict_json_text(std::str::from_utf8(data).expect("ASCII")).ok()?;
    if text(&body, "p") != Some(PROTOCOL) {
        return None;
    }
    hello_fields(&body)?;
    Some(Value::object(
        ["node", "host", "name", "port"]
            .into_iter()
            .map(|k| (k, field(&body, k).clone()))
            .collect(),
    ))
}
