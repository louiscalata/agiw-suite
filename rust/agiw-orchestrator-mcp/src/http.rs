use crate::civil_time;
use crate::http_client;
use crate::json::{self, Parsed};
use crate::json_rpc::{dispatch, error, Reply};
use crate::orchestrator::Orchestrator;
use crate::python_str::int_from_str;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const MAX_BODY: usize = 64 * 1024;
pub const MAX_CONNECTIONS: usize = 8;
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
pub const SOCKET_TIMEOUT: Duration = Duration::from_secs(1);
pub const MAX_LINE: usize = 65536;
pub const MAX_HEADERS: usize = 100;
pub const THREAD_STACK: usize = 64 * 1024 * 1024;

pub struct Settings {
    pub orchestrator: Orchestrator,
    pub token: String,
    pub allow_origins: Vec<json::PyStr>,
}

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
}

impl Request {
    // CPython 3.13, Lib/email/message.py: def get(self, name, failobj=None)
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

// CPython 3.13, Objects/exceptions.c: OSError_new(type, args, kwds)
pub(crate) fn socket_code(error: &io::Error) -> &'static str {
    crate::fleet::io_error_code(error.kind()).unwrap_or("OSERROR")
}

// CPython 3.13, Objects/exceptions.c: OSError_new(type, args, kwds)
pub(crate) fn socket_class(error: &io::Error) -> &'static str {
    crate::service::os_error_class(socket_code(error)).expect("OSError subclass")
}

// CPython 3.13, Lib/socket.py: def readinto(self, b)
pub(crate) fn timeout_error(stream: &TcpStream, error: io::Error) -> io::Error {
    if error.kind() == ErrorKind::InvalidInput {
        if let Ok(Some(pending)) = stream.take_error() {
            return pending;
        }
        if stream
            .peer_addr()
            .is_err_and(|e| e.kind() == ErrorKind::NotConnected)
        {
            return ErrorKind::ConnectionReset.into();
        }
    }
    error
}

// CPython 3.13, Lib/socketserver.py: def _handle_request_noblock(self)
pub(crate) fn accept_backoff(error: &io::Error) {
    let delay = match error.kind() {
        ErrorKind::WouldBlock => 10,
        ErrorKind::Interrupted | ErrorKind::ConnectionAborted => 1,
        _ => 100,
    };
    std::thread::sleep(Duration::from_millis(delay));
}

// CPython 3.13, Lib/socketserver.py: def handle_error(self, request, client_address)
pub(crate) fn handle_error(addr: SocketAddr, class: &str, message: &str) {
    let rule = "-".repeat(40);
    let _ = writeln!(io::stderr().lock(),
        "{rule}\nException occurred during processing of request from ('{}', {})\n{class}: {message}\n{rule}",
        addr.ip(), addr.port());
}

// CPython 3.13, Lib/socketserver.py: def handle_error(self, request, client_address)
pub(crate) fn report_socket_error(addr: SocketAddr, error: &io::Error) {
    let message = match error.raw_os_error() {
        Some(_) => crate::mem_guard_common::os_error(error, None, None).text(),
        None => error.to_string(),
    };
    handle_error(addr, socket_class(error), &message);
}

// agiw/orchestrator_mcp.py: def handle_error(self, request, client_address)
pub(crate) fn socket_error(addr: SocketAddr, error: &io::Error) {
    if !matches!(
        error.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::TimedOut
            | ErrorKind::WouldBlock
    ) {
        report_socket_error(addr, error);
    }
}

pub(crate) struct Connection {
    pub(crate) stream: TcpStream,
    pub(crate) buffer: Vec<u8>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) http09: bool,
    pub(crate) error: Option<io::Error>,
    pub(crate) log_context: Option<String>,
}

impl Drop for Connection {
    // CPython 3.13, Lib/socketserver.py: def shutdown_request(self, request)
    fn drop(&mut self) {
        drop(self.stream.shutdown(Shutdown::Write));
    }
}

