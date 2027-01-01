use super::client::{encode, header, verify, Request, Response};
use super::crypto::{
    control_client_proof, control_server_proof, control_token_id, hmac_hex, reply_header, Subkeys,
};
use super::{
    lan_source, lower_hex, make_hello, strict_json, try_canonical, PeerLink, CLOCK_WINDOW,
    MAX_BODY, MAX_DATAGRAM, MAX_STATUS_BYTES, PREFIX,
};
use crate::{
    civil_time,
    http::{self, compare_digest, reason},
    http_client,
    json::Value,
    mem_guard_common::py_str,
    orchestrator_http::RequestError,
    python_str::{float_from_str, int_from_str},
};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{
    Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, ToSocketAddrs, UdpSocket,
};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const MAX_CONNECTIONS: usize = 8;
pub const PER_SOURCE_CONNECTIONS: usize = 2;
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(6);
pub const BEACON_INTERVAL: Duration = Duration::from_secs(5);
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(test)]
#[path = "../../tests/r6_b/mod.rs"]
pub(crate) mod r6_b;

// peer_link.py: def _send(self, code, body=b"", headers=None)
fn empty(status: u16) -> Response {
    Response {
        status,
        body: Vec::new(),
        headers: Vec::new(),
    }
}

// peer_link.py: def _json(self, code, obj)
fn json((status, doc): (u16, Value)) -> Result<Response, super::Error> {
    Ok(Response {
        status,
        body: try_canonical(&doc)?,
        headers: Vec::new(),
    })
}

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn unsupported_message(method: &str) -> String {
    RequestError::unsupported(method).message
}

// CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
fn builtin_error(error: &RequestError) -> Response {
    let body = error.body();
    Response {
        status: error.status,
        headers: vec![
            ("Connection".into(), "close".into()),
            ("Content-Type".into(), "text/html;charset=utf-8".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: if error.head {
            Vec::new()
        } else {
            body.into_bytes()
        },
    }
}

// peer_link.py: def _raw_body(self)
fn length(headers: &[(String, String)]) -> Option<usize> {
    let size = int_from_str(header(headers, "Content-Length")?)?;
    (1..=MAX_BODY as i128)
        .contains(&size)
        .then_some(size as usize)
}

// peer_link.py: def _body(self)
fn object(body: &[u8]) -> Option<Value> {
    let doc = strict_json(body).ok()?;
    matches!(doc, Value::Object(_)).then_some(doc)
}

// peer_link.py: def _loopback_plain(self)
fn loopback_plain(req: &Request) -> bool {
    req.address == "127.0.0.1" && header(&req.headers, "Origin").is_none()
}

// peer_link.py: def _send(self, code, body=b"", headers=None)
fn keep_alive(req: &Request, response: &Response) -> bool {
    req.path == "/control/hello"
        && response.status == 200
        && header(&req.headers, "Connection").is_some_and(|v| v.eq_ignore_ascii_case("keep-alive"))
}

// peer_link.py: class LinkHandler(BaseHTTPRequestHandler)
impl PeerLink {
    // peer_link.py: def _local_control(self, body)
    fn local_control(&self, req: &Request, body: &[u8]) -> Result<bool, super::Error> {
        if !loopback_plain(req) {
            return Ok(false);
        }
        let ns = header(&req.headers, "X-Agiw-Control-Nonce").unwrap_or("");
        let proof = header(&req.headers, "X-Agiw-Control-Proof").unwrap_or("");
        let Some((nc, issued)) = self.take_control_challenge(ns) else {
            return Ok(false);
        };
        let Some(token) = self.current_control_token() else {
            return Ok(false);
        };
        if !compare_digest(issued.as_bytes(), control_token_id(&token).as_bytes()) {
            return Ok(false);
        }
        verify(
            proof,
            &control_client_proof(&token, ns, &nc, &req.method, &req.path, body),
        )
    }

    // peer_link.py: def _status(self)
    fn status(&self, req: &Request, local: SocketAddr) -> Result<Response, super::Error> {
        let get = |key: &str| header(&req.headers, key).unwrap_or("");
        let (node, ts, nonce, sig) = (
            get("X-Agiw-Node"),
            get("X-Agiw-Ts"),
            get("X-Agiw-Nonce"),
            get("X-Agiw-Sig"),
        );
        let pins = self.try_trusted()?;
        let (Some(pin), Some(stamp)) = (pins.get(node), float_from_str(ts)) else {
            return Ok(empty(403));
        };
        if nonce.chars().count() != 32
            || !stamp.is_finite()
            || ((self.options.wall)() - stamp).abs() > CLOCK_WINDOW
        {
            return Ok(empty(403));
        }
        let keys = Subkeys::new(&pin.key);
        let signed = super::crypto::status_request(node, &self.node, ts, nonce, local);
        if !verify(sig, &hmac_hex(&keys.request, signed.as_bytes()))?
            || !self.nonces_for(node).fresh(nonce, (self.options.clock)())
        {
            return Ok(empty(403));
        }
        let doc = self.bounded_self_status();
        if doc.contains_key("error") {
            return Ok(empty(503));
        }
        let Ok(body) = try_canonical(&doc) else {
            return Ok(empty(503));
        };
        if body.len() > MAX_STATUS_BYTES {
            return Ok(empty(503));
        }
        let mut message = reply_header(nonce, &self.node, node);
        message.extend_from_slice(&body);
        Ok(Response {
            status: 200,
            body,
            headers: vec![
                ("X-Agiw-Node".into(), self.node.clone()),
                ("X-Agiw-Sig".into(), hmac_hex(&keys.reply, &message)),
            ],
        })
    }

    // peer_link.py: def do_GET(self)
    fn get(&self, req: &Request) -> Result<Response, super::Error> {
        if req.path == "/control/hello" && loopback_plain(req) {
            let nc = header(&req.headers, "X-Agiw-Client-Nonce").unwrap_or("");
            if !lower_hex(nc, 32) {
                return Ok(empty(400));
            }
            let Some(token) = self.current_control_token() else {
                return Ok(empty(503));
            };
            let Some(ns) = self.new_control_challenge(nc, &token)? else {
                return Ok(empty(429));
            };
            let proof = control_server_proof(&token, nc, &ns);
            return json((
                200,
                Value::object(vec![
                    ("ns", Value::string(ns)),
                    ("proof", Value::string(proof)),
                ]),
            ));
        }
        if matches!(req.path.as_str(), "/control/peers" | "/control/status")
            && self.local_control(req, b"")?
        {
            let snapshot = self.snapshot(req.path == "/control/status")?;
            return json((200, snapshot));
        }
        Ok(empty(404))
    }

    // peer_link.py: def do_POST(self)
    fn do_post(&self, req: &Request) -> Result<Response, super::Error> {
        let body = length(&req.headers).map(|n| &req.body[..n.min(req.body.len())]);
        if req.path.starts_with("/control/") {
            let Some(raw) = body else {
                return Ok(empty(404));
            };
            if !self.local_control(req, raw)? {
                return Ok(empty(404));
            }
            let error = |status, message: &crate::json::PyStr| {
                json((
                    status,
                    Value::object(vec![("error", Value::String(message.slice(0, 200)))]),
                ))
            };
            let Some(doc) = object(raw) else {
                return error(400, &"bad body".into());
            };
            let arg = |name: &str| match doc.get(name) {
                Some(Value::String(value)) => value.clone(),
                Some(value) => py_str(Some(value)).into(),
                None => crate::json::PyStr::new(),
            };
            let peer = arg("peer");
            let result = match req.path.as_str() {
                "/control/invite" => self.invite(peer),
                "/control/accept" => self.accept(peer, arg("pin")),
                "/control/unpair" => self.unpair(peer),
                _ => return Ok(empty(404)),
            };
            return match result.and_then(|doc| json((200, doc))) {
                Ok(response) => Ok(response),
                Err(e)
                    if e.os_error
                        || matches!(
                            e.code,
                            "LOOKUPERROR"
                                | "KEYERROR"
                                | "INDEXERROR"
                                | "VALUEERROR"
                                | "JSONDECODEERROR"
                                | "UNICODEERROR"
                                | "UNICODEDECODEERROR"
                                | "UNICODEENCODEERROR"
                                | "UNICODETRANSLATEERROR"
                        ) =>
                {
                    error(409, &e.message)
                }
                Err(e) => Err(e),
            };
        }
        if !lan_source(&req.address, self.options.allow_loopback) {
            return Ok(empty(404));
        }
        let Some(doc) = body.and_then(object) else {
            return Ok(empty(400));
        };
        match req.path.strip_prefix(PREFIX) {
            Some("/pair/notify") => json(self.on_notify(&doc, &req.address)),
            Some("/pair/start") => json(self.on_start(&doc)?),
            Some("/pair/finish") => json(self.on_finish(&doc)?),
            _ => Ok(empty(404)),
        }
    }

    // CPython 3.13, Lib/http/server.py: def handle_one_request(self)
    pub fn handle_request(
        &self,
        req: &Request,
        local: SocketAddr,
    ) -> Result<Response, super::Error> {
        Ok(match req.method.as_str() {
            "GET"
                if req.path == format!("{PREFIX}/status")
                    && lan_source(&req.address, self.options.allow_loopback) =>
            {
                return self.status(req, local);
            }
            "GET" => return self.get(req),
            // Pairing may have written trust data before unwinding.
            "POST" => {
                return crate::catch_panic(|| self.do_post(req))
                    .unwrap_or_else(|_| std::process::exit(1))
            }
            "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => empty(405),
            _ => builtin_error(&RequestError::unsupported(&req.method)),
        })
    }
}

#[derive(Default)]
// peer_link.py: class LinkServer(ThreadingHTTPServer)
pub struct LinkServer {
    local: usize,
    lan: usize,
    per_source: HashMap<String, usize>,
}

impl LinkServer {
    // peer_link.py: def _pool(self, client_address)
    fn local(address: &str, allow_loopback_lan: bool) -> bool {
        address == "127.0.0.1" && !allow_loopback_lan
    }

    // peer_link.py: def _admit(self, client_address)
    pub fn admit(&mut self, address: &str, allow_loopback_lan: bool) -> bool {
        if Self::local(address, allow_loopback_lan) {
            if self.local >= 4 {
                return false;
            }
            self.local += 1;
        } else {
            if self.lan >= MAX_CONNECTIONS {
                return false;
            }
            if address != "127.0.0.1" {
                let count = self.per_source.entry(address.to_owned()).or_default();
                if *count >= PER_SOURCE_CONNECTIONS {
                    return false;
                }
                *count += 1;
            }
            self.lan += 1;
        }
        true
    }

    // peer_link.py: def _release(self, client_address)
    pub fn release(&mut self, address: &str, allow_loopback_lan: bool) {
        if Self::local(address, allow_loopback_lan) {
            self.local -= 1
        } else {
            self.lan -= 1;
            if let Some(count) = self.per_source.get_mut(address) {
                *count -= 1;
                if *count == 0 {
                    self.per_source.remove(address);
                }
            }
        }
    }
}

struct Slot {
    server: Arc<Mutex<LinkServer>>,
    address: String,
    lan: bool,
}

impl Drop for Slot {
    // peer_link.py: def _release_source(self, client_address)
    fn drop(&mut self) {
        self.server
            .lock()
            .expect("server pool")
            .release(&self.address, self.lan)
    }
}

struct Connection<'a> {
    stream: &'a TcpStream,
    end: Instant,
}
impl Read for Connection<'_> {
    // peer_link.py: def process_request_thread(self, request, client_address)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let wait = self
            .end
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        if wait.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream
            .set_read_timeout(Some(wait))
            .map_err(|error| http::timeout_error(self.stream, error))?;
        self.stream.read(buf)
    }
}

