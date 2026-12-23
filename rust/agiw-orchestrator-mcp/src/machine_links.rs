use crate::bundle_nisi::pure_path;
use crate::fraction::Fraction;
use crate::ip_address::ipv4_from_string;
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, int_in, number, os_error, py_str};
use crate::posix_path::{expanduser, pure};
use crate::py_int::PyInt;
use crate::python_str::{is_word, isalnum, text_isprintable};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const LINK_KINDS: [&str; 3] = ["thunderbolt", "ethernet", "wifi"];
pub const BLOCKED_ADDRESSES: [&str; 2] = ["169.254.9.9", "169.254.171.76"];
pub const RESERVED_PORTS: [u16; 13] = [
    1234, 8080, 8081, 11434, 11435, 4173, 8765, 1235, 1236, 1237, 8767, 18080, 18888,
];
pub const MAX_CALLBACK_THREADS: usize = 12;
static CALLBACK_WORKERS: Mutex<usize> = Mutex::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

type Outcome<T> = Result<T, Error>;
pub type Table = BTreeMap<(String, String), Pair>;
pub type Health = BTreeMap<String, &'static str>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub role: String,
    pub labels: Vec<String>,
    pub bulk_preference: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub kind: String,
    pub source_ip: String,
    pub target_ip: String,
    pub port: u16,
    pub measured_mbps: Value,
    pub capped: bool,
    pub physical_mbps: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub source: Machine,
    pub target: Machine,
    pub links: Vec<Link>,
    pub blocked: BTreeSet<String>,
}

// agiw/machine_links.py: def machine_links_path()
pub fn machine_links_path() -> Outcome<PathBuf> {
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let home = std::env::var_os("HOME")
        .or_else(|| agiw_posix_sys::passwd_home(None))
        .ok_or_else(|| Error {
            code: "RUNTIMEERROR",
            message: "Could not determine home directory.".into(),
        })?;
    machine_links_path_with(platform, home, |name| std::env::var(name).ok())
}

// agiw/machine_links.py: def machine_links_path()
pub fn machine_links_path_with(
    platform: &str,
    home: impl AsRef<Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Outcome<PathBuf> {
    let home = home.as_ref();
    let home = if home.as_os_str().is_empty() {
        Path::new("/")
    } else {
        home
    };
    let var = |key: &str| env(key).filter(|s| !s.is_empty());
    if let Some(path) = var("AGIW_MACHINE_LINKS") {
        let path = pure(&path);
        if !path.starts_with('~') {
            return Ok(path.into());
        }
        let (head, tail) = path.split_once('/').unwrap_or((&path, ""));
        let expanded = if head == "~" {
            home.to_owned()
        } else {
            PathBuf::from(expanduser(head, None))
        };
        if expanded.as_os_str().as_encoded_bytes().starts_with(b"~") {
            return Err(Error {
                code: "RUNTIMEERROR",
                message: "Could not determine home directory.".into(),
            });
        }
        return Ok(pure_path(&expanded.join(tail)));
    }
    let base = match platform {
        "darwin" => home.join("Library/Application Support"),
        "win32" => var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local")),
        _ => var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config")),
    };
    Ok(pure_path(&base.join("AGIW/fleet/machine-links.json")))
}

// agiw/machine_links.py: def _fields(record, required, optional=frozenset())
fn invalid(message: &str) -> Error {
    Error {
        code: "VALUEERROR",
        message: message.into(),
    }
}

// agiw/machine_links.py: def _fields(record, required, optional=frozenset())
fn fields(record: &Value, required: &[&str], optional: &[&str]) -> Outcome<()> {
    if let Value::Object(items) = record {
        if required.iter().all(|key| record.contains_key(key))
            && items.iter().all(|(key, _)| {
                key.as_str().is_some_and(|s| required.contains(&s))
                    || key.as_str().is_some_and(|s| optional.contains(&s))
            })
        {
            return Ok(());
        }
    }
    Err(invalid("Invalid machine links fields"))
}

// agiw/machine_links.py: def _list(value)
fn list(value: &Value) -> Outcome<&[Value]> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(invalid("Expected a machine links list")),
    }
}