impl Connection {
    // agiw/orchestrator_mcp.py: def handle(self)
    fn timeout(&self) -> io::Result<Duration> {
        let wait = self.deadline.map_or(SOCKET_TIMEOUT, |deadline| {
            SOCKET_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()))
        });
        if wait.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(wait)
    }

    // CPython 3.13, Lib/socket.py: def readinto(self, b)
    fn recv(&mut self, chunk: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(self.timeout()?))
            .map_err(|error| timeout_error(&self.stream, error))?;
        self.stream.read(chunk)
    }

    // CPython 3.13, Lib/socket.py: def readinto(self, b)
    fn fill(&mut self) -> Fill {
        let mut chunk = [0u8; 8192];
        match self.recv(&mut chunk) {
            Ok(0) => Fill::Eof,
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                Fill::Data
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => Fill::Data,
            Err(error) => {
                self.error = Some(error);
                Fill::Failed
            }
        }
    }

    // CPython 3.13, Lib/socket.py: SocketIO.readline(limit)
    fn line(&mut self, limit: usize) -> Line {
        loop {
            if let Some(at) = self.buffer.iter().position(|b| *b == b'\n') {
                if at + 1 > limit {
                    return Line::TooLong;
                }
                let rest = self.buffer.split_off(at + 1);
                return Line::Text(std::mem::replace(&mut self.buffer, rest));
            }
            if self.buffer.len() > limit {
                return Line::TooLong;
            }
            match self.fill() {
                Fill::Data => {}
                Fill::Failed => return Line::Failed,
                Fill::Eof if self.buffer.is_empty() => return Line::Closed,
                Fill::Eof => return Line::Text(std::mem::take(&mut self.buffer)),
            }
        }
    }

    // CPython 3.13, Lib/socket.py: SocketIO.readinto(b) until n bytes or EOF
    pub(crate) fn exact(&mut self, length: usize) -> Option<Vec<u8>> {
        while self.buffer.len() < length {
            if self.fill() != Fill::Data {
                return None;
            }
        }
        let rest = self.buffer.split_off(length);
        Some(std::mem::replace(&mut self.buffer, rest))
    }

    // agiw/orchestrator_mcp.py: def log_message(self, format_string, *args)
    fn log_message(&self, status: &str) {
        if let Some(context) = &self.log_context {
            let _ = writeln!(
                io::stderr().lock(),
                "{context} {}",
                crate::python_str::repr(&status.chars().take(40).collect::<String>())
            );
        }
    }

    // CPython 3.13, Lib/socketserver.py: def write(self, b)
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream
            .set_write_timeout(Some(self.timeout()?))
            .map_err(|error| timeout_error(&self.stream, error))?;
        self.stream.write_all(data)
    }

    // CPython 3.13, Lib/http/server.py: def send_response(self, code, message=None) and def end_headers(self)
    fn send(&mut self, status: u16, body: &[u8], headers: &[(&str, &str)]) {
        self.log_message(&status.to_string());
        if self.http09 {
            self.error = self.write(body).err();
            return;
        }
        let mut head = format!(
            "HTTP/1.0 {status} {}\r\nServer: agiw-orchestrator\r\nDate: {}\r\n",
            reason(status),
            civil_time::now().imf_fixdate()
        );
        for (key, value) in headers {
            head.push_str(&format!("{key}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        if !body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body);
        self.error = self.write(&bytes).err();
    }
}

enum Line {
    Text(Vec<u8>),
    TooLong,
    Closed,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fill {
    Data,
    Eof,
    Failed,
}

// CPython 3.13, Objects/unicodeobject.c: PyObject *PyUnicode_DecodeLatin1(const char *s, Py_ssize_t size, const char *errors)
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

// CPython 3.13, Lib/http/__init__.py: class HTTPStatus phrase
pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        414 => "URI Too Long",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        505 => "HTTP Version Not Supported",
        other => panic!("no reason phrase for {other}"),
    }
}

// CPython 3.13, Modules/_operator.c: static int _tscmp(const unsigned char *a, const unsigned char *b, Py_ssize_t len_a, Py_ssize_t len_b)
pub fn compare_digest(a: &[u8], b: &[u8]) -> bool {
    let left = if a.len() == b.len() { a } else { b };
    let mut result = u8::from(a.len() != b.len());
    for (x, y) in left.iter().zip(b) {
        result |= x ^ y;
    }
    result == 0
}

// agiw-suite, agiw/orchestrator_mcp.py: def _is_loopback(host: str) -> bool
pub fn is_loopback(host: &str) -> bool {
    match crate::ip_address::ip_address(host) {
        Some(address) => address.is_loopback(),
        None => host.to_lowercase() == "localhost",
    }
}

// CPython 3.13, Lib/http/server.py: def parse_request(self)
pub(crate) fn parse_request(connection: &mut Connection) -> Result<Request, Option<u16>> {
    let request_line = match connection.line(MAX_LINE) {
        Line::Text(raw) => latin1(&raw).trim_end_matches(['\r', '\n']).to_string(),
        Line::TooLong => return Err(Some(414)),
        Line::Closed | Line::Failed => return Err(None),
    };
    let words: Vec<&str> = request_line
        .split(crate::python_str::isspace)
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        return Err(None);
    }
    if words.len() >= 3 {
        let Some(version) = words[words.len() - 1].strip_prefix("HTTP/") else {
            return Err(Some(400));
        };
        let numbers: Vec<&str> = version.split('.').collect();
        let valid = numbers.len() == 2
            && numbers
                .iter()
                .all(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit()));
        if !valid {
            return Err(Some(400));
        }
        if numbers[0].parse::<u64>().expect("digits") >= 2 {
            return Err(Some(505));
        }
    }
    if !(2..=3).contains(&words.len()) {
        return Err(Some(400));
    }
    if words.len() == 2 && words[0] != "GET" {
        return Err(Some(400));
    }
    let mut path = words[1].to_string();
    if path.starts_with("//") {
        path = format!("/{}", path.trim_start_matches('/'));
    }
    if let Some(context) = &mut connection.log_context {
        let method = words[0].chars().take(16).collect::<String>();
        let logged_path = path.chars().take(160).collect::<String>();
        *context = format!(
            "{} {}",
            crate::python_str::repr(&method),
            crate::python_str::repr(&logged_path)
        );
    }
    if words.len() == 2 {
        connection.http09 = true;
        return Ok(Request {
            method: words[0].to_string(),
            path,
            headers: Vec::new(),
        });
    }
    let mut raw_headers = Vec::new();
    let mut count = 0usize;
    loop {
        let line = match connection.line(MAX_LINE) {
            Line::Text(raw) => raw,
            Line::TooLong => return Err(Some(431)),
            Line::Closed => Vec::new(),
            Line::Failed => return Err(None),
        };
        let end = matches!(line.as_slice(), b"\r\n" | b"\n" | b"");
        raw_headers.extend_from_slice(&line);
        count += 1;
        if count > MAX_HEADERS {
            return Err(Some(431));
        }
        if end {
            break;
        }
    }
    let headers = http_client::parse_headers(&raw_headers);
    Ok(Request {
        method: words[0].to_string(),
        path,
        headers,
    })
}

