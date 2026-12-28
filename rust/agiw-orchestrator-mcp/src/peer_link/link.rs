use super::client::{self, Request, Response};
use super::crypto::{control_token_id, Keys, Spake};
use super::storage::{self, Pin, TrustStore};
use super::{
    field, hello_fields, iso, lan_source, lower_hex, project_status, read_hello, strict_json, text,
    try_canonical, validate_status, Error, NonceCache, BEACON_PORT, CLOCK_WINDOW, HOST_KINDS,
    MAX_PEERS, PREFIX, PROTOCOL, STATUS_PORT,
};
use crate::eci_fast_check::values::s;
use crate::http::compare_digest;
use crate::json::{self, PyStr, Value};
use crate::python_str;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Condvar, Mutex, MutexGuard,
};
use std::time::{Duration, Instant};
use Value::{Bool, Float, Null};

pub const CONNECTED_WITHIN: f64 = 15.0;
pub const FORGET_AVAILABLE_AFTER: f64 = 60.0;
pub const INVITE_TTL: f64 = 300.0;
pub const INVITE_ATTEMPTS: u8 = 3;
pub const MAX_INBOUND_INVITES: usize = 4;
pub const CONTROL_CHALLENGE_TTL: f64 = 10.0;
pub const MAX_ENDPOINT_CANDIDATES: usize = 4;
pub const SELF_STATUS_DEADLINE: Duration = Duration::from_secs(3);

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type StatusProvider = Arc<dyn Fn() -> Result<Value, Error> + Send + Sync>;
pub type Transport = Arc<dyn Fn(&Request) -> Result<Response, Error> + Send + Sync>;
pub type OnChange = Arc<dyn Fn(&Value) -> Result<(), Error> + Send + Sync>;
type Pins = Arc<BTreeMap<String, Pin>>;
type Endpoint = (String, u16);

pub struct Options {
    pub state_dir: PathBuf,
    pub host: String,
    pub name: PyStr,
    pub status_provider: StatusProvider,
    pub status_port: u16,
    pub beacon_port: u16,
    pub bind: String,
    pub broadcast: Vec<String>,
    pub allow_loopback: bool,
    pub allow_loopback_lan: bool,
    pub clock: Clock,
    pub wall: Clock,
    pub transport: Transport,
    pub on_change: Option<OnChange>,
}

impl Options {
    // peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
    pub fn new(
        state_dir: PathBuf,
        host: &str,
        name: &str,
        status_provider: StatusProvider,
    ) -> Self {
        let start = Instant::now();
        Self {
            state_dir,
            host: host.into(),
            name: name.into(),
            status_provider,
            status_port: STATUS_PORT,
            beacon_port: BEACON_PORT,
            bind: "0.0.0.0".into(),
            broadcast: vec!["255.255.255.255".into()],
            allow_loopback: false,
            allow_loopback_lan: false,
            clock: Arc::new(move || start.elapsed().as_secs_f64()),
            wall: Arc::new(super::wall_time),
            transport: Arc::new(client::http),
            on_change: None,
        }
    }
}

#[derive(Clone)]
struct Identity {
    node: String,
    name: String,
    host: String,
}

impl Identity {
    // peer_link.py: def me(self)
    fn doc(&self) -> Value {
        Value::object(vec![
            ("node", s(&self.node)),
            ("name", s(&self.name)),
            ("host", s(&self.host)),
        ])
    }

    // peer_link.py: def _resolve(self, peer)
    fn matches(&self, peer: &PyStr) -> bool {
        peer == &self.node || peer == &self.name
    }
}

#[derive(Clone, Default)]
struct Seen {
    identity: Option<Identity>,
    endpoint: Option<Endpoint>,
    authenticated: Option<Endpoint>,
    candidates: Vec<Endpoint>,
    last_hello: f64,
}

struct Live {
    status: Value,
    at: Option<f64>,
    error: Value,
}
struct Outbound {
    id: String,
    pin: String,
    expires: f64,
    attempts: u8,
    peer: Identity,
    attempt: Option<String>,
    keys: Option<Keys>,
}
struct Inbound {
    peer: Identity,
    invite: String,
    endpoint: Endpoint,
    expires: f64,
}
struct Completion {
    peer: Identity,
    keys: Keys,
    expires: f64,
    revoked: AtomicBool,
    saved: Mutex<Option<bool>>,
    event: Condvar,
}

#[derive(Default)]
struct State {
    seen: Vec<(String, Seen)>,
    live: HashMap<String, Live>,
    trusted: Option<(Instant, Pins)>,
    nonces: HashMap<String, Arc<NonceCache>>,
    challenges: HashMap<String, (String, f64, String)>,
    outbound: Vec<Outbound>,
    inbound: HashMap<String, Arc<Inbound>>,
    completed: HashMap<String, Arc<Completion>>,
    worker: Option<(std::thread::JoinHandle<()>, Instant, bool)>,
    poll_error: Option<PyStr>,
}

// peer_link.py: class PeerLink
pub struct PeerLink {
    pub node: String,
    pub options: Options,
    pub store: TrustStore,
    state: Mutex<State>,
    writes: Mutex<()>,
}