// agiw/machine_links.py: def _labels(record)
fn string(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(s)) => s.as_str(),
        _ => None,
    }
}

// agiw/machine_links.py: def _labels(record)
fn labels(record: &Value) -> Outcome<Vec<String>> {
    let Some(items) = record.get("labels") else {
        return Ok(vec![]);
    };
    list(items)?
        .iter()
        .map(|v| {
            string(Some(v))
                .filter(|s| !s.is_empty() && text_isprintable(s))
                .map(String::from)
                .ok_or_else(|| invalid("Invalid machine links label"))
        })
        .collect()
}

// agiw/machine_links.py: def _machine(record)
fn machine(record: &Value) -> Outcome<Machine> {
    fields(record, &["id", "role"], &["labels", "bulk_preference"])?;
    let id = string(record.get("id")).unwrap_or("");
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if id.len() > 64
        || !id.bytes().next().is_some_and(alnum)
        || !id.bytes().all(|c| alnum(c) || matches!(c, b'_' | b'-'))
    {
        return Err(invalid("Invalid machine ID"));
    }
    let role = string(record.get("role")).unwrap_or("");
    let preference = match role {
        "standard" => None,
        "gpu-heavy" => Some("ethernet"),
        _ => return Err(invalid("Invalid machine role")),
    };
    if record
        .get("bulk_preference")
        .is_some_and(|v| *v != preference.map_or(Value::Null, Value::string))
    {
        return Err(invalid("Invalid bulk preference for machine role"));
    }
    Ok(Machine {
        id: id.into(),
        role: role.into(),
        labels: labels(record)?,
        bulk_preference: preference.map(String::from),
    })
}

// agiw/machine_links.py: def _blocked(kind, source, target, labels=())
pub fn blocked(kind: &str, source: &str, target: &str, labels: &[String]) -> bool {
    if kind == "blocked"
        || BLOCKED_ADDRESSES.contains(&source)
        || BLOCKED_ADDRESSES.contains(&target)
    {
        return true;
    }
    let label = labels.join(" ").to_lowercase();
    let usb = label.contains("usb");
    label.contains("kvm")
        || label.match_indices("100").any(|(start, _)| {
            if start > 0 && label.as_bytes()[start - 1].is_ascii_digit() {
                return false;
            }
            let sep = |c| !isalnum(c);
            let rest = label[start + 3..].trim_start_matches(sep);
            rest.strip_prefix("base")
                .is_some_and(|s| s.trim_start_matches(sep).starts_with("tx"))
                || (usb
                    && rest
                        .strip_prefix("mbps")
                        .is_some_and(|s| !s.chars().next().is_some_and(is_word)))
        })
}

// agiw/machine_links.py: def _ipv4(value)
fn ipv4(value: &str) -> Outcome<Ipv4Addr> {
    ipv4_from_string(value)
        .map(Ipv4Addr::from)
        .filter(|address| {
            !address.is_unspecified() && !address.is_multicast() && address.octets()[0] < 240
        })
        .ok_or_else(|| invalid("Expected a literal unicast IPv4 link address"))
}

// agiw/machine_links.py: def _is_documentation_address(address)
fn is_documentation_address(address: Ipv4Addr) -> bool {
    address.is_documentation()
}

// agiw/machine_links.py: def _is_documentation_link(link)
fn is_documentation_link(link: &Link) -> Outcome<bool> {
    let source = ipv4(&link.source_ip)?;
    let target = ipv4(&link.target_ip)?;
    Ok(is_documentation_address(source) || is_documentation_address(target))
}

// agiw/machine_links.py: def _reject_documentation_link(link)
fn reject_documentation_link(link: &Link) -> Outcome<()> {
    if is_documentation_link(link)? {
        return Err(invalid("Documentation-only machine link address"));
    }
    Ok(())
}

// agiw/machine_links.py: def _port(value)
fn port(value: Option<&Value>) -> Outcome<u16> {
    int_in(value, 1, 65535)
        .map(|n| n as u16)
        .filter(|n| !RESERVED_PORTS.contains(n))
        .ok_or_else(|| invalid("Invalid or reserved link service port"))
}

