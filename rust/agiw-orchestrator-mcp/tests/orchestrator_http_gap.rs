mod fixture_dir;
pub mod suite_oracle;

use agiw_orchestrator_mcp::http::{Settings, MAX_BODY, MAX_CONNECTIONS, MAX_LINE};
use agiw_orchestrator_mcp::json::{self, PyStr, Value};
use agiw_orchestrator_mcp::orchestrator_http::{make_http_server, HttpServer, Tools};
use agiw_orchestrator_mcp::process::{run_os, Outcome};
use fixture_dir::FixtureDir;
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, soup, Oracle};

const WAIT: Duration = Duration::from_secs(5);
const AUTH: &str = "Authorization: Bearer sample\r\n";

struct Fake;

impl Tools for Fake {
    // agiw/orchestrator_mcp.py: def tool_schemas(self)
    fn tool_schemas(&self) -> Value {
        Value::Array(vec![Value::object(vec![("name", Value::string("echo"))])])
    }

    // agiw/orchestrator_mcp.py: def call_tool(self, name, arguments)
    fn call_tool(&self, name: &PyStr, arguments: &Value) -> Value {
        if name == "delay" {
            std::thread::sleep(Duration::from_millis(2300));
        }
        Value::object(vec![
            ("name", Value::string(name)),
            ("arguments", arguments.clone()),
        ])
    }
}

// agiw/orchestrator_mcp.py: def _handler_class(orchestrator, token, allow_origins)
fn settings(token: &str) -> Settings<Fake> {
    Settings {
        orchestrator: Fake,
        token: token.into(),
        allow_origins: vec!["allowed".into()],
    }
}

struct Servers {
    python: Oracle,
    address: SocketAddr,
    rust: HttpServer<Fake>,
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn local_server() -> HttpServer<Fake> {
    (0..32)
        .find_map(|_| {
            let server = make_http_server("127.0.0.1", 0, settings("sample")).expect("bind");
            (server.listener.local_addr().expect("address").port() >= 40000).then_some(server)
        })
        .expect("ephemeral port")
}

impl Servers {
    // agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
    fn new() -> Self {
        let mut python = Oracle::new(include_str!("orchestrator_http_gap.pyfragment"));
        let answer = python.ask(&Value::string("port"));
        let port: u16 = answer.as_str().expect("port").parse().expect("number");
        assert!(port >= 40000);
        let address = ([127, 0, 0, 1], port).into();
        let rust = local_server();
        rust.listener
            .set_nonblocking(true)
            .expect("nonblocking accept");
        Self {
            python,
            address,
            rust,
        }
    }

    // agiw/orchestrator_mcp.py: def process_request(self, request, client_address)
    fn clients(&mut self) -> [TcpStream; 2] {
        let streams = [
            self.address,
            self.rust.listener.local_addr().expect("address"),
        ]
        .map(|addr| {
            let stream = TcpStream::connect_timeout(&addr, WAIT).expect("connect");
            stream.set_write_timeout(Some(WAIT)).expect("write timeout");
            stream.set_read_timeout(Some(WAIT)).expect("read timeout");
            stream
        });
        assert_eq!(self.python.ask(&Value::string("accept")), Value::Null);
        let (stream, addr) = self.rust.listener.accept().expect("queued connection");
        self.rust.process_request(stream, addr).expect("worker");
        streams
    }

    // agiw/orchestrator_mcp.py: def handle(self)
    fn compare(&mut self, raw: &[u8]) -> Vec<u8> {
        let mut clients = self.clients();
        for client in &mut clients {
            client.write_all(raw).expect("request");
        }
        let [python, rust] = clients.map(response);
        assert_eq!(
            rust,
            python,
            "request {:?}",
            String::from_utf8_lossy(&raw[..raw.len().min(180)])
        );
        python
    }
}

// agiw/orchestrator_mcp.py: def handle(self)
fn update_read_timeout(stream: &TcpStream, timeout: Duration) {
    assert!(!timeout.is_zero(), "read deadline expired");
    match stream.set_read_timeout(Some(timeout)) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::InvalidInput => {}
        Err(error) => panic!("read timeout: {error}"),
    }
}