// peer_link.py: def process_request_thread(self, request, client_address)
fn line(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .take(http_client::MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    Ok(buf)
}

impl Write for Connection<'_> {
    // peer_link.py: def process_request_thread(self, request, client_address)
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let wait = self
            .end
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        if wait.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream
            .set_write_timeout(Some(wait))
            .map_err(|error| http::timeout_error(self.stream, error))?;
        self.stream.write(data)
    }

    // peer_link.py: def _send(self, code, body=b"", headers=None)
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

// peer_link.py: def _send(self, code, body=b"", headers=None)
fn send(
    stream: &mut impl Write,
    response: Response,
    persistent: bool,
    now: f64,
    message: Option<&str>,
) -> io::Result<()> {
    let phrase = message.unwrap_or_else(|| match response.status {
        409 => "Conflict",
        410 => "Gone",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        code => reason(code),
    });
    let version = if persistent { "1.1" } else { "1.0" };
    let date = civil_time::from_unix_seconds(now.floor() as i64).imf_fixdate();
    let mut raw = format!(
        "HTTP/{version} {} {phrase}\r\nServer: agiw-peer \r\nDate: {date}\r\n",
        response.status
    );
    if message.is_none() {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            response.body.len()
        ));
    }
    for (key, value) in response.headers {
        raw.push_str(&format!("{key}: {value}\r\n"))
    }
    raw.push_str("\r\n");
    let mut bytes = encode(&raw, false).map_err(|_| io::ErrorKind::InvalidData)?;
    bytes.extend(response.body);
    stream.write_all(&bytes)?;
    stream.flush()
}