// agiw/machine_links.py: def _valid_timeout(value)
fn valid_timeout(value: &Value) -> Option<f64> {
    number(Some(value)).filter(|v| *v > 0.0 && *v <= 9_223_372_036.0)
}

// agiw/machine_links.py: def _rate(value)
fn rate(value: Option<&Value>) -> Outcome<Value> {
    match value {
        Some(Value::Integer(n)) if !n.starts_with('-') && n != "0" => Ok(Value::Integer(n.clone())),
        Some(Value::Float(n)) if n.is_finite() && *n > 0.0 => Ok(Value::Float(*n)),
        _ => Err(invalid("Expected positive finite Mbps")),
    }
}

// agiw/machine_links.py: def _link(record)
fn link(record: &Value) -> Outcome<(&str, Option<Link>)> {
    fields(
        record,
        &["kind"],
        &[
            "source_ip",
            "target_ip",
            "port",
            "measured_mbps",
            "labels",
            "capped",
            "physical_mbps",
        ],
    )?;
    let kind = string(record.get("kind")).unwrap_or("");
    if !LINK_KINDS.contains(&kind) && kind != "blocked" {
        return Err(invalid("Invalid link kind"));
    }
    let labels = labels(record)?;
    let Value::Bool(capped) = record
        .get("capped")
        .unwrap_or(const { &Value::Bool(false) })
    else {
        return Err(invalid("Invalid link cap flag"));
    };
    let physical_mbps = record
        .get("physical_mbps")
        .map(|v| rate(Some(v)))
        .transpose()?;
    let service_port = record.get("port").map(|v| port(Some(v))).transpose()?;
    let measured = record
        .get("measured_mbps")
        .map(|v| rate(Some(v)))
        .transpose()?;
    let source = string(record.get("source_ip")).unwrap_or("");
    let target = string(record.get("target_ip")).unwrap_or("");
    if blocked(kind, source, target, &labels) {
        return Ok((kind, None));
    }
    Ok((
        kind,
        Some(Link {
            kind: kind.into(),
            source_ip: ipv4(source)?.to_string(),
            target_ip: ipv4(target)?.to_string(),
            port: service_port.ok_or_else(|| invalid("Invalid or reserved link service port"))?,
            measured_mbps: measured.ok_or_else(|| invalid("Expected positive finite Mbps"))?,
            capped: *capped,
            physical_mbps,
        }),
    ))
}

// agiw/machine_links.py: def _pair(record, machines)
fn pair(record: &Value, machines: &BTreeMap<String, Machine>) -> Outcome<Pair> {
    fields(record, &["source", "target", "links"], &[])?;
    let get = |key| string(record.get(key)).and_then(|id| machines.get(id));
    let (source, target) = match (get("source"), get("target")) {
        (Some(s), Some(t)) if s.id != t.id => (s.clone(), t.clone()),
        _ => return Err(invalid("Expected two distinct registered machines")),
    };
    let mut links = BTreeMap::new();
    let mut blocked = BTreeSet::new();
    for entry in list(record.get("links").expect("required"))? {
        let (kind, item) = link(entry)?;
        if links.contains_key(kind) || blocked.contains(kind) {
            return Err(invalid("Duplicate link kind for pair"));
        }
        if let Some(item) = item {
            links.insert(kind, item);
        } else {
            blocked.insert(String::from(kind));
        }
    }
    Ok(Pair {
        source,
        target,
        links: LINK_KINDS
            .iter()
            .filter_map(|kind| links.remove(kind))
            .collect(),
        blocked,
    })
}