// agiw/orchestrator_mcp.py: def _send(self, status, body=b"", headers=None)
fn response(mut stream: TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let deadline = Instant::now() + WAIT;
    let mut chunk = [0; 8192];
    loop {
        update_read_timeout(&stream, deadline.saturating_duration_since(Instant::now()));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == ErrorKind::ConnectionReset => break,
            Err(error) => panic!("response: {error}"),
        }
    }
    if bytes.starts_with(b"HTTP/") {
        let date = b"\r\nDate: ";
        let start = bytes
            .windows(date.len())
            .position(|w| w == date)
            .expect("date")
            + date.len();
        assert_eq!(&bytes[start + 25..start + 31], b" GMT\r\n");
        bytes[start..start + 25].fill(b' ');
    }
    bytes
}

// agiw/orchestrator_mcp.py: def do_POST(self)
fn post(body: &str) -> String {
    format!(
        "POST /mcp HTTP/1.1\r\n{AUTH}Origin: allowed\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn startup_failures_match_python_final_line() {
    let home = &FixtureDir::new("agiw-http-start-").0;
    let root = home.join("root");
    std::fs::create_dir(&root).expect("temporary root");
    let token = home.join("credential");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&token)
        .expect("private fixture")
        .write_all(b"sample\n")
        .expect("fixture contents");
    let env = [
        ("HOME".into(), home.as_os_str().to_owned()),
        ("TMPDIR".into(), home.as_os_str().to_owned()),
        ("PATH".into(), home.as_os_str().to_owned()),
    ];
    let held = local_server();
    let occupied = held
        .listener
        .local_addr()
        .expect("address")
        .port()
        .to_string();
    for (host, port, code, prefix) in [
        ("127.0.0.1", occupied.as_str(), 1, "OSError: [Errno "),
        ("127.0.0.1", "65536", 1, "OverflowError: "),
        ("0.0.0.0", "65536", 2, "host must be a loopback address"),
    ] {
        let launch = |mut argv: Vec<OsString>| {
            argv.extend([
                "--host".into(),
                host.into(),
                "--port".into(),
                port.into(),
                "--root".into(),
                root.as_os_str().to_owned(),
                "--token-file".into(),
                token.as_os_str().to_owned(),
            ]);
            match run_os(&argv, Some(home), &env, WAIT) {
                Outcome::Exited {
                    code: actual,
                    stdout,
                    stderr,
                } => {
                    assert_eq!(actual, Some(code), "{host} {port}: {stderr}");
                    assert!(stdout.is_empty());
                    stderr
                }
                other => panic!("startup {host} {port}: {other:?}"),
            }
        };
        let python = launch(vec![
            suite_oracle::oracle_io::python().into_os_string(),
            "-I".into(),
            "-B".into(),
            "-c".into(),
            include_str!("orchestrator_main.pyfragment").into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../..").into(),
        ]);
        let last = python.lines().last().expect("Python diagnostic");
        assert!(last.starts_with(prefix), "{python}");
        let rust = launch(vec![env!("CARGO_BIN_EXE_agiw-orchestrator").into()]);
        assert_eq!(rust, format!("{last}\n"), "{host} {port}");
    }
}

#[test]
// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn missing_auth_is_refused_even_with_no_auth() {
    let mut python = Oracle::new(include_str!("orchestrator_http_gap.pyfragment"));
    for missing in [Value::Null, Value::string("")] {
        let expected = python.ask(&missing);
        let error = make_http_server("127.0.0.1", 0, settings(""))
            .err()
            .expect("missing credential");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(Value::string(error.to_string()), expected);
    }
}

