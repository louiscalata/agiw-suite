use super::crypto::{control_client_proof, control_server_proof, hmac_hex, reply_header, Subkeys};
use super::{
    lower_hex, storage::load_control_token, strict_json, text, try_canonical, validate_status,
    Error, MAX_STATUS_BYTES, PREFIX,
};
use crate::http::{compare_digest, socket_code, timeout_error};
use crate::http_client::{
    illegal_header_value, int_from_hex_bytes, parse_headers, parse_status, MAX_HEADERS, MAX_LINE,
};
use crate::json::{
    text::{codepoints, Text},
    PyStr, Value,
};
use crate::mem_guard_common::os_error;
use crate::python_str::{int_from_str, repr};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

pub const FETCH_DEADLINE: Duration = Duration::from_secs(4);
pub(crate) const TIMEOUT_OVERFLOW: &str = "timestamp out of range for C PyTime_t";

type Headers = Vec<(String, String)>;

#[derive(Clone)]
pub struct Request<T = String> {
    pub address: String,
    pub port: u16,
    pub method: String,
    pub path: T,
    pub headers: Vec<(T, T)>,
    pub body: Vec<u8>,
    pub limit: usize,
}

#[derive(Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub(super) fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

// peer_link.py: def fetch_status(link_key, me, address, port, peer_node, peer_host, now)
pub(super) fn verify(actual: &(impl Text + ?Sized), expected: &str) -> Result<bool, Error> {
    let Some(actual) = crate::json::text::utf8(actual)
        .ok()
        .filter(|value| value.is_ascii())
    else {
        return Ok(false);
    };
    Ok(compare_digest(actual.as_bytes(), expected.as_bytes()))
}

// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
pub(crate) fn verify_control_proof(hello: &Value, expected: &str) -> Result<bool, Error> {
    let provided = hello.get("proof").map_or_else(PyStr::new, |value| {
        crate::mem_guard_common::py_unicode(Some(value))
    });
    verify(&provided, expected)
}

// peer_link.py: def fetch_status(link_key, me, address, port, peer_node, peer_host, now)
pub fn fetch_status(
    link_key: &[u8],
    me: &str,
    endpoint: (&str, u16),
    peer: (&str, &str),
    now: f64,
    send: &dyn Fn(&Request) -> Result<Response, Error>,
    clock: &dyn Fn() -> f64,
) -> Result<Value, Error> {
    let keys = Subkeys::new(link_key);
    let nonce = super::random_hex::<16>()?;
    let ts = format!("{now:.3}");
    let path = format!("{PREFIX}/status");
    let (peer_node, peer_host) = peer;
    let ip = endpoint
        .0
        .parse()
        .map_err(|_| Error::value("invalid status address"))?;
    let signed = super::crypto::status_request(
        me,
        peer_node,
        &ts,
        &nonce,
        std::net::SocketAddr::new(ip, endpoint.1),
    );
    let response = send(&Request {
        address: endpoint.0.into(),
        port: endpoint.1,
        method: "GET".into(),
        path,
        headers: vec![
            ("X-Agiw-Node".into(), me.into()),
            ("X-Agiw-Ts".into(), ts),
            ("X-Agiw-Nonce".into(), nonce.clone()),
            (
                "X-Agiw-Sig".into(),
                hmac_hex(&keys.request, signed.as_bytes()),
            ),
        ],
        body: Vec::new(),
        limit: MAX_STATUS_BYTES,
    })?;
    if response.status != 200 {
        return Err(Error::new(
            "CONNECTIONERROR",
            format!("peer answered {}", response.status),
        ));
    }
    let mut reply = reply_header(&nonce, peer_node, me);
    reply.extend_from_slice(&response.body);
    let expected = hmac_hex(&keys.reply, &reply);
    let node = header(&response.headers, "x-agiw-node");
    let signature = header(&response.headers, "x-agiw-sig").unwrap_or("");
    if node != Some(peer_node) || !verify(signature, &expected)? {
        return Err(Error::new(
            "PERMISSIONERROR",
            "peer reply signature invalid",
        ));
    }
    let doc = strict_json(&response.body)?;
    validate_status(&doc, peer_host, Some(clock()))?;
    Ok(doc)
}

// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
pub fn control_request_with(
    token: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
    limit: usize,
    mut send: impl FnMut(&Request, bool) -> Result<(Response, bool), Error>,
) -> Result<(u16, Value), Error> {
    let nc = super::random_hex::<16>()?;
    let (response, reusable) = send(
        &Request {
            address: "127.0.0.1".into(),
            port,
            method: "GET".into(),
            path: "/control/hello".into(),
            headers: vec![("X-Agiw-Client-Nonce".into(), nc.clone())],
            body: Vec::new(),
            limit: 1024,
        },
        true,
    )?;
    let hello = if response.status == 200 && !response.body.is_empty() {
        strict_json(&response.body)?
    } else {
        Value::Null
    };
    let ns = text(&hello, "ns").unwrap_or("");
    if !lower_hex(ns, 32) || !verify_control_proof(&hello, &control_server_proof(token, &nc, ns))? {
        return Err(Error::new(
            "PERMISSIONERROR",
            format!(
                "the process on 127.0.0.1:{port} is not your peer link; nothing was sent to it"
            ),
        ));
    }
    if !reusable {
        return Err(Error::new(
            "CONNECTIONERROR",
            "peer link closed the authenticated control connection",
        ));
    }
    let body = body.map(try_canonical).transpose()?.unwrap_or_default();
    let proof = control_client_proof(token, ns, &nc, method, path, &body);
    let (response, _) = send(
        &Request {
            address: "127.0.0.1".into(),
            port,
            method: method.into(),
            path: path.into(),
            headers: vec![
                ("X-Agiw-Control-Nonce".into(), ns.into()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Agiw-Control-Proof".into(), proof),
            ],
            body,
            limit,
        },
        false,
    )?;
    let doc = if response.body.is_empty() {
        Value::object(Vec::new())
    } else {
        strict_json(&response.body)?
    };
    Ok((response.status, doc))
}

// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
pub fn control_request(
    state_dir: &Path,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
    limit: usize,
    deadline: Duration,
) -> Result<(u16, Value), Error> {
    let token = load_control_token(state_dir)?;
    control_request_loaded(token, port, method, path, body, limit, deadline)
}

// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
pub(crate) fn control_request_loaded(
    token: String,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
    limit: usize,
    deadline: Duration,
) -> Result<(u16, Value), Error> {
    let mut stream = None;
    control_request_with(
        &token,
        port,
        method,
        path,
        body,
        limit,
        |req, keep_alive| {
            let timeout = if keep_alive {
                deadline.min(Duration::from_secs(3))
            } else {
                deadline
            };
            let end = socket_deadline(timeout)?;
            if keep_alive {
                stream = Some(connect(req, end)?);
            }
            let socket = stream.as_ref().ok_or_else(|| {
                Error::new(
                    "CONNECTIONERROR",
                    "peer closed the authenticated connection",
                )
            })?;
            exchange(req, socket, end, keep_alive)
        },
    )
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub fn socket_deadline(timeout: Duration) -> Result<Instant, Error> {
    Instant::now()
        .checked_add(timeout)
        .filter(|_| timeout.as_secs_f64() * 1e9 < i64::MAX as f64)
        .ok_or_else(|| Error::new("OVERFLOWERROR", TIMEOUT_OVERFLOW))
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub fn http(req: &Request) -> Result<Response, Error> {
    let end = socket_deadline(FETCH_DEADLINE)?;
    exchange(req, &connect(req, end)?, end, false).map(|(response, _)| response)
}

// peer_link.py: def expire()
fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(io::ErrorKind::TimedOut.into())
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn io_error(error: io::Error) -> Error {
    if agiw_posix_sys::interrupted() {
        return Error::new("KEYBOARDINTERRUPT", "");
    }
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        return Error::new("TIMEOUTERROR", timeout_message(&error));
    }
    if error.raw_os_error().is_none() {
        return Error::os_error(socket_code(&error), error.to_string());
    }
    let error = os_error(&error, None, None);
    Error::new(error.code(), error.text())
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn connect(req: &Request, end: Instant) -> Result<TcpStream, Error> {
    let addresses = (req.address.as_str(), req.port)
        .to_socket_addrs()
        .map_err(|e| Error::new("GAIERROR", e.to_string()))?;
    let mut last = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, remaining(end).map_err(io_error)?) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(io_error(error)),
        }
    }
    Err(last.unwrap_or_else(|| Error::new("OSERROR", "getaddrinfo returns an empty list")))
}