// agiw/machine_links.py: def _unique_fields(items)
fn preserve_surrogates(mut text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(r"\ud") && !text.contains(r"\uD") {
        return text.into();
    }
    let unit = |s: &str| {
        let hex = s.strip_prefix('u')?.get(..4)?;
        hex.bytes()
            .all(|c| c.is_ascii_hexdigit())
            .then(|| u16::from_str_radix(hex, 16).expect("hex digits"))
    };
    let mut out = String::with_capacity(text.len());
    while let Some((plain, escaped)) = text.split_once('\\') {
        out.push_str(plain);
        out.push('\\');
        if let Some(rest) = escaped.strip_prefix('\\') {
            out.push('\\');
            text = rest;
            continue;
        }
        let Some(code) = unit(escaped) else {
            text = escaped;
            continue;
        };
        text = &escaped[5..];
        match code {
            0 => out.push_str(r"u0000\u0000"),
            0xd800..=0xdbff
                if matches!(
                    text.strip_prefix('\\').and_then(unit),
                    Some(0xdc00..=0xdfff)
                ) =>
            {
                out.push_str(&escaped[..11]);
                text = &text[6..];
            }
            0xd800..=0xdfff => {
                out.push_str("u0000");
                out.push_str(&escaped[1..5].to_ascii_lowercase());
            }
            _ => out.push_str(&escaped[..5]),
        }
    }
    out.push_str(text);
    out.into()
}

// agiw/machine_links.py: def _unique_fields(items)
fn unique_fields(text: &str) -> Outcome<Value> {
    let text = preserve_surrogates(text);
    json::decode(&text, json::LOADS_UNIQUE).map_err(|code| match code {
        "OBJECT_PAIRS_HOOK" => invalid("Duplicate machine links field"),
        "JSONDECODEERROR" => invalid("Invalid machine links JSON"),
        "VALUEERROR" | "RECURSIONERROR" => Error {
            code,
            message: json::loads_with_message(&text).expect_err("JSON refusal"),
        },
        _ => panic!("unexpected JSON refusal {code}"),
    })
}

// agiw/machine_links.py: def load_machine_links(path=None)
pub fn load_machine_links(path: Option<&Path>) -> Outcome<Table> {
    let default_path;
    let path = match path {
        Some(path) => path,
        None => {
            default_path = machine_links_path()?;
            &default_path
        }
    };
    let raw = std::fs::read(path).map_err(|e| {
        if e.raw_os_error().is_none() && e.kind() == std::io::ErrorKind::InvalidInput {
            return invalid("embedded null byte");
        }
        let error = os_error(&e, Some(filename(path)), None);
        Error {
            code: error.code(),
            message: error.text(),
        }
    })?;
    let text = std::str::from_utf8(&raw).map_err(|_| invalid("Invalid machine links JSON"))?;
    let doc = unique_fields(text)?;
    fields(&doc, &["version", "machines", "pairs"], &[])?;
    if doc.get("version") != Some(&Value::integer(1)) {
        return Err(invalid("Unsupported machine links version"));
    }
    let mut machines = BTreeMap::new();
    for item in list(doc.get("machines").expect("required"))? {
        let machine = machine(item)?;
        if machines.insert(machine.id.clone(), machine).is_some() {
            return Err(invalid("Duplicate machine ID"));
        }
    }
    let mut pairs = Table::new();
    for item in list(doc.get("pairs").expect("required"))? {
        let pair = pair(item, &machines)?;
        if pairs
            .insert((pair.source.id.clone(), pair.target.id.clone()), pair)
            .is_some()
        {
            return Err(invalid("Duplicate machine pair"));
        }
    }
    Ok(pairs)
}

// agiw/machine_links.py: def open_stream(link, *, timeout=2.0)
pub fn open_stream<T>(
    link: &Link,
    timeout: &Value,
    connect: impl FnOnce(SocketAddrV4, f64, SocketAddrV4) -> Outcome<T>,
) -> Outcome<T> {
    if !LINK_KINDS.contains(&link.kind.as_str())
        || blocked(&link.kind, &link.source_ip, &link.target_ip, &[])
    {
        return Err(invalid("Blocked machine link"));
    }
    let seconds = valid_timeout(timeout)
        .ok_or_else(|| invalid("Link timeout must be positive and finite"))?;
    reject_documentation_link(link)?;
    let target = SocketAddrV4::new(
        ipv4(&link.target_ip)?,
        port(Some(&Value::integer(link.port.into())))?,
    );
    let source = SocketAddrV4::new(ipv4(&link.source_ip)?, 0);
    connect(target, seconds, source)
}