// peer_link.py: def process_request_thread(self, request, client_address)
pub fn process_request_thread(
    link: &PeerLink,
    reader: impl BufRead,
    stream: &mut impl Write,
    address: &str,
    local: SocketAddr,
) -> io::Result<()> {
    process_request(link, reader, stream, address, local, None)
}

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn process_request(
    link: &PeerLink,
    mut reader: impl BufRead,
    stream: &mut impl Write,
    address: &str,
    local: SocketAddr,
    peer: Option<SocketAddr>,
) -> io::Result<()> {
    let mut persistent = false;
    loop {
        let mut version = http::RequestVersion::default();
        let mut read_error = None;
        let parsed = http::parse_request_with(
            || match line(&mut reader) {
                Ok(bytes) if bytes.is_empty() => http::Line::Closed,
                Ok(bytes) if bytes.len() > http_client::MAX_LINE => http::Line::TooLong,
                Ok(bytes) => http::Line::Text(bytes),
                Err(error) => {
                    read_error = Some(error);
                    http::Line::Failed
                }
            },
            &mut None,
            &mut version,
        );
        let http::Request {
            method,
            path,
            headers,
        } = match parsed {
            Ok(request) => request,
            Err(None) => return read_error.map_or(Ok(()), Err),
            Err(Some(error)) => {
                let response = builtin_error(&error);
                if version.http09 {
                    stream.write_all(&response.body)?;
                    return stream.flush();
                }
                return send(
                    stream,
                    response,
                    persistent,
                    (link.options.wall)(),
                    Some(&error.message),
                );
            }
        };
        let connection = header(&headers, "Connection").unwrap_or("");
        let reuse = persistent
            && !connection.eq_ignore_ascii_case("close")
            && (version.persistent || connection.eq_ignore_ascii_case("keep-alive"));
        if persistent
            && version.expect_continue
            && header(&headers, "Expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.flush()?;
        }
        let mut body = vec![];
        let control = path.starts_with("/control/");
        if method == "POST" && (control || lan_source(address, link.options.allow_loopback)) {
            if let Some(len) = length(&headers) {
                if reader
                    .by_ref()
                    .take(len as u64)
                    .read_to_end(&mut body)
                    .is_err()
                {
                    if version.http09 {
                        return Ok(());
                    }
                    return send(
                        stream,
                        empty(if control { 404 } else { 400 }),
                        persistent,
                        (link.options.wall)(),
                        None,
                    );
                }
            }
        }
        let req = Request {
            address: address.to_owned(),
            port: link.options.status_port,
            method,
            path,
            headers,
            body,
            limit: 0,
        };
        let response = match link.handle_request(&req, local) {
            Ok(response) => response,
            Err(error)
                if matches!(
                    error.code,
                    "BADSTATUSLINE"
                        | "UNKNOWNPROTOCOL"
                        | "LINETOOLONG"
                        | "HTTPEXCEPTION"
                        | "INCOMPLETEREAD"
                ) =>
            {
                return Ok(())
            }
            Err(error) => {
                let class = match error.code {
                    "TYPEERROR" => "TypeError",
                    "RUNTIMEERROR" => "RuntimeError",
                    code => crate::cli::class(code),
                };
                let message = error.message.as_str().unwrap_or(class);
                if let Some(addr) = peer {
                    http::handle_error(addr, class, message);
                } else if error.code != "TYPEERROR" {
                    return Err(io::Error::other(format!("{class}: {message}")));
                }
                return Ok(());
            }
        };
        if version.http09 {
            stream.write_all(&response.body)?;
            return stream.flush();
        }
        let message = (response.status == 501).then(|| unsupported_message(&req.method));
        let keep = message.is_none() && (keep_alive(&req, &response) || reuse);
        persistent |= keep;
        send(
            stream,
            response,
            persistent,
            (link.options.wall)(),
            message.as_deref(),
        )?;
        if !keep {
            return Ok(());
        }
    }
}