// peer_link.py: def _resolve(self, peer)
fn lookup(kind: &str, peer: &PyStr) -> Error {
    let name = python_str::repr(&json::text::take(peer, 64));
    Error::new("LOOKUPERROR", format!("no single {kind} matches {name}"))
}

// peer_link.py: def on_start(self, body)
fn invite_id(body: &Value) -> Result<Option<&str>, Error> {
    match field(body, "invite") {
        Value::String(id) => Ok(id.as_str()),
        Value::Array(_) => Err(Error::new("TYPEERROR", "unhashable type: 'list'")),
        Value::Object(_) => Err(Error::new("TYPEERROR", "unhashable type: 'dict'")),
        _ => Ok(None),
    }
}

// peer_link.py: def on_start(self, body)
fn refused(status: u16, message: impl Into<PyStr>) -> (u16, Value) {
    (status, Value::object(vec![("error", s(message))]))
}

// peer_link.py: def _poll_peer(self, node, pin, seen)
fn description(e: &Error) -> PyStr {
    let class = match e.code {
        "VALUEERROR" => "ValueError",
        "PERMISSIONERROR" => "PermissionError",
        "CONNECTIONERROR" => "ConnectionError",
        "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
        "CONNECTIONRESETERROR" => "ConnectionResetError",
        "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
        "TIMEOUTERROR" => "TimeoutError",
        "JSONDECODEERROR" => "JSONDecodeError",
        "UNICODEDECODEERROR" => "UnicodeDecodeError",
        "REMOTEDISCONNECTED" => "RemoteDisconnected",
        "BADSTATUSLINE" => "BadStatusLine",
        "BROKENPIPEERROR" => "BrokenPipeError",
        "OSERROR" => "OSError",
        "INCOMPLETEREAD" => "IncompleteRead",
        "HTTPEXCEPTION" => "HTTPException",
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "RUNTIMEERROR" => "RuntimeError",
        code => code,
    };
    (PyStr::from(class) + ": " + &e.message).slice(0, 200)
}

impl PeerLink {
    // peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
    pub fn new(options: Options) -> Result<Self, Error> {
        Self::initialize(options)
    }

    // peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
    pub fn offline(mut options: Options) -> Result<Self, Error> {
        options.bind = "127.0.0.1".into();
        options.broadcast.clear();
        options.allow_loopback = true;
        options.status_port = 0;
        options.beacon_port = 0;
        options.transport = Arc::new(|_| Err(Error::new("CONNECTIONERROR", "offline")));
        Self::initialize(options)
    }

    // peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
    pub(super) fn initialize(mut options: Options) -> Result<Self, Error> {
        if !HOST_KINDS.contains(&options.host.as_str()) {
            return Err(Error::value(format!(
                "host must be one of {}",
                HOST_KINDS.join(", ")
            )));
        }
        let node = storage::load_identity(&options.state_dir)?;
        storage::load_control_token(&options.state_dir)?;
        let store = TrustStore::new(&options.state_dir);
        options.name = json::text::take(&options.name, 64);
        options.allow_loopback_lan = options.allow_loopback;
        Ok(Self {
            node,
            options,
            store,
            state: Mutex::default(),
            writes: Mutex::default(),
        })
    }

    // peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
    fn lock(&self) -> MutexGuard<'_, State> {
        // Pairing transactions share this lock. Never resume a partial update.
        self.state.lock().unwrap_or_else(|_| std::process::exit(1))
    }

    // peer_link.py: def control_token(self)
    pub fn control_token(&self) -> Result<String, Error> {
        storage::load_control_token(&self.options.state_dir)
    }

    // peer_link.py: def current_control_token(self)
    pub fn current_control_token(&self) -> Option<String> {
        self.control_token().ok()
    }

    // peer_link.py: def new_control_challenge(self, nc, token)
    pub fn new_control_challenge(&self, nc: &str, token: &str) -> Result<Option<String>, Error> {
        let now = (self.options.clock)();
        let mut state = self.lock();
        state.challenges.retain(|_, v| v.1 > now);
        if state.challenges.len() >= 64 {
            return Ok(None);
        }
        let ns = super::random_hex::<16>()?;
        state.challenges.insert(
            ns.clone(),
            (
                nc.to_owned(),
                now + CONTROL_CHALLENGE_TTL,
                control_token_id(token),
            ),
        );
        Ok(Some(ns))
    }

    // peer_link.py: def take_control_challenge(self, ns)
    pub fn take_control_challenge(&self, ns: &str) -> Option<(String, String)> {
        let (nc, expires, issued) = self.lock().challenges.remove(ns)?;
        (expires > (self.options.clock)()).then_some((nc, issued))
    }

    // peer_link.py: def nonces_for(self, node)
    pub fn nonces_for(&self, node: &str) -> Arc<NonceCache> {
        self.lock()
            .nonces
            .entry(node.to_owned())
            .or_insert_with(|| Arc::new(NonceCache::new(CLOCK_WINDOW * 2.0, 512)))
            .clone()
    }

    // peer_link.py: def me(self)
    pub fn me(&self) -> Value {
        Value::object(vec![
            ("node", s(&self.node)),
            ("name", Value::string(&self.options.name)),
            ("host", s(&self.options.host)),
        ])
    }

    // peer_link.py: def trusted(self)
    fn pins(&self, state: &mut State) -> Result<Pins, Error> {
        if let Some((at, pins)) = &state.trusted {
            if at.elapsed() <= Duration::from_secs(1) {
                return Ok(pins.clone());
            }
        }
        let at = Instant::now();
        let pins = Arc::new(self.store.load()?);
        state.trusted = Some((at, pins.clone()));
        Ok(pins)
    }

    // peer_link.py: def trusted(self)
    pub fn try_trusted(&self) -> Result<Pins, Error> {
        self.pins(&mut self.lock())
    }

    // peer_link.py: def _invalidate(self)
    pub fn invalidate(&self) {
        self.lock().trusted = None
    }

    // peer_link.py: def handle_datagram(self, data, address)
    pub fn handle_datagram(&self, data: &[u8], address: &str) {
        let _ = self.try_handle_datagram(data, address);
    }

    // peer_link.py: def handle_datagram(self, data, address)
    pub fn try_handle_datagram(&self, data: &[u8], address: &str) -> Result<(), Error> {
        if !lan_source(address, self.options.allow_loopback) {
            return Ok(());
        }
        let Some(hello) = read_hello(data) else {
            return Ok(());
        };
        let (node, host, name, port) = hello_fields(&hello).expect("valid hello");
        if node == self.node {
            return Ok(());
        }
        let now = (self.options.clock)();
        let mut state = self.lock();
        let pins = self.pins(&mut state)?;
        let seen = &mut state.seen;
        let i = match seen.iter().position(|(n, _)| n == node) {
            Some(i) => i,
            None => {
                if seen.len() >= MAX_PEERS {
                    let Some((i, _)) = seen
                        .iter()
                        .enumerate()
                        .filter(|(_, (n, _))| !pins.contains_key(n))
                        .min_by(|(_, a), (_, b)| a.1.last_hello.total_cmp(&b.1.last_hello))
                    else {
                        return Ok(());
                    };
                    seen.remove(i);
                }
                seen.push((node.to_owned(), Seen::default()));
                seen.len() - 1
            }
        };
        let seen = &mut seen[i].1;
        seen.last_hello = now;
        let endpoint = (address.to_string(), port);
        if pins.contains_key(node) {
            if seen.endpoint.as_ref() != Some(&endpoint) && !seen.candidates.contains(&endpoint) {
                seen.candidates.push(endpoint);
                if seen.candidates.len() > MAX_ENDPOINT_CANDIDATES {
                    seen.candidates.remove(0);
                }
            }
        } else {
            seen.identity = Some(Identity {
                node: node.into(),
                name: name.into(),
                host: host.into(),
            });
            seen.endpoint = Some(endpoint);
        }
        Ok(())
    }

    // peer_link.py: def _announce(self)
    pub fn announce_targets(&self) -> Vec<String> {
        let mut state = self.lock();
        if state.seen.is_empty() {
            return self.options.broadcast.clone();
        }
        let pins = match self.pins(&mut state) {
            Ok(pins) => pins,
            Err(error) => {
                state.poll_error =
                    Some(format!("announce: {}", crate::cli::exception_name(error.code)).into());
                return self.options.broadcast.clone();
            }
        };
        let unicast = state
            .seen
            .iter()
            .filter(|(n, _)| pins.contains_key(n))
            .filter_map(|(_, v)| v.endpoint.as_ref().map(|e| e.0.clone()))
            .collect::<BTreeSet<_>>();
        self.options
            .broadcast
            .iter()
            .cloned()
            .chain(unicast)
            .collect()
    }

    // peer_link.py: def poll_once(self)
    pub fn poll_once(self: &Arc<Self>) -> Result<(), Error> {
        let now = (self.options.clock)();
        let targets = {
            let mut state = self.lock();
            let pins = self.pins(&mut state)?;
            state.seen.retain(|(n, v)| {
                pins.contains_key(n) || now - v.last_hello <= FORGET_AVAILABLE_AFTER
            });
            state.outbound.retain(|v| now <= v.expires);
            state.inbound.retain(|_, v| now <= v.expires);
            state
                .seen
                .iter()
                .filter_map(|(n, v)| Some((pins.get(n)?.clone(), v.clone())))
                .collect::<Vec<_>>()
        };
        let (tx, rx) = mpsc::channel::<()>();
        for (pin, seen) in targets {
            let link = self.clone();
            let done = tx.clone();
            std::thread::Builder::new()
                .stack_size(crate::http::THREAD_STACK)
                .spawn(move || {
                    let node = pin.node.clone();
                    if crate::catch_panic(|| link.poll_peer(pin, seen)).is_err() {
                        link.lock().live.remove(&node);
                    }
                    drop(done)
                })
                .map_err(|_| Error::new("RUNTIMEERROR", "can't start new thread"))?;
        }
        drop(tx);
        let _ = rx.recv_timeout(Duration::from_secs(21));
        if let Some(change) = &self.options.on_change {
            change(&self.snapshot(false)?)?
        }
        Ok(())
    }

    // peer_link.py: def _poll(self)
    pub fn record_poll_error(&self, error: Error) {
        self.lock().poll_error = Some(description(&error))
    }

    pub(super) fn worker_failed(&self, name: &str) {
        let mut state = self.lock();
        if name == "_poll" {
            state.live.clear();
        }
        state.poll_error = Some(format!("{name}: worker failed").into());
    }

    // peer_link.py: def _poll_peer(self, node, pin, seen)
    fn poll_peer(&self, pin: Pin, seen: Seen) -> Result<(), Error> {
        let mut tries = Vec::new();
        for endpoint in seen
            .endpoint
            .into_iter()
            .chain(seen.authenticated)
            .chain(seen.candidates)
        {
            if !tries.contains(&endpoint) {
                tries.push(endpoint)
            }
        }
        let mut live = Live {
            status: Null,
            at: None,
            error: s("no known endpoint"),
        };
        let mut adopted = None;
        for (address, port) in tries {
            match client::fetch_status(
                &pin.key,
                &self.node,
                (&address, port),
                (&pin.node, &pin.host),
                (self.options.wall)(),
                &*self.options.transport,
                &*self.options.wall,
            ) {
                Ok(status) => {
                    live = Live {
                        status,
                        at: Some((self.options.clock)()),
                        error: Null,
                    };
                    adopted = Some((address, port));
                    break;
                }
                Err(error) => live.error = Value::string(description(&error)),
            }
        }
        let mut state = self.lock();
        if self
            .pins(&mut state)?
            .get(&pin.node)
            .is_none_or(|p| !compare_digest(&p.key, &pin.key))
        {
            return Ok(());
        }
        if let (Some(ep), Some((_, seen))) =
            (adopted, state.seen.iter_mut().find(|(n, _)| *n == pin.node))
        {
            seen.candidates.retain(|v| *v != ep);
            seen.endpoint = Some(ep.clone());
            seen.authenticated = Some(ep);
        }
        state.live.insert(pin.node, live);
        Ok(())
    }

    // peer_link.py: def _bounded_self_status(self)
    pub fn bounded_self_status(&self) -> Value {
        self.try_bounded_self_status().unwrap_or_else(|_| {
            Value::object(vec![
                ("error", s("local status unavailable or invalid")),
                ("code", s("unavailable")),
            ])
        })
    }

    // peer_link.py: def _bounded_self_status(self)
    pub(super) fn try_bounded_self_status(&self) -> Result<Value, Error> {
        let error =
            |msg: &str, code: &str| Value::object(vec![("error", s(msg)), ("code", s(code))]);
        let timeout = || error("local status timed out", "timeout");
        let (tx, rx) = mpsc::channel();
        let id = {
            let mut state = self.lock();
            if let Some((worker, at, expired)) = &state.worker {
                if !worker.is_finished() {
                    return Ok(if !expired && at.elapsed() < SELF_STATUS_DEADLINE {
                        error("local status read in progress", "busy")
                    } else {
                        timeout()
                    });
                }
            }
            let provider = self.options.status_provider.clone();
            let wall = self.options.wall.clone();
            let host = self.options.host.clone();
            let started = Instant::now();
            let worker = std::thread::Builder::new()
                .stack_size(crate::http::THREAD_STACK)
                .spawn(move || {
                    let answer = provider().and_then(|doc| {
                        validate_status(&doc, &host, Some(wall())).and_then(project_status)
                    });
                    drop(tx.send(answer));
                })
                .map_err(|_| Error::new("RUNTIMEERROR", "can't start new thread"))?;
            let id = worker.thread().id();
            state.worker = Some((worker, started, false));
            id
        };
        let result = rx.recv_timeout(SELF_STATUS_DEADLINE);
        let mut state = self.lock();
        if let Some((worker, _, expired)) = &mut state.worker {
            if worker.thread().id() == id {
                if result.is_err() {
                    *expired = true
                } else {
                    state.worker = None
                }
            }
        }
        Ok(match result {
            Ok(Ok(doc)) => doc,
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                error("local status unavailable or invalid", "unavailable")
            }
            Err(mpsc::RecvTimeoutError::Timeout) => timeout(),
        })
    }

    // peer_link.py: def snapshot(self, *, include_self_status=False)
    pub fn snapshot(&self, include_self_status: bool) -> Result<Value, Error> {
        let now = (self.options.clock)();
        let mut state = self.lock();
        let pins = self.pins(&mut state)?;
        let nodes = state
            .seen
            .iter()
            .map(|(n, _)| n)
            .chain(pins.keys())
            .collect::<BTreeSet<_>>();
        let mut rows = vec![];
        for node in nodes {
            let seen = state.seen.iter().find(|(n, _)| n == node).map(|(_, v)| v);
            let pin = pins.get(node);
            let live = state.live.get(node);
            let identity = seen.and_then(|v| v.identity.as_ref());
            let name = pin.map_or_else(
                || identity.map_or(Null, |i| s(&i.name)),
                |p| field(&p.record, "name").clone(),
            );
            let host = pin.map_or_else(|| identity.map_or(Null, |i| s(&i.host)), |p| s(&p.host));
            let address = seen
                .and_then(|v| v.endpoint.as_ref())
                .map_or(Null, |ep| s(&ep.0));
            let good = live.and_then(|l| l.at);
            let status = if pin.is_none() {
                "available"
            } else if good.is_some_and(|at| now - at <= CONNECTED_WITHIN) {
                "connected"
            } else if seen.is_none_or(|v| now - v.last_hello > FORGET_AVAILABLE_AFTER) {
                "offline"
            } else if good.is_some() {
                "stale"
            } else {
                "connecting"
            };
            rows.push(Value::object(vec![
                ("node", s(node)),
                ("name", name),
                ("host", host),
                ("paired", Bool(pin.is_some())),
                ("address", address),
                ("lastHello", seen.map_or(Null, |v| Float(v.last_hello))),
                ("error", pin.and(live).map_or(Null, |v| v.error.clone())),
                (
                    "status",
                    live.filter(|_| status == "connected")
                        .map_or(Null, |v| v.status.clone()),
                ),
                ("inviteWaiting", Bool(state.inbound.contains_key(node))),
                ("state", s(status)),
            ]));
        }
        let outbound = state
            .outbound
            .iter()
            .map(|v| {
                Value::object(vec![
                    ("peer", s(&v.peer.node)),
                    ("name", s(&v.peer.name)),
                    ("expires", Float(v.expires)),
                ])
            })
            .collect();
        let poll_error = state.poll_error.as_ref().map_or(Null, s);
        drop(state);
        let mut result = Value::object(vec![
            ("schemaVersion", Value::integer(1)),
            ("protocol", s(PROTOCOL)),
            ("observedAt", Value::string(iso((self.options.wall)())?)),
            ("self", self.me()),
            ("peers", Value::Array(rows)),
            ("invitesShowingPin", Value::Array(outbound)),
            ("pollError", poll_error),
            (
                "quarantined",
                Value::Array(
                    self.store
                        .quarantined()
                        .into_iter()
                        .map(Value::string)
                        .collect(),
                ),
            ),
        ]);
        if include_self_status {
            result.set("selfStatus", self.try_bounded_self_status()?)
        }
        Ok(result)
    }
}