// agiw/machine_links.py: def probe(link)
fn probe<T>(
    link: &Link,
    timeout: &Value,
    connect: impl FnOnce(SocketAddrV4, f64, SocketAddrV4) -> Outcome<T>,
) -> Outcome<&'static str> {
    if !matches!(is_documentation_link(link), Ok(false)) {
        return Ok("down");
    }
    match open_stream(link, timeout, connect) {
        Ok(_) => Ok("up"),
        Err(error) => match error.code {
            "OSERROR"
            | "CONNECTIONERROR"
            | "CONNECTIONREFUSEDERROR"
            | "CONNECTIONABORTEDERROR"
            | "CONNECTIONRESETERROR"
            | "TIMEOUTERROR"
            | "PERMISSIONERROR"
            | "BLOCKINGIOERROR"
            | "BROKENPIPEERROR"
            | "INTERRUPTEDERROR"
            | "FILENOTFOUNDERROR"
            | "ISADIRECTORYERROR"
            | "NOTADIRECTORYERROR"
            | "FILEEXISTSERROR"
            | "CHILDPROCESSERROR"
            | "PROCESSLOOKUPERROR"
            | "GAIERROR"
            | "HERROR"
            | "VALUEERROR" => Ok("down"),
            _ => Err(error),
        },
    }
}

// agiw/machine_links.py: def check_health(pair, *, timeout=2.0)
fn link_pool<T>(jobs: impl ExactSizeIterator<Item = T> + Send, run: impl Fn(T) + Sync) {
    let workers = jobs.len().min(LINK_KINDS.len());
    let jobs = Mutex::new(jobs);
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let Some(job) = jobs.lock().expect("link queue").next() else {
                    break;
                };
                run(job);
            });
        }
    });
}

// agiw/machine_links.py: def check_health(pair, *, timeout=2.0)
pub fn check_health<T>(
    pair: &Pair,
    timeout: &Value,
    connect: &(impl Fn(SocketAddrV4, f64, SocketAddrV4) -> Outcome<T> + Sync),
) -> Outcome<Health> {
    valid_timeout(timeout).ok_or_else(|| invalid("Link timeout must be positive and finite"))?;
    let mut health: Health = LINK_KINDS
        .into_iter()
        .map(|kind| (kind.into(), "missing"))
        .collect();
    health.extend(pair.blocked.iter().cloned().map(|kind| (kind, "blocked")));
    let mut states = vec![Ok("down"); pair.links.len()];
    link_pool(pair.links.iter().zip(&mut states), |(link, state)| {
        *state = probe(link, timeout, connect);
    });
    for (link, state) in pair.links.iter().zip(states) {
        health.insert(link.kind.clone(), state?);
    }
    Ok(health)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stream<'a> {
    pub link: &'a Link,
    pub weight: Fraction,
}

// agiw/machine_links.py: def eligible(link)
fn eligible(link: &Link) -> bool {
    matches!(is_documentation_link(link), Ok(false))
        && !blocked(&link.kind, &link.source_ip, &link.target_ip, &[])
}

