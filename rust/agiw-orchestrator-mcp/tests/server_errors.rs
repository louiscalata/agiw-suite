#[path = "server/findings.rs"]
mod findings;
pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool};
use agiw_orchestrator_mcp::server::{
    handler::{Handler, MonitorServer},
    SnapshotStore,
};
use findings::{options, Running, WAIT};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use suite_oracle::{corpus, Oracle};

const ORACLE: &str = include_str!("server_errors.pyfragment");
const HOST: &str = "127.0.0.1:0";
const PATH: &str = "/api/models/control";

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn methods() -> Vec<String> {
    let mut methods = [
        "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "get", "post", "<'&\">", "Xé",
    ]
    .map(String::from)
    .to_vec();
    let (mut rng, cases) = corpus(16);
    for _ in 0..cases {
        let mut method = String::from("X");
        for _ in 0..rng.below(25) {
            method.push(*rng.choice(&['a', 'B', '\'', '"', '<', '&', '>', '\\', 'é', '\0']));
        }
        methods.push(method);
    }
    methods
}

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn request(method: &str, host: &str) -> String {
    format!("{method} {PATH} HTTP/1.1\r\nHost: {host}\r\nConnection: keep-alive\r\n\r\n")
}

// CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

#[test]
// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn unsupported_dispatch() {
    let mut oracle = Oracle::new(ORACLE);
    let handler = Handler::new(0, SnapshotStore::new().into(), options(&oracle.home));
    for method in methods() {
        for host in [HOST, "invalid"] {
            for (verb, host) in [(method.as_str(), host), ("GET", HOST)] {
                let expected = oracle.ask(&Array(vec![Bool(false), s(request(verb, host))]));
                let reply = handler
                    .dispatch(
                        verb,
                        PATH,
                        &[
                            ("Host".into(), host.into()),
                            ("Connection".into(), "keep-alive".into()),
                        ],
                        |_| None,
                    )
                    .unwrap();
                let mut fields = vec![s(format!("HTTP/1.0 {} {}", reply.status, reply.reason()))];
                let headers = reply.headers();
                let closes = !headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("Connection") && v.eq_ignore_ascii_case("keep-alive")
                });
                fields.extend(headers.into_iter().map(|(k, v)| s(format!("{k}: {v}"))));
                assert_eq!(
                    Array(vec![Array(fields), s(latin1(&reply.payload)), Bool(closes)]),
                    expected,
                    "{verb:?} {host}"
                );
            }
        }
    }
}

// server.py: def process_request_thread(self, request, client_address)
fn wire(port: u16, raw: &str) -> Value {
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    let raw = raw.replace(
        "Host: 127.0.0.1:0\r\n",
        &format!("Host: 127.0.0.1:{port}\r\n"),
    );
    stream
        .write_all(&raw.chars().map(|c| c as u8).collect::<Vec<_>>())
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let text = latin1(&response);
    let mut fields = Vec::new();
    let mut body = text.as_str();
    if let Some((head, payload)) = text.split_once("\r\n\r\n") {
        fields.extend(
            head.split("\r\n")
                .filter(|line| !line.starts_with("Server:") && !line.starts_with("Date:"))
                .map(s),
        );
        body = payload;
    }
    Array(vec![Array(fields), s(body), Bool(true)])
}

#[test]
// CPython 3.13, Lib/http/server.py: def parse_request(self)
fn errors_loopback() {
    let mut oracle = Oracle::new(ORACLE);
    let monitor =
        MonitorServer::new(0, SnapshotStore::new().into(), options(&oracle.home)).unwrap();
    let port = monitor.port();
    let _running = Running::start(&monitor);
    let mut requests = vec![
        "bad\r\n".to_owned(),
        "POST /\r\n".into(),
        "GET / extra HTTP/1.1\r\n".into(),
        "HEAD / HTTP/2.0\r\n".into(),
        "GET / HTTP/1.x\r\n".into(),
        "PUT / HTTP/0.9\r\n\r\n".into(),
        format!("GET /{} HTTP/1.0\r\n", "x".repeat(65521)),
        format!("GET / HTTP/1.1\r\nX: {}\r\n", "x".repeat(65532)),
        format!("HEAD / HTTP/1.1\r\nX: {}\r\n", "x".repeat(65532)),
        format!("HEAD / HTTP/1.1\r\n{}\r\n", "A: x\r\n".repeat(100)),
        format!("GET / HTTP/1.1\r\n{}\r\n", "A: x\r\n".repeat(100)),
    ];
    for method in methods() {
        requests.extend([request(&method, HOST), request(&method, "invalid")]);
    }
    for raw in requests {
        for raw in [&raw, &request("GET", HOST)] {
            let expected = oracle.ask(&Array(vec![Bool(true), s(raw)]));
            assert_eq!(wire(port, raw), expected, "{:.48}", raw);
        }
    }
}