// peer_link.py: def invite(self, peer)
fn random_pin() -> Result<String, Error> {
    loop {
        let bytes = super::random_bytes::<3>()?;
        let n = u32::from_be_bytes([0, bytes[0] & 15, bytes[1], bytes[2]]);
        if n < 1_000_000 {
            return Ok(format!("{n:06}"));
        }
    }
}

// peer_link.py: def accept(self, peer, pin)
fn same(doc: &Value, key: &str, want: &str) -> bool {
    compare_digest(text(doc, key).unwrap_or("").as_bytes(), want.as_bytes())
}

impl PeerLink {
    #[cfg(test)]
    // peer_link.py: def _resolve(self, peer)
    pub(super) fn fixture_peer(&self, name: &str) {
        let identity = Identity {
            node: name.into(),
            name: name.into(),
            host: "mac".into(),
        };
        self.lock().seen.push((
            name.into(),
            Seen {
                identity: Some(identity),
                endpoint: Some(("127.0.0.1".into(), 0)),
                ..Seen::default()
            },
        ));
    }

    // peer_link.py: def _resolve(self, peer)
    fn resolve(&self, state: &mut State, peer: &PyStr) -> Result<(Identity, Endpoint), Error> {
        let mut found = state
            .seen
            .iter()
            .filter(|(n, v)| peer == n || v.identity.as_ref().is_some_and(|i| peer == &i.name));
        let Some((node, v)) = found.next().filter(|_| found.next().is_none()) else {
            return Err(lookup("discovered machine", peer));
        };
        let node = node.clone();
        let resolved = v.identity.clone().zip(v.endpoint.clone());
        if self.pins(state)?.contains_key(&node) {
            return Err(Error::value("already paired; unpair first to pair again"));
        }
        resolved.ok_or_else(|| Error::new("KEYERROR", "'name'"))
    }