// peer_link.py: def _hard_close(sock)
fn hard_close(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
}

#[derive(Default)]
struct Stop {
    flag: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    // peer_link.py: def stop(self)
    fn wait(&self, delay: Duration) -> bool {
        let flag = self.flag.lock().expect("stop flag");
        *self
            .changed
            .wait_timeout_while(flag, delay, |stopped| !*stopped)
            .expect("stop wait")
            .0
    }
}

pub struct Running {
    pub link: Arc<PeerLink>,
    stop: Arc<Stop>,
    finished: mpsc::Receiver<()>,
}

impl Running {
    // peer_link.py: def stop(self)
    pub fn stop(&self) {
        *self.stop.flag.lock().expect("stop flag") = true;
        self.stop.changed.notify_all();
        let _ = self.finished.recv_timeout(Duration::from_secs(22));
    }
}

impl Drop for Running {
    // peer_link.py: def stop(self)
    fn drop(&mut self) {
        self.stop()
    }
}

// peer_link.py: def process_request(self, request, client_address)
fn serve(
    link: &Arc<PeerLink>,
    stop: &Stop,
    listener: &TcpListener,
    server: &Arc<Mutex<LinkServer>>,
) {
    while !*stop.flag.lock().expect("stop flag") {
        let (stream, addr) = match listener.accept() {
            Ok(request) => request,
            Err(error) => {
                http::accept_backoff(&error);
                continue;
            }
        };
        let Some(end) = Instant::now().checked_add(REQUEST_DEADLINE) else {
            continue;
        };
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let Ok(local) = stream.local_addr() else {
            continue;
        };
        let address = addr.ip().to_string();
        let lan = link.options.allow_loopback_lan;
        if !server.lock().expect("pool").admit(&address, lan) {
            drop(stream.shutdown(Shutdown::Write));
            continue;
        }
        let slot = Slot {
            server: server.clone(),
            address,
            lan,
        };
        let link = link.clone();
        let stream = Arc::new(stream);
        let request = stream.clone();
        if std::thread::Builder::new()
            .stack_size(http::THREAD_STACK)
            .spawn(move || {
                let (cancel, wait) = mpsc::channel::<()>();
                let watchdog = request.clone();
                if std::thread::Builder::new()
                    .spawn(move || {
                        let timeout = end.saturating_duration_since(Instant::now());
                        if matches!(
                            wait.recv_timeout(timeout),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            hard_close(&watchdog);
                        }
                    })
                    .is_err()
                {
                    http::handle_error(addr, "RuntimeError", "can't start new thread");
                } else {
                    let input = BufReader::new(Connection {
                        stream: &request,
                        end,
                    });
                    let mut output = Connection {
                        stream: &request,
                        end,
                    };
                    if let Err(error) =
                        process_request(&link, input, &mut output, &slot.address, local, Some(addr))
                    {
                        http::socket_error(addr, &error);
                    }
                }
                drop(cancel);
                drop(request.shutdown(Shutdown::Write));
            })
            .is_err()
        {
            http::handle_error(addr, "RuntimeError", "can't start new thread");
            drop(stream.shutdown(Shutdown::Write));
        }
    }
}

// peer_link.py: def _announce(self)
fn announce(link: &PeerLink, stop: &Stop, mut send: impl FnMut(&[u8], (&str, u16))) {
    let options = &link.options;
    while !*stop.flag.lock().expect("stop flag") {
        let Ok(data) = make_hello(
            &link.node,
            &options.host,
            &options.name,
            options.status_port.into(),
            (options.wall)(),
        ) else {
            break;
        };
        for address in link.announce_targets() {
            send(&data, (address.as_str(), options.beacon_port));
        }
        if stop.wait(BEACON_INTERVAL) {
            break;
        }
    }
}

// peer_link.py: def _listen(self)
fn listen(link: &PeerLink, stop: &Stop, udp: &UdpSocket) {
    let mut data = [0u8; MAX_DATAGRAM + 1];
    while !*stop.flag.lock().expect("stop flag") {
        if let Ok((size, addr)) = udp.recv_from(&mut data) {
            link.handle_datagram(&data[..size], &addr.ip().to_string())
        }
    }
}