#[test]
// agiw/orchestrator_mcp.py: def _handler_class(orchestrator, token, allow_origins)
fn wire_errors_and_http_versions() {
    let mut servers = Servers::new();
    for raw in [
        "HEAD /mcp HTTP/1.1\r\n\r\n".to_string(),
        "A<&> /mcp HTTP/1.1\r\n\r\n".into(),
        "GET / HTTP/01.2.3\r\n\r\n".into(),
        "GET / HTTP/02.0001\r\n\r\n".into(),
        "GET /x y HTTP/1.0\r\n\r\n".into(),
        "DELETE /test\r\n".into(),
        "GET /healthz HTTP/0.9\r\n\r\n".into(),
        "GET /healthz HTTP/1.1\r\nConnection: keep-alive\r\n\r\nDELETE /mcp HTTP/1.1\r\n\r\n"
            .into(),
        "DELETE ///mcp HTTP/1.1\r\nOrigin: denied\r\n\r\n".into(),
        format!("GET /{}\r\n", "x".repeat(MAX_LINE - 6)),
        format!("GET / HTTP/1.0\r\nX: {}\r\n", "x".repeat(MAX_LINE - 4)),
        format!("HEAD / HTTP/1.0\r\n{}\r\n", "X: y\r\n".repeat(100)),
    ] {
        assert!(!servers.compare(raw.as_bytes()).is_empty());
    }
}

#[test]
// agiw/orchestrator_mcp.py: def do_POST(self)
fn first_header_wins_and_rejections_precede_body_validation() {
    let mut servers = Servers::new();
    for (path, headers, length) in [
        ("/mcp?x", "Origin: denied\r\n", "bad"),
        ("/mcp", "Origin: denied\r\nOrigin: allowed\r\n", "-2"),
        ("/mcp", "Origin: allowed\r\n", "bad"),
        (
            "/mcp",
            "Authorization: Bearer other\r\nAuthorization: Bearer sample\r\n",
            "65536_0",
        ),
        (
            "/mcp",
            "Authorization: Bearer sample\r\nauthorization: invalid\r\n",
            "-0",
        ),
        ("/mcp", AUTH, "0\r\nContent-Length: 7"),
        ("/mcp", AUTH, "1__0"),
        (
            "/mcp",
            AUTH,
            "9_999_999_999_999_999_999_999_999_999_999_999_999_999",
        ),
    ] {
        let raw = format!("POST {path} HTTP/1.1\r\n{headers}Content-Length: {length}\r\n\r\n");
        assert!(!servers.compare(raw.as_bytes()).is_empty());
    }
    let body = r#"{"jsonrpc":"2.0","method":"tools/list","id":0}"#;
    let padding = " ".repeat(MAX_BODY - body.len());
    let raw = format!("POST /mcp HTTP/1.1\r\n{AUTH}Content-Length: +65_536\r\n\r\n{body}{padding}");
    assert!(servers
        .compare(raw.as_bytes())
        .starts_with(b"HTTP/1.0 200 "));
    let mut clients = servers.clients();
    for stream in &mut clients {
        stream
            .write_all(
                format!("POST /mcp HTTP/1.1\r\n{AUTH}Content-Length: 9\r\n\r\n{{}}").as_bytes(),
            )
            .expect("short body");
        stream.shutdown(Shutdown::Write).expect("short EOF");
    }
    assert_eq!(clients.map(response), [vec![], vec![]]);
}