struct Timed<'a> {
    socket: &'a TcpStream,
    end: Instant,
}

impl Read for Timed<'_> {
    // peer_link.py: def expire()
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if agiw_posix_sys::interrupted() {
            return Err(io::Error::other("KeyboardInterrupt"));
        }
        self.socket
            .set_read_timeout(Some(remaining(self.end)?))
            .map_err(|error| timeout_error(self.socket, error))?;
        self.socket.read(buf)
    }
}

impl Write for Timed<'_> {
    // peer_link.py: def expire()
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket
            .set_write_timeout(Some(remaining(self.end)?))
            .map_err(|error| timeout_error(self.socket, error))?;
        self.socket.write(buf)
    }

    // peer_link.py: def expire()
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn exchange(
    req: &Request,
    socket: &TcpStream,
    end: Instant,
    keep_alive: bool,
) -> Result<(Response, bool), Error> {
    let answer = http_with(req, &mut Timed { socket, end }, keep_alive)?;
    remaining(end).map_err(io_error)?;
    Ok(answer)
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub(super) fn encode(text: &(impl Text + ?Sized), ascii: bool) -> Result<Vec<u8>, Error> {
    let (codec, limit) = if ascii {
        ("ascii", 128)
    } else {
        ("latin-1", 256)
    };
    let mut chars = codepoints(text);
    let mut bytes = Vec::with_capacity(chars.size_hint().0);
    while let Some(code) = chars.next() {
        if code >= limit {
            let index = bytes.len();
            let more = chars.take_while(|&c| c >= limit).count();
            let which = if more != 0 {
                format!("characters in position {index}-{}", index + more)
            } else {
                let escaped = match code {
                    0..=255 => format!("\\x{code:02x}"),
                    256..=65535 => format!("\\u{code:04x}"),
                    _ => format!("\\U{code:08x}"),
                };
                format!("character '{escaped}' in position {index}")
            };
            return Err(Error::new(
                "UNICODEENCODEERROR",
                format!("'{codec}' codec can't encode {which}: ordinal not in range({limit})"),
            ));
        }
        bytes.push(code as u8);
    }
    Ok(bytes)
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn request_bytes(req: &Request<impl Text>, keep_alive: bool) -> Result<Vec<u8>, Error> {
    if let Some(c) = req.method.chars().find(|c| *c < ' ') {
        return Err(Error::value(format!(
            "method can't contain control characters. {} (found at least {})",
            repr(&req.method),
            repr(&c.to_string())
        )));
    }
    let path: PyStr = codepoints(&req.path).collect();
    for value in [&PyStr::from(&req.address), &path] {
        if let Some(c) = value
            .codepoints()
            .filter_map(char::from_u32)
            .find(|c| *c <= ' ' || *c == '\x7f')
        {
            return Err(Error::new(
                "INVALIDURL",
                format!(
                    "URL can't contain control characters. {} (found at least {})",
                    repr(value),
                    repr(&c.to_string())
                ),
            ));
        }
    }
    let mut line = PyStr::from(&req.method) + " ";
    if path.is_empty() {
        line.push('/');
    } else {
        line.append(&path);
    }
    line.push_str(" HTTP/1.1\r\n");
    let mut output = encode(&line, true)?;
    let has = |key: &str| {
        req.headers
            .iter()
            .any(|(k, _)| crate::json::text::utf8(k).is_ok_and(|s| s.eq_ignore_ascii_case(key)))
    };
    if !has("host") {
        let mut host = if req.address.contains(':') {
            format!("[{}]", req.address)
        } else {
            req.address.clone()
        };
        if req.port != 80 {
            host.push_str(&format!(":{}", req.port));
        }
        output.extend_from_slice(format!("Host: {host}\r\n").as_bytes());
    }
    if !has("accept-encoding") {
        output.extend_from_slice(b"Accept-Encoding: identity\r\n");
    }
    if !has("content-length")
        && !has("transfer-encoding")
        && (!req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH"))
    {
        output.extend_from_slice(format!("Content-Length: {}\r\n", req.body.len()).as_bytes());
    }
    for (name, value) in &req.headers {
        if crate::json::text::utf8(name) == Ok("Connection") {
            continue;
        }
        let key = encode(name, true)?;
        if key
            .first()
            .is_none_or(|c| c.is_ascii_whitespace() || *c == 11)
            || key.iter().any(|b| matches!(b, b':' | b'\n' | b'\r'))
        {
            return Err(Error::value(format!("Invalid header name b{}", repr(name))));
        }
        let bytes = encode(value, false)?;
        if illegal_header_value(&bytes) {
            return Err(Error::value(format!(
                "Invalid header value b{}",
                repr(value)
            )));
        }
        output.extend_from_slice(&key);
        output.extend_from_slice(b": ");
        output.extend_from_slice(&bytes);
        output.extend_from_slice(b"\r\n");
    }
    let connection = if keep_alive { "keep-alive" } else { "close" };
    output.extend_from_slice(format!("Connection: {connection}\r\n\r\n").as_bytes());
    output.extend_from_slice(&req.body);
    Ok(output)
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn line(reader: &mut impl BufRead, kind: &str) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    reader
        .take((MAX_LINE + 1) as u64)
        .read_until(b'\n', &mut data)
        .map_err(io_error)?;
    if data.len() > MAX_LINE {
        return Err(Error::new(
            "LINETOOLONG",
            format!("got more than {MAX_LINE} bytes when reading {kind}"),
        ));
    }
    Ok(data)
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn headers(reader: &mut impl BufRead, trailers: bool) -> Result<Headers, Error> {
    let mut raw = Vec::new();
    for i in 0..=MAX_HEADERS {
        let bytes = line(
            reader,
            if trailers {
                "trailer line"
            } else {
                "header line"
            },
        )?;
        let end = matches!(bytes.as_slice(), b"\r\n" | b"\n" | b"");
        if i == MAX_HEADERS && !(trailers && end) {
            let kind = if trailers { "trailers" } else { "headers" };
            return Err(Error::new(
                "HTTPEXCEPTION",
                format!("got more than {MAX_HEADERS} {kind}"),
            ));
        }
        if end {
            return Ok(parse_headers(&raw));
        }
        if !trailers {
            raw.extend(bytes);
        }
    }
    unreachable!()
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub(crate) fn response_head(
    reader: &mut impl BufRead,
) -> Result<(String, u16, String, Headers), Error> {
    for _ in 0..100 {
        let bytes = line(reader, "status line")?;
        if bytes.is_empty() {
            return Err(Error::new(
                "REMOTEDISCONNECTED",
                "Remote end closed connection without response",
            ));
        }
        let (version, code) = parse_status(&bytes).ok_or_else(|| {
            Error::new(
                "BADSTATUSLINE",
                bytes.iter().copied().map(char::from).collect::<String>(),
            )
        })?;
        if code == 100 {
            headers(reader, false)?;
            continue;
        }
        if version != "HTTP/0.9" && !version.starts_with("HTTP/1.") {
            return Err(Error::new("UNKNOWNPROTOCOL", version));
        }
        let status_line: String = bytes.iter().copied().map(char::from).collect();
        let reason = status_line
            .trim_start()
            .split_once(char::is_whitespace)
            .and_then(|(_, tail)| tail.trim_start().split_once(char::is_whitespace))
            .map_or("", |(_, reason)| reason.trim());
        return Ok((
            version,
            code as u16,
            reason.to_owned(),
            headers(reader, false)?,
        ));
    }
    Err(Error::new(
        "HTTPEXCEPTION",
        "got more than 100 interim responses",
    ))
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn chunked_body(reader: &mut impl BufRead, limit: usize) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    let incomplete =
        |n: usize| Error::new("INCOMPLETEREAD", format!("IncompleteRead({n} bytes read)"));
    loop {
        let raw = line(reader, "chunk size")?;
        let digits = raw.split(|c| *c == b';').next().expect("chunk size");
        let mut size = int_from_hex_bytes(digits).ok_or_else(|| incomplete(body.len() % 8192))?;
        if size == 0 {
            headers(reader, true)?;
            if body.len() > limit {
                return Err(Error::value("peer reply too large"));
            }
            return Ok(body);
        }
        if size < isize::MIN as i128 {
            return Err(Error::new(
                "OVERFLOWERROR",
                "cannot fit 'int' into an index-sized integer",
            ));
        }
        if size < -1 {
            return Err(Error::value("read length must be non-negative or -1"));
        }
        if size == -1 {
            let tail = io::copy(reader, &mut io::sink()).map_err(io_error)?;
            let used = (body.len() % 8192).saturating_add(tail as usize);
            return Err(incomplete(used));
        }
        while size > 0 {
            let before = body.len();
            let take = size.min((8192 - before % 8192) as i128);
            if reader
                .take(take as u64)
                .read_to_end(&mut body)
                .map_err(io_error)?
                != take as usize
            {
                return Err(incomplete(before % 8192));
            }
            if body.len().is_multiple_of(8192) && body.len() > limit {
                return Err(Error::value("peer reply too large"));
            }
            size -= take;
        }
        if let Err(e) = reader.read_exact(&mut [0; 2]) {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                return Err(incomplete(body.len() % 8192));
            }
            return Err(io_error(e));
        }
    }
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub(crate) fn timeout_message(error: &io::Error) -> String {
    error
        .get_ref()
        .map_or_else(|| "peer exceeded the deadline".into(), ToString::to_string)
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub(crate) fn body_amount(length: usize, limit: usize) -> u64 {
    length.min(limit.saturating_add(8192 - limit % 8192)) as u64
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
pub fn http_with(
    req: &Request<impl Text>,
    stream: &mut (impl Read + Write),
    keep_alive: bool,
) -> Result<(Response, bool), Error> {
    stream
        .write_all(&request_bytes(req, keep_alive)?)
        .map_err(io_error)?;
    let mut reader = BufReader::new(stream);
    let (version, status, _, raw) = response_head(&mut reader)?;
    let chunked =
        header(&raw, "transfer-encoding").is_some_and(|s| s.eq_ignore_ascii_case("chunked"));
    let head = req.method == "HEAD";
    let length = if head || matches!(status, 100..=199 | 204 | 304) {
        Some(0)
    } else {
        header(&raw, "content-length")
            .and_then(int_from_str)
            .and_then(|n| usize::try_from(n).ok())
    };
    let conn = header(&raw, "connection")
        .unwrap_or("")
        .to_ascii_lowercase();
    let persists = if matches!(version.as_str(), "HTTP/1.0" | "HTTP/0.9") {
        header(&raw, "keep-alive").is_some_and(|v| !v.is_empty())
            || conn.contains("keep-alive")
            || header(&raw, "proxy-connection")
                .is_some_and(|v| v.to_ascii_lowercase().contains("keep-alive"))
    } else {
        !conn.contains("close")
    };
    let body = if chunked && !head {
        chunked_body(&mut reader, req.limit)?
    } else {
        let mut body = Vec::new();
        let count = body_amount(length.unwrap_or(usize::MAX), req.limit);
        reader
            .take(count)
            .read_to_end(&mut body)
            .map_err(io_error)?;
        if body.len() > req.limit {
            return Err(Error::value("peer reply too large"));
        }
        if length.is_some_and(|n| body.len() < n) {
            return Err(Error::new(
                "INCOMPLETEREAD",
                format!("IncompleteRead({} bytes read)", body.len()),
            ));
        }
        body
    };
    let mut headers = Headers::new();
    for (name, value) in raw {
        let name = name.to_ascii_lowercase();
        match headers.iter_mut().find(|(k, _)| k == &name) {
            Some((_, slot)) => *slot = value,
            None => headers.push((name, value)),
        }
    }
    let reusable = keep_alive && persists && (chunked || length.is_some());
    Ok((
        Response {
            status,
            headers,
            body,
        },
        reusable,
    ))
}