    // peer_link.py: def invite(self, peer)
    fn post(
        &self,
        endpoint: &Endpoint,
        operation: &str,
        doc: &Value,
        limit: usize,
    ) -> Result<Response, Error> {
        (self.options.transport)(&Request {
            address: endpoint.0.clone(),
            port: endpoint.1,
            method: "POST".into(),
            path: format!("{PREFIX}/pair/{operation}"),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: try_canonical(doc)?,
            limit,
        })
    }

    // peer_link.py: def invite(self, peer)
    pub fn invite(&self, peer: impl Into<PyStr>) -> Result<Value, Error> {
        let (endpoint, name, id, pin) = {
            let mut state = self.lock();
            let (peer, endpoint) = self.resolve(&mut state, &peer.into())?;
            let name = peer.name.clone();
            let pin = random_pin()?;
            let id = super::random_hex::<16>()?;
            state.outbound.retain(|v| v.peer.node != peer.node);
            state.outbound.push(Outbound {
                id: id.clone(),
                pin: pin.clone(),
                expires: (self.options.clock)() + INVITE_TTL,
                attempts: 0,
                peer,
                attempt: None,
                keys: None,
            });
            (endpoint, name, id, pin)
        };
        let mut notify = self.me();
        notify.set("invite", s(&id));
        notify.set("port", Value::integer(self.options.status_port.into()));
        let notice = self.post(&endpoint, "notify", &notify, 512);
        if !matches!(&notice, Ok(response) if response.status == 200) {
            self.lock().outbound.retain(|v| v.id != id);
            let status = notice?.status;
            return Err(Error::new(
                "CONNECTIONERROR",
                format!("{name} did not accept the invite notice ({status})"),
            ));
        }
        Ok(Value::object(vec![
            ("pin", s(&pin)),
            ("peer", s(&name)),
            ("expiresInSeconds", Value::integer(INVITE_TTL as i128)),
            (
                "say",
                Value::string(format!("Type {pin} on {name} within 5 minutes.")),
            ),
        ]))
    }