// peer_link.py: def _poll(self)
fn poll(link: &Arc<PeerLink>, stop: &Stop) {
    while !*stop.flag.lock().expect("stop flag") {
        if let Err(error) = link.poll_once() {
            link.record_poll_error(error)
        }
        if stop.wait(POLL_INTERVAL) {
            break;
        }
    }
}

// peer_link.py: def server_bind(self)
fn bind_error(error: io::Error) -> super::Error {
    if error.raw_os_error().is_some() {
        let err = crate::mem_guard_common::os_error(&error, None, None);
        super::Error::new(err.code(), err.text())
    } else {
        super::Error::new("OSERROR", error.to_string())
    }
}

// peer_link.py: def server_bind(self)
fn bind_ip(host: &str, port: u16) -> Result<Ipv4Addr, super::Error> {
    match host {
        "" => return Ok(Ipv4Addr::UNSPECIFIED),
        "<broadcast>" => return Ok(Ipv4Addr::BROADCAST),
        _ => {}
    }
    let unknown = || {
        let message = if cfg!(target_os = "macos") {
            "[Errno 8] nodename nor servname provided, or not known"
        } else {
            "[Errno -2] Name or service not known"
        };
        super::Error::new("GAIERROR", message)
    };
    (host, port)
        .to_socket_addrs()
        .map_err(|_| unknown())?
        .find_map(|address| match address {
            SocketAddr::V4(addr) => Some(*addr.ip()),
            SocketAddr::V6(_) => None,
        })
        .ok_or_else(unknown)
}

impl PeerLink {
    // peer_link.py: def start(self)
    pub fn start(mut self) -> Result<Running, super::Error> {
        let options = &mut self.options;
        let ip = bind_ip(&options.bind, options.status_port)?;
        let listener =
            TcpListener::bind(SocketAddrV4::new(ip, options.status_port)).map_err(bind_error)?;
        listener.set_nonblocking(true).map_err(bind_error)?;
        options.status_port = listener.local_addr().map_err(bind_error)?.port();
        let udp = agiw_posix_sys::peer_socket::bind_udp(SocketAddrV4::new(ip, options.beacon_port))
            .map_err(bind_error)?;
        udp.set_read_timeout(Some(Duration::from_secs(1)))
            .map_err(bind_error)?;
        options.beacon_port = udp.local_addr().map_err(bind_error)?.port();
        let outbound = udp.try_clone().map_err(bind_error)?;
        let (tx, finished) = mpsc::channel();
        let running = Running {
            link: Arc::new(self),
            stop: Arc::default(),
            finished,
        };
        let sender = tx;
        let launch = |name: &'static str, delay: Duration, run: Worker| {
            let stop = running.stop.clone();
            let link = running.link.clone();
            let done = sender.clone();
            std::thread::Builder::new()
                .stack_size(http::THREAD_STACK)
                .name(format!("agiw-peer-{name}"))
                .spawn(move || {
                    run_worker(&link, &stop, name, delay, run);
                    drop(done);
                })
                .map(drop)
                .map_err(|_| super::Error::new("RUNTIMEERROR", "can't start new thread"))
        };
        let server = Arc::new(Mutex::new(LinkServer::default()));
        launch(
            "serve_forever",
            Duration::from_millis(100),
            Box::new(move |link, stop| serve(link, stop, &listener, &server)),
        )?;
        launch(
            "_listen",
            Duration::from_secs(1),
            Box::new(move |link, stop| listen(link, stop, &udp)),
        )?;
        launch(
            "_announce",
            BEACON_INTERVAL,
            Box::new(move |link, stop| {
                announce(link, stop, |data, target| {
                    let _ = outbound.send_to(data, target);
                })
            }),
        )?;
        launch("_poll", POLL_INTERVAL, Box::new(poll))?;
        Ok(running)
    }
}

type Worker = Box<dyn Fn(&Arc<PeerLink>, &Stop) + Send>;

fn run_worker(link: &Arc<PeerLink>, stop: &Stop, name: &str, delay: Duration, run: Worker) {
    while crate::catch_panic(|| run(link, stop)).is_err() {
        link.worker_failed(name);
        if stop.wait(delay) {
            break;
        }
    }
}