// agiw-suite, agiw/orchestrator_mcp.py: def _discard_known_body(self) -> None
fn discard_known_body(connection: &mut Connection, request: &Request) {
    let Some(raw) = request.header("Content-Length") else {
        return;
    };
    let Some(length) = int_from_str(raw) else {
        return;
    };
    if length <= 0 || length > MAX_BODY as i128 {
        return;
    }
    drop(connection.exact(length as usize));
}

// agiw-suite, agiw/orchestrator_mcp.py: def do_POST(self) -> None
fn do_post(connection: &mut Connection, request: &Request, settings: &Settings) {
    if request.path != "/mcp" {
        discard_known_body(connection, request);
        connection.send(404, b"", &[]);
        return;
    }
    if let Some(origin) = request.header("Origin") {
        if !settings
            .allow_origins
            .iter()
            .any(|allowed| allowed == origin)
        {
            discard_known_body(connection, request);
            connection.send(403, b"{\"error\":\"forbidden\"}", &[]);
            return;
        }
    }
    let authorization = request.header("Authorization").unwrap_or("");
    let authorized = authorization
        .strip_prefix("Bearer ")
        .is_some_and(|presented| compare_digest(presented.as_bytes(), settings.token.as_bytes()));
    if !authorized {
        discard_known_body(connection, request);
        connection.send(
            401,
            b"{\"error\":\"unauthorized\"}",
            &[("WWW-Authenticate", "Bearer")],
        );
        return;
    }
    let Some(length) = int_from_str(request.header("Content-Length").unwrap_or("0")) else {
        connection.send(400, b"", &[]);
        return;
    };
    if length < 0 || length > MAX_BODY as i128 {
        connection.send(413, b"", &[]);
        return;
    }
    let Some(raw) = connection.exact(length as usize) else {
        return;
    };
    connection.deadline = None;
    let parsed = match String::from_utf8(raw) {
        Ok(text) => json::loads(&text, json::LOADS),
        Err(_) => Parsed::Invalid,
    };
    let reply = match parsed {
        Parsed::Value(request) => dispatch(&settings.orchestrator, &request),
        Parsed::Invalid => Reply::Response(error(json::Value::Null, -32700, "Parse error")),
        Parsed::TooDeep => return,
    };
    match reply {
        Reply::Response(value) => connection.send(
            200,
            json::dumps(&value, json::DUMPS_COMPACT).as_bytes(),
            &[],
        ),
        Reply::Silent => connection.send(202, b"", &[]),
        Reply::Raised(_) => {}
    }
}

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn handle(connection: &mut Connection, settings: &Settings) {
    connection.deadline = Some(Instant::now() + REQUEST_DEADLINE);
    let request = match parse_request(connection) {
        Ok(request) => request,
        Err(None) => return,
        Err(Some(status)) => {
            connection.send(status, b"", &[("Connection", "close")]);
            return;
        }
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/healthz") => connection.send(200, b"{\"ok\":true}", &[]),
        ("GET" | "DELETE", "/mcp") => connection.send(405, b"", &[]),
        ("GET" | "DELETE", _) => connection.send(404, b"", &[]),
        ("POST", _) => do_post(connection, &request, settings),
        _ => connection.send(501, b"", &[("Connection", "close")]),
    }
}