#[test]
// agiw/orchestrator_mcp.py: def _discard_known_body(self)
fn rejected_posts_wait_for_the_declared_body() {
    let mut servers = Servers::new();
    for (path, headers, status) in [
        ("/missing", "Origin: denied\r\n", "404"),
        ("/mcp", "Origin: denied\r\n", "403"),
        ("/mcp", "", "401"),
    ] {
        let mut streams = servers.clients();
        let partial = format!("POST {path} HTTP/1.0\r\n{headers}Content-Length: +0_2\r\n\r\n{{");
        for stream in &mut streams {
            stream.write_all(partial.as_bytes()).expect("first part");
            update_read_timeout(stream, Duration::from_millis(60));
        }
        for stream in &mut streams {
            assert!(
                matches!(stream.peek(&mut [0]), Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
            );
            stream.write_all(b"}").expect("last byte");
        }
        let [python, rust] = streams.map(response);
        assert!(python.starts_with(format!("HTTP/1.0 {status} ").as_bytes()));
        assert_eq!(rust, python);
    }
}

#[test]
// agiw/orchestrator_mcp.py: def do_POST(self)
fn tool_envelopes_and_json_boundaries() {
    let mut servers = Servers::new();
    let (mut rng, count) = corpus(24);
    let bodies = [
        r#"{"method":"ping","method":"tools/call","jsonrpc":"2.0","id":-0,"params":{"name":"echo","arguments":[NaN,Infinity,-Infinity,1e999,"\ud800"]}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"echo"}}"#.into(),
        r#"{"jsonrpc":"2.0","method":"tools/call","params":null}"#.into(),
        format!(r#"{{"jsonrpc":"2.0","id":{},"method":"ping"}}"#, "9".repeat(4300)),
        "9".repeat(4301),
        "[{},null]".into(),
    ];
    for body in bodies {
        assert!(servers
            .compare(post(&body).as_bytes())
            .starts_with(b"HTTP/1.0 "));
    }
    for _ in 0..count {
        let text = json::dumps(&Value::string(soup(&mut rng, 12)), json::DUMPS_COMPACT);
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":{text},"method":"tools/call","params":{{"name":"echo","arguments":{{"value":{text}}}}}}}"#
        );
        assert!(servers
            .compare(post(&body).as_bytes())
            .starts_with(b"HTTP/1.0 200 "));
    }
}

#[test]
// agiw/orchestrator_mcp.py: def do_POST(self)
fn exceptions_close_only_the_current_connection() {
    let mut servers = Servers::new();
    let depth = json::DEPTH_LIMIT + 1;
    let deep = "[".repeat(depth) + &"]".repeat(depth);
    let invalid =
        r#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":[]}}"#;
    for body in [deep.as_str(), invalid] {
        assert!(servers.compare(post(body).as_bytes()).is_empty());
    }
    assert_eq!(
        servers.python.ask(&Value::string("exceptions")),
        Value::Array(vec![
            Value::string("RecursionError"),
            Value::string("TypeError")
        ])
    );
    assert!(servers
        .compare(b"GET /healthz HTTP/1.0\r\n\r\n")
        .starts_with(b"HTTP/1.0 200 "));
}

#[test]
// agiw/orchestrator_mcp.py: def handle(self)
fn admitted_tool_outlives_dripping_input() {
    let mut servers = Servers::new();
    let mut drip = servers.clients();
    let mut tool = servers.clients();
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"delay"}}"#;
    for client in &mut tool {
        client.write_all(post(body).as_bytes()).expect("call");
    }
    for stream in &mut drip {
        stream
            .write_all(format!("POST /mcp HTTP/1.1\r\n{AUTH}Content-Length: 64\r\n\r\n").as_bytes())
            .expect("headers");
    }
    for stream in &drip {
        update_read_timeout(stream, Duration::from_millis(80));
    }
    let start = Instant::now();
    let mut closed = [false; 2];
    while !closed.iter().all(|done| *done) {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "drip survived watchdog"
        );
        for (stream, done) in drip.iter_mut().zip(&mut closed) {
            if *done {
                continue;
            }
            let _ = stream.write_all(b" ");
            match stream.read(&mut [0]) {
                Ok(0) => *done = true,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => *done = true,
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    continue
                }
                result => panic!("unexpected drip response {result:?}"),
            }
            assert!(
                start.elapsed() >= Duration::from_millis(1400),
                "early close"
            );
        }
    }
    let [python, rust] = tool.map(response);
    assert!(python.starts_with(b"HTTP/1.0 200 "));
    assert_eq!(rust, python);
}

#[test]
// agiw/orchestrator_mcp.py: def process_request(self, request, client_address)
fn excess_connections_close_before_dispatch() {
    let mut servers = Servers::new();
    let mut held: Vec<_> = (0..MAX_CONNECTIONS).map(|_| servers.clients()).collect();
    let overflow = servers.clients();
    assert_eq!(overflow.map(response), [vec![], vec![]]);
    for stream in held.iter_mut().flatten() {
        stream
            .write_all(b"DELETE /healthz HTTP/1.0\r\n\r\n")
            .expect("admitted");
    }
    for clients in held {
        let [python, rust] = clients.map(response);
        assert!(python.starts_with(b"HTTP/1.0 404 "));
        assert_eq!(rust, python);
    }
}