    // peer_link.py: def on_start(self, body)
    pub fn on_start(&self, body: &Value) -> Result<(u16, Value), Error> {
        let Some(id) = invite_id(body)? else {
            return Ok(refused(404, "no such invite"));
        };
        self.on_start_id(body, id)
    }

    // peer_link.py: def on_start(self, body)
    fn on_start_id(&self, body: &Value, id: &str) -> Result<(u16, Value), Error> {
        let (attempt, spake) = {
            let mut state = self.lock();
            let Some(i) = state.outbound.iter().position(|v| v.id == id) else {
                return Ok(refused(404, "no such invite"));
            };
            let record = &mut state.outbound[i];
            let joiner = &record.peer;
            if (self.options.clock)() > record.expires
                || text(body, "node") != Some(&joiner.node)
                || text(body, "host") != Some(&joiner.host)
                || text(body, "name") != Some(&joiner.name)
            {
                return Ok(refused(404, "no such invite"));
            }
            record.attempts += 1;
            if record.attempts > INVITE_ATTEMPTS {
                state.outbound.remove(i);
                return Ok(refused(410, "too many attempts; invite cancelled"));
            }
            let attempt = super::random_hex::<16>()?;
            record.attempt = Some(attempt.clone());
            record.keys = None;
            (
                attempt,
                Spake::new("inviter", &record.pin, &self.me(), &joiner.doc(), id)?,
            )
        };
        let Ok(keys) = spake.finish(field(body, "x")) else {
            return Ok(refused(400, "bad exchange"));
        };
        let mut state = self.lock();
        let Some(record) = state.outbound.iter_mut().find(|v| {
            v.id == id
                && v.attempt.as_ref() == Some(&attempt)
                && (self.options.clock)() <= v.expires
        }) else {
            return Ok(refused(
                409,
                "invite was cancelled or superseded by a newer attempt",
            ));
        };
        let result = Value::object(vec![
            ("y", s(&spake.public)),
            ("confirm", s(&keys.inviter_confirm)),
            ("attempt", s(&attempt)),
        ]);
        record.keys = Some(keys);
        Ok((200, result))
    }

    // peer_link.py: def _pairing_current(self, done)
    fn pairing_current(&self, done: &Completion) -> Result<bool, Error> {
        let mut state = self.lock();
        let pins = self.pins(&mut state)?;
        Ok(!done.revoked.load(Ordering::Acquire)
            && (self.options.clock)() <= done.expires
            && *done.saved.lock().expect("save") == Some(true)
            && pins
                .get(&done.peer.node)
                .is_some_and(|p| compare_digest(&p.key, &done.keys.link)))
    }

    // peer_link.py: def _discard_revoked_save(self, node, key)
    fn discard_revoked_save(&self, node: &str, key: &[u8]) -> Result<(), Error> {
        let _writes = self.writes.lock().expect("trust save");
        if self
            .store
            .load()?
            .get(node)
            .is_some_and(|p| compare_digest(&p.key, key))
        {
            self.store.remove(node)?;
        }
        Ok(())
    }

    // peer_link.py: def on_finish(self, body)
    fn save(&self, id: &str, done: &Arc<Completion>) -> Result<(), Error> {
        let peer = &done.peer;
        let revoked = || {
            Error::new(
                "PERMISSIONERROR",
                "pairing was revoked before it could be saved",
            )
        };
        {
            let _writes = self.writes.lock().expect("trust save");
            if done.revoked.load(Ordering::Acquire) {
                return Err(revoked());
            }
            self.store
                .pin(&peer.node, &peer.name, &peer.host, &done.keys.link)?;
        }
        let mut state = self.lock();
        state.trusted = None;
        if state
            .completed
            .get(id)
            .is_none_or(|entry| !Arc::ptr_eq(entry, done))
            || done.revoked.load(Ordering::Acquire)
        {
            self.discard_revoked_save(&peer.node, &done.keys.link)?;
            return Err(revoked());
        }
        Ok(())
    }

    // peer_link.py: def on_finish(self, body)
    pub fn on_finish(&self, body: &Value) -> Result<(u16, Value), Error> {
        let Some(id) = invite_id(body)? else {
            return Ok(refused(404, "no such invite"));
        };
        self.on_finish_id(body, id)
    }