// agiw/machine_links.py: def pick_streams(pair, health, *, bulk=True)
pub fn pick_streams<'a>(pair: &'a Pair, health: &Health, bulk: bool) -> Vec<Stream<'a>> {
    let mut links: Vec<_> = pair
        .links
        .iter()
        .filter(|link| health.get(&link.kind) == Some(&"up") && eligible(link))
        .collect();
    if bulk {
        if let Some(preference) = &pair.target.bulk_preference {
            if links.iter().any(|link| &link.kind == preference) {
                links.retain(|link| &link.kind == preference);
            }
        }
    }
    let rates: Vec<_> = links
        .iter()
        .map(|link| {
            py_str(Some(&link.measured_mbps))
                .parse::<Fraction>()
                .expect("positive finite rate")
        })
        .collect();
    let total = rates
        .iter()
        .fold(Fraction::from_int(PyInt::from_i128(0)), |sum, rate| {
            sum.add(rate)
        });
    links
        .into_iter()
        .zip(rates)
        .map(|(link, rate)| Stream {
            link,
            weight: rate.div(&total).expect("positive total rate"),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferReport {
    pub health: Health,
    pub bytes_sent: usize,
    pub pending: Vec<ByteRange>,
}

impl TransferReport {
    // agiw/machine_links.py: def complete(self)
    pub fn complete(&self) -> bool {
        self.pending.is_empty()
    }
}

// agiw/machine_links.py: def _split(byte_range, streams)
pub fn split<'a>(byte_range: ByteRange, streams: &[Stream<'a>]) -> Vec<(&'a Link, ByteRange)> {
    let size = PyInt::from_i128(byte_range.size as i128);
    let (mut sizes, remainders): (Vec<usize>, Vec<Fraction>) = streams
        .iter()
        .map(|stream| {
            let denominator = stream.weight.denominator();
            let (whole, remainder) = size.mul(stream.weight.numerator()).divmod(denominator);
            (
                whole.lexeme().parse::<usize>().expect("share fits payload"),
                Fraction::new(remainder, denominator.clone()).expect("positive denominator"),
            )
        })
        .unzip();
    let mut order: Vec<_> = (0..streams.len()).collect();
    order.sort_by(|a, b| remainders[*b].compare(&remainders[*a]));
    for i in order
        .into_iter()
        .take(byte_range.size - sizes.iter().sum::<usize>())
    {
        sizes[i] += 1
    }
    let mut offset = byte_range.offset;
    streams
        .iter()
        .zip(sizes)
        .filter(|(_, size)| *size != 0)
        .map(|(stream, size)| {
            let item = ByteRange { offset, size };
            offset += size;
            (stream.link, item)
        })
        .collect()
}

#[derive(Debug)]
pub enum SendFailure {
    Failed,
    Control(Error),
}

pub trait Sender: Send + Sync + 'static {
    // agiw/machine_links.py: def invoke()
    fn send_range(&self, link: &Link, offset: usize, data: &[u8]) -> Result<(), SendFailure>;
    // agiw/machine_links.py: def finish(outcome)
    fn late_control_error(&self, error: Error);
}

struct Permit;

impl Drop for Permit {
    // agiw/machine_links.py: def bounded_invoke()
    fn drop(&mut self) {
        *CALLBACK_WORKERS.lock().expect("worker count") -= 1;
    }
}

#[derive(PartialEq)]
enum Attempt {
    Sent,
    Failed,
    Busy,
}

// agiw/machine_links.py: def _bounded_send(send_range, link, item, data, timeout)
fn bounded_send(
    sender: &Arc<dyn Sender>,
    link: &Link,
    item: ByteRange,
    data: &Arc<[u8]>,
    timeout: Duration,
) -> Outcome<Attempt> {
    {
        let mut active = CALLBACK_WORKERS.lock().expect("worker count");
        if *active == MAX_CALLBACK_THREADS {
            return Ok(Attempt::Busy);
        }
        *active += 1;
    }
    let permit = Permit;
    let deadline = Instant::now() + timeout;
    let state = Arc::new((Mutex::new(None), Condvar::new()));
    let worker = Arc::clone(&state);
    let sender = Arc::clone(sender);
    let data = Arc::clone(data);
    let link = link.clone();
    thread::Builder::new()
        .name("agiw-link-send".into())
        .spawn(move || {
            let _permit = permit;
            let result = sender.send_range(
                &link,
                item.offset,
                &data[item.offset..item.offset + item.size],
            );
            let (lock, event) = &*worker;
            let mut cell = lock.lock().expect("callback lock");
            if Instant::now() > deadline {
                drop(cell);
                if let Err(SendFailure::Control(error)) = result {
                    sender.late_control_error(error)
                }
            } else {
                *cell = Some(result);
                event.notify_one();
            }
        })
        .expect("start callback");
    let (lock, event) = &*state;
    let mut cell = lock.lock().expect("callback lock");
    while cell.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Attempt::Failed);
        }
        cell = event
            .wait_timeout(cell, remaining)
            .expect("callback wait")
            .0;
    }
    match cell.take().expect("callback finished") {
        Ok(()) => Ok(Attempt::Sent),
        Err(SendFailure::Failed) => Ok(Attempt::Failed),
        Err(SendFailure::Control(error)) => Err(error),
    }
}