// CPython 3.13, Lib/socketserver.py: def server_bind(self) with address_family = socket.AF_INET
pub fn bind(host: &str, port: u16) -> TcpListener {
    let address: SocketAddr = (host, port)
        .to_socket_addrs()
        .expect("getaddrinfo")
        .find(SocketAddr::is_ipv4)
        .expect("host has an AF_INET address");
    TcpListener::bind(address).expect("bind")
}

// agiw-suite, agiw/orchestrator_mcp.py: class _HttpServer(ThreadingHTTPServer) def process_request(self, request, client_address)
pub fn serve_forever(listener: TcpListener, mut settings: Settings) {
    settings.orchestrator.queue_dump_depth = 983;
    let settings = Arc::new(settings);
    let slots = Arc::new(AtomicUsize::new(0));
    loop {
        let (stream, addr) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) => {
                accept_backoff(&error);
                continue;
            }
        };
        let mut connection = Connection {
            stream,
            buffer: Vec::new(),
            deadline: None,
            http09: false,
            error: None,
            log_context: Some("'-' '-'".into()),
        };
        if slots.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            slots.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let settings = Arc::clone(&settings);
        let active = Arc::clone(&slots);
        if std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(move || {
                handle(&mut connection, &settings);
                if let Some(error) = &connection.error {
                    if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
                        connection.log_message("-");
                    } else {
                        socket_error(addr, error);
                    }
                }
                drop(connection);
                active.fetch_sub(1, Ordering::SeqCst);
            })
            .is_err()
        {
            slots.fetch_sub(1, Ordering::SeqCst);
            handle_error(addr, "RuntimeError", "can't start new thread");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::Config;

    // agiw-suite, agiw/orchestrator_mcp.py: def make_http_server(config: Config, orchestrator: Orchestrator | None = None) -> ThreadingHTTPServer
    fn start() -> SocketAddr {
        let listener = bind("127.0.0.1", 0);
        let address = listener.local_addr().expect("addr");
        let settings = Settings {
            orchestrator: Orchestrator::new(
                crate::checkout::fixture::root(),
                Config {
                    root: "/nonexistent/agiw-root".into(),
                    free_pool_call: None,
                    fleet_configs: Vec::new(),
                    gh: "gh".into(),
                    repos: Vec::new(),
                },
            ),
            token: "secret-token".to_string(),
            allow_origins: vec!["https://chatgpt.com".into()],
        };
        std::thread::spawn(move || serve_forever(listener, settings));
        address
    }

    fn exchange(address: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(address).expect("connect");
        stream.write_all(raw.as_bytes()).expect("send");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("read");
        answer
    }

    fn post(body: &str, extra: &str) -> String {
        format!(
            "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n{extra}\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn routes() {
        let address = start();
        assert!(
            exchange(address, "GET /healthz HTTP/1.1\r\n\r\n").ends_with("\r\n\r\n{\"ok\":true}")
        );
        assert!(exchange(address, "GET /mcp HTTP/1.1\r\n\r\n").starts_with("HTTP/1.0 405 "));
        assert!(exchange(address, "GET /x HTTP/1.1\r\n\r\n").starts_with("HTTP/1.0 404 "));
        assert!(exchange(address, "PUT /mcp HTTP/1.1\r\n\r\n").starts_with("HTTP/1.0 501 "));
        assert!(exchange(address, "GET /healthz HTTP/2.0\r\n\r\n").starts_with("HTTP/1.0 505 "));
        let ping = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        assert!(exchange(address, &post(ping, "")).starts_with("HTTP/1.0 401 "));
        assert!(
            exchange(address, &post(ping, "Authorization: Bearer wrong\r\n"))
                .contains("WWW-Authenticate: Bearer")
        );
        assert!(exchange(
            address,
            &post(
                ping,
                "Authorization: Bearer secret-token\r\nOrigin: https://evil.example\r\n"
            )
        )
        .starts_with("HTTP/1.0 403 "));
        let ok = exchange(
            address,
            &post(
                ping,
                "Authorization: Bearer secret-token\r\nOrigin: https://chatgpt.com\r\n",
            ),
        );
        assert!(
            ok.starts_with("HTTP/1.0 200 ")
                && ok.ends_with("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}"),
            "{ok}"
        );
        let note = exchange(
            address,
            &post(
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}",
                "Authorization: Bearer secret-token\r\n",
            ),
        );
        assert!(note.starts_with("HTTP/1.0 202 "));
        let parse = exchange(
            address,
            &post("{", "Authorization: Bearer secret-token\r\n"),
        );
        assert!(parse.ends_with("{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}"));
        let big = format!("POST /mcp HTTP/1.1\r\nAuthorization: Bearer secret-token\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert!(exchange(address, &big).starts_with("HTTP/1.0 413 "));
    }

    #[test]
    fn slow_request_is_dropped() {
        let address = start();
        let mut stream = TcpStream::connect(address).expect("connect");
        stream.write_all(b"POST /mcp HTTP/1.1\r\n").expect("send");
        let started = Instant::now();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("read");
        assert!(answer.is_empty());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn digest_and_loopback() {
        assert!(compare_digest(b"abc", b"abc"));
        assert!(!compare_digest(b"abc", b"abd"));
        assert!(!compare_digest(b"ab", b"abc"));
        assert!(!compare_digest(b"", b"a"));
        assert!(is_loopback("127.0.0.2") && is_loopback("::1") && is_loopback("LocalHost"));
        assert!(!is_loopback("0.0.0.0") && !is_loopback("example.com"));
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    #[kani::proof]
    #[kani::unwind(5)]
    fn compare_digest_is_equality() {
        let a: [u8; 3] = kani::any();
        let b: [u8; 3] = kani::any();
        let la: usize = kani::any();
        let lb: usize = kani::any();
        kani::assume(la <= 3 && lb <= 3);
        assert_eq!(compare_digest(&a[..la], &b[..lb]), a[..la] == b[..lb]);
    }
}