    // peer_link.py: def on_finish(self, body)
    fn on_finish_id(&self, body: &Value, id: &str) -> Result<(u16, Value), Error> {
        let (done, retry) = {
            let mut state = self.lock();
            if let Some(done) = state.completed.get(id) {
                (done.clone(), true)
            } else {
                let Some(i) = state.outbound.iter().position(|v| {
                    v.id == id
                        && v.keys.is_some()
                        && (self.options.clock)() <= v.expires
                        && text(body, "attempt") == v.attempt.as_deref()
                }) else {
                    return Ok(refused(404, "no such invite"));
                };
                let keys = state.outbound[i].keys.take().expect("exchange keys");
                if !same(body, "confirm", &keys.joiner_confirm) {
                    return Ok(refused(403, "wrong PIN"));
                }
                let peer = state.outbound.remove(i).peer;
                let now = (self.options.clock)();
                state.completed.retain(|_, v| now <= v.expires);
                let done = Arc::new(Completion {
                    peer,
                    keys,
                    expires: now + INVITE_TTL,
                    revoked: AtomicBool::new(false),
                    saved: Mutex::new(None),
                    event: Condvar::new(),
                });
                state.completed.insert(id.to_owned(), done.clone());
                (done, false)
            }
        };
        if retry {
            if !same(body, "confirm", &done.keys.joiner_confirm) {
                return Ok(refused(403, "wrong PIN"));
            }
            drop(
                done.event
                    .wait_timeout_while(
                        done.saved.lock().expect("save"),
                        Duration::from_secs(5),
                        |saved| saved.is_none(),
                    )
                    .expect("wait for save"),
            );
        } else {
            let saved = self.save(id, &done);
            *done.saved.lock().expect("save") = Some(saved.is_ok());
            done.event.notify_all();
            if let Err(e) = saved {
                if matches!(e.code, "PERMISSIONERROR" | "LOOSESECRET") {
                    return Ok(refused(409, &e.message));
                }
                return Err(e);
            }
        }
        Ok(if self.pairing_current(&done)? {
            (
                200,
                Value::object(vec![
                    ("paired", Bool(true)),
                    ("ack", s(&done.keys.finish_ack)),
                ]),
            )
        } else {
            refused(409, "pairing could not be saved on the inviting machine")
        })
    }

    // peer_link.py: def on_notify(self, body, address)
    pub fn on_notify(&self, body: &Value, address: &str) -> (u16, Value) {
        let Some((node, host, name, port)) = hello_fields(body) else {
            return refused(400, "bad invite");
        };
        let invite = text(body, "invite").unwrap_or("");
        if node == self.node || !lower_hex(invite, 32) {
            return refused(400, "bad invite");
        }
        let mut state = self.lock();
        let now = (self.options.clock)();
        state.inbound.retain(|_, v| now <= v.expires);
        let Some((_, seen)) = state.seen.iter().find(|(n, v)| {
            n == node
                && v.endpoint.as_ref().is_some_and(|e| e.0 == address)
                && now - v.last_hello <= FORGET_AVAILABLE_AFTER
        }) else {
            return refused(403, "invite from a machine this one has not discovered");
        };
        if seen
            .identity
            .as_ref()
            .is_none_or(|id| id.name != name || id.host != host)
        {
            return refused(403, "invite does not match the machine this one discovered");
        }
        if !state.inbound.contains_key(node) && state.inbound.len() >= MAX_INBOUND_INVITES {
            return refused(429, "too many pending invites");
        }
        state.inbound.insert(
            node.into(),
            Arc::new(Inbound {
                peer: Identity {
                    node: node.into(),
                    host: host.into(),
                    name: name.into(),
                },
                invite: invite.into(),
                endpoint: (address.into(), port),
                expires: (self.options.clock)() + INVITE_TTL,
            }),
        );
        (200, Value::object(vec![("waiting", Bool(true))]))
    }