struct Batch<'a> {
    link: &'a Link,
    ranges: Vec<ByteRange>,
    result: Outcome<Attempt>,
}

// agiw/machine_links.py: def send_ranges(link, ranges)
fn send_ranges(
    batch: &mut Batch<'_>,
    sender: &Arc<dyn Sender>,
    data: &Arc<[u8]>,
    timeout: Duration,
) {
    for (i, &item) in batch.ranges.iter().enumerate() {
        let result = bounded_send(sender, batch.link, item, data, timeout);
        if result != Ok(Attempt::Sent) {
            batch.result = result;
            batch.ranges.drain(..i);
            return;
        }
    }
    batch.ranges.clear();
}

// agiw/machine_links.py: def _collect_transfer_results(attempts)
fn collect_transfer_results(
    batches: Vec<Batch<'_>>,
    pending: &mut Vec<ByteRange>,
    health: &mut Health,
) -> Outcome<bool> {
    let mut capacity_hit = false;
    for batch in batches {
        match batch.result? {
            Attempt::Sent => continue,
            Attempt::Failed => {
                health.insert(batch.link.kind.clone(), "down");
            }
            Attempt::Busy => capacity_hit = true,
        }
        pending.extend(batch.ranges);
    }
    Ok(capacity_hit)
}

pub struct Options {
    pub bulk: bool,
    pub probe_timeout: Value,
    pub send_timeout: Value,
}

impl Default for Options {
    // agiw/machine_links.py: def transfer(pair, payload, send_range, *, bulk=True, probe_timeout=2.0, send_timeout=30.0)
    fn default() -> Self {
        Self {
            bulk: true,
            probe_timeout: Value::Float(2.0),
            send_timeout: Value::Float(30.0),
        }
    }
}

// agiw/machine_links.py: def transfer(pair, payload, send_range, *, bulk=True, probe_timeout=2.0, send_timeout=30.0)
pub fn transfer<T>(
    pair: &Pair,
    payload: Option<Arc<[u8]>>,
    sender: Arc<dyn Sender>,
    options: &Options,
    connect: &(impl Fn(SocketAddrV4, f64, SocketAddrV4) -> Outcome<T> + Sync),
) -> Outcome<TransferReport> {
    let timeout = valid_timeout(&options.send_timeout)
        .ok_or_else(|| invalid("Send timeout must be positive and finite"))?;
    let timeout = Duration::from_secs_f64(timeout);
    let data = payload.ok_or_else(|| Error {
        code: "TYPEERROR",
        message: "Transfer payload must be immutable bytes".into(),
    })?;
    let mut health = check_health(pair, &options.probe_timeout, connect)?;
    let mut pending = Vec::new();
    if !data.is_empty() {
        pending.push(ByteRange {
            offset: 0,
            size: data.len(),
        })
    }
    while !pending.is_empty() {
        let streams = pick_streams(pair, &health, options.bulk);
        if streams.is_empty() {
            break;
        }
        let mut batches: Vec<Batch<'_>> = Vec::new();
        for item in pending.drain(..) {
            for (link, part) in split(item, &streams) {
                if let Some(batch) = batches.iter_mut().find(|b| b.link == link) {
                    batch.ranges.push(part);
                } else {
                    batches.push(Batch {
                        link,
                        ranges: vec![part],
                        result: Ok(Attempt::Sent),
                    });
                }
            }
        }
        link_pool(batches.iter_mut(), |batch| {
            send_ranges(batch, &sender, &data, timeout);
        });
        let capacity_hit = collect_transfer_results(batches, &mut pending, &mut health)?;
        pending.sort_by_key(|item| item.offset);
        if capacity_hit {
            break;
        }
    }
    Ok(TransferReport {
        health,
        bytes_sent: data.len() - pending.iter().map(|item| item.size).sum::<usize>(),
        pending,
    })
}