    // peer_link.py: def accept(self, peer, pin)
    pub fn accept(&self, peer: impl Into<PyStr>, pin: impl Into<PyStr>) -> Result<Value, Error> {
        let peer = peer.into();
        let pin = pin.into();
        let pin = pin
            .as_str()
            .filter(|s| {
                s.chars().count() == 6 && s.chars().all(|c| python_str::decimal_value(c).is_some())
            })
            .ok_or_else(|| Error::value("the PIN is six digits"))?;
        let pending = {
            let state = self.lock();
            let mut choices = state
                .inbound
                .values()
                .filter(|v| v.peer.matches(&peer) || (peer.is_empty() && state.inbound.len() == 1));
            choices
                .next()
                .filter(|_| choices.next().is_none())
                .cloned()
                .ok_or_else(|| lookup("pending invite", &peer))?
        };
        let name = &pending.peer.name;
        let node = &pending.peer.node;
        if self.store.load()?.contains_key(node) {
            self.invalidate();
            return Err(Error::new(
                "PERMISSIONERROR",
                format!("already paired on this machine. Run `agiw unpair {node}` here, then request a new invite"),
            ));
        }
        let spake = Spake::new(
            "joiner",
            pin,
            &pending.peer.doc(),
            &self.me(),
            &pending.invite,
        )?;
        let mut start = self.me();
        start.set("invite", s(&pending.invite));
        start.set("x", s(&spake.public));
        let response = self.post(&pending.endpoint, "start", &start, 2048)?;
        if response.status != 200 {
            return Err(Error::new(
                "CONNECTIONERROR",
                format!("{name} refused the pairing ({})", response.status),
            ));
        }
        let reply = strict_json(&response.body)?;
        if !matches!(reply, Value::Object(_)) {
            return Err(Error::new(
                "ATTRIBUTEERROR",
                format!(
                    "'{}' object has no attribute 'get'",
                    crate::inference_stats::type_name(&reply)
                ),
            ));
        }
        let keys = spake.finish(field(&reply, "y"))?;
        let valid = same(&reply, "confirm", &keys.inviter_confirm);
        let finish = Value::object(vec![
            ("invite", s(&pending.invite)),
            ("attempt", field(&reply, "attempt").clone()),
            ("confirm", s(if valid { &keys.joiner_confirm } else { "0" })),
        ]);
        let send = || self.post(&pending.endpoint, "finish", &finish, 512);
        if !valid {
            send()?;
            return Err(Error::new(
                "PERMISSIONERROR",
                "wrong PIN (or not the machine that showed it); try again",
            ));
        }
        let mut status = None;
        let mut ack = false;
        for _ in 0..3 {
            let Ok(response) = send() else { continue };
            status = Some(response.status);
            if response.status == 200 {
                let Ok(doc @ Value::Object(_)) = strict_json(&response.body) else {
                    continue;
                };
                ack = same(&doc, "ack", &keys.finish_ack);
            }
            break;
        }
        if status != Some(200) {
            let status = status.map_or_else(|| "None".to_owned(), |v| v.to_string());
            return Err(Error::new(
                "CONNECTIONERROR",
                format!("{name} did not confirm the pairing ({status})"),
            ));
        }
        if !ack {
            return Err(Error::new(
                "PERMISSIONERROR",
                format!("{name}'s confirmation was not authentic; nothing was paired"),
            ));
        }
        let mut state = self.lock();
        if state
            .inbound
            .get(node)
            .is_none_or(|v| !Arc::ptr_eq(v, &pending))
            || (self.options.clock)() > pending.expires
        {
            return Err(Error::new(
                "PERMISSIONERROR",
                "pairing was revoked or expired before it could be saved",
            ));
        }
        state.inbound.remove(node);
        let _writes = self.writes.lock().expect("trust save");
        self.store.pin(node, name, &pending.peer.host, &keys.link)?;
        state.trusted = None;
        if !state.seen.iter().any(|(n, _)| n == node) {
            state.seen.push((
                node.clone(),
                Seen {
                    identity: Some(pending.peer.clone()),
                    endpoint: Some(pending.endpoint.clone()),
                    last_hello: (self.options.clock)(),
                    ..Default::default()
                },
            ))
        }
        Ok(Value::object(vec![
            ("paired", Bool(true)),
            ("peer", s(name)),
        ]))
    }

    // peer_link.py: def _cancel_pending(self, peer)
    fn cancel_pending(state: &State, peer: &PyStr) -> BTreeSet<String> {
        state
            .inbound
            .values()
            .map(|v| &v.peer)
            .chain(state.outbound.iter().map(|v| &v.peer))
            .chain(state.completed.values().map(|v| &v.peer))
            .filter(|v| v.matches(peer))
            .map(|v| v.node.clone())
            .collect()
    }

    // peer_link.py: def unpair(self, peer)
    pub fn unpair(&self, peer: impl Into<PyStr>) -> Result<Value, Error> {
        let peer = peer.into();
        let mut state = self.lock();
        let mut nodes = self
            .pins(&mut state)?
            .iter()
            .filter(|(n, v)| peer == **n || field(&v.record, "name").as_pystr() == Some(&peer))
            .map(|(n, _)| n.clone())
            .collect::<BTreeSet<_>>();
        for done in state.completed.values() {
            if done.peer.matches(&peer) && done.saved.lock().expect("save").is_none() {
                nodes.insert(done.peer.node.clone());
            }
        }
        let cancel = nodes.is_empty();
        if cancel {
            nodes = Self::cancel_pending(&state, &peer);
        }
        if nodes.len() != 1 {
            return Err(lookup("paired machine", &peer));
        }
        let node = nodes.pop_first().expect("one node");
        for done in state.completed.values().filter(|v| v.peer.node == node) {
            done.revoked.store(true, Ordering::Release);
        }
        if !cancel {
            let _writes = self.writes.lock().expect("trust save");
            self.store.remove(&node)?;
            state.trusted = None;
            state.live.remove(&node);
        }
        state.inbound.remove(&node);
        state.outbound.retain(|v| v.peer.node != node);
        state.completed.retain(|_, v| v.peer.node != node);
        Ok(Value::object(vec![(
            if cancel { "cancelled" } else { "unpaired" },
            s(&node),
        )]))
    }
}
