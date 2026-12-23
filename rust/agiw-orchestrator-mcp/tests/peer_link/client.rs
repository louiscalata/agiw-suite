use super::{fuzz, oracle, outcome, Temp};
use crate::fuzz_support::soup;
use agiw_orchestrator_mcp::json::PyStr;
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::peer_link::client::{
    control_request_with, fetch_status, http_with, socket_deadline, Request, Response,
};
use agiw_orchestrator_mcp::peer_link::crypto::{
    control_server_proof, hex, hmac_hex, reply_header, Subkeys,
};
use agiw_orchestrator_mcp::peer_link::try_canonical;
use agiw_orchestrator_mcp::sha256;
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::time::Duration;
use Value::{Array, Bool, Float, Null};

const SCRIPT: &str = include_str!("../peer_link_client.pyfragment");
const STATUS: &str =
    r#"{"schemaVersion":1,"host":"mac","observedAt":"2023-11-14T22:13:20Z","models":[]}"#;

struct Wire<'a> {
    response: &'a [u8],
    sent: Vec<u8>,
}

impl Read for Wire<'_> {
    // peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        self.response.read(target)
    }
}

impl Write for Wire<'_> {
    // peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.sent.write(data)
    }
    // peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn fields(headers: &[(String, String)]) -> Value {
    Value::Object(
        headers
            .iter()
            .map(|(k, v)| (k.into(), Value::string(v)))
            .collect(),
    )
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn compare(cases: &[Value], actual: &[Value]) {
    let home = Temp::new();
    assert_eq!(cases.len(), actual.len());
    for (i, (got, want)) in actual
        .iter()
        .zip(oracle(SCRIPT, cases, &home.0))
        .enumerate()
    {
        assert_eq!(got, &want, "peer client case {i}");
    }
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn http_framing_and_wire_bytes() {
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    let mut add = |req: Request<PyStr>, raw: &str, keep: bool| {
        let mut wire = Wire {
            response: raw.as_bytes(),
            sent: Vec::new(),
        };
        let reply = http_with(&req, &mut wire, keep).map(|(r, reuse)| {
            Array(vec![
                Value::integer(r.status.into()),
                fields(&r.headers),
                Value::string(hex(&r.body)),
                Bool(reuse),
            ])
        });
        actual.push(Array(vec![
            outcome(reply),
            Array(vec![Value::string(hex(&wire.sent))]),
        ]));
        let (name, value) = &req.headers[0];
        cases.push(Array(vec![
            Value::string("transport"),
            Value::string(req.method),
            Value::string(req.path),
            Value::string(name),
            Value::string(value),
            Value::string(String::from_utf8(req.body).expect("body")),
            Value::integer(req.limit as i128),
            Bool(keep),
            Value::string(raw),
        ]));
    };
    let req = Request {
        address: "127.0.0.1".into(),
        port: 0,
        method: "GET".into(),
        path: "/fixture".into(),
        headers: vec![("X-Fixture".into(), "sample".into())],
        body: Vec::new(),
        limit: 128,
    };
    for response in [
        "",
        "garbage\n",
        "HTTP/2.0 200 OK\r\n\r\n",
        "HTTP/1.1 99 OK\n\n",
        "HTTP/1.1 200 OK\r\n\r\nab",
        "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nab",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 OK\nContent-Length: 2\n\nab",
        "HTTP/1.1 200 OK\r\nX-A: old\r\nx-a: new\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
    ] {
        add(req.clone(), response, true);
    }
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    for body in [
        "1\r\nx\r\n2;ext\r\nyz\r\n0\r\n\r\n",
        "3\r\nfoo\r\n0\r\nX-Trailer: yes\r\n\r\n",
        "3\r\nab",
        "3\r\nabc\r\nz\r\n",
        "-2\n",
        "0\n",
        "bad\r\n",
        "1\r\nx",
    ] {
        add(req.clone(), &format!("{chunked}{body}"), true);
    }
    for raw in [
        "A".repeat(65537),
        format!("HTTP/1.1 200 OK\r\n{}\r\n", "X: value\r\n".repeat(100)),
        "HTTP/1.1 100 Interim\r\n\r\n".repeat(100),
        format!("{chunked}0\r\n{}\r\n", "X: value\r\n".repeat(101)),
        format!("{chunked}2000\r\n{}\r\n0\r\n\r\n", "a".repeat(8192)),
    ] {
        add(req.clone(), &raw, false);
    }
    let Value::String(lone) = &mut super::parse(r#""\ud800""#) else {
        panic!("surrogate fixture")
    };
    let lone = std::mem::take(lone);
    for (path, name, value) in [
        (lone.clone(), "X".into(), "fixture".into()),
        ("/".into(), lone.clone(), "fixture".into()),
        ("/".into(), "X".into(), lone.clone()),
        ("/".into(), "X".into(), PyStr::from("a") + &lone + "☃"),
    ] {
        let trial = Request {
            path,
            headers: vec![(name, value)],
            ..req.clone()
        };
        add(trial, "HTTP/1.1 204 No Content\r\n\r\n", false);
    }
    for (method, path, name, value) in [
        ("POST", "/test", "X", "fixture"),
        ("GET", "/bad path", "X", "fixture"),
        ("GET", "/é", "X", "fixture"),
        ("GET", "/☃☃", "X", "fixture"),
        ("G\nET", "/", "X", ""),
        ("GET", "/", "X:Y", ""),
        ("GET", "/", "X", "bad\nvalue"),
        ("GET", "/", "X", "ÿ"),
        ("POST", "/", "X", "☃"),
    ] {
        let trial = Request {
            method: method.into(),
            path: path.into(),
            headers: vec![(name.into(), value.into())],
            ..req.clone()
        };
        add(trial, "HTTP/1.1 204 No Content\r\n\r\n", false);
    }
    for _ in 0..count {
        let body = soup(&mut rng, 12);
        let length = body.len();
        let raw = match rng.below(5) {
            0 => format!("{chunked}{length:x}\r\n{body}\r\n0\r\n\r\n"),
            1 => format!("HTTP/1.1 304 Not Modified\nContent-Length: {length}\n\n{body}"),
            2 => format!("HTTP/1.0 403 Denied\nContent-Length: bad\n\n{body}"),
            _ => format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                rng.below(length + 5)
            ),
        };
        let method = *rng.choice(&["GET", "POST", "HEAD", "PUT"]);
        let trial = Request {
            method: method.into(),
            limit: rng.below(length + 3),
            body: if method == "POST" {
                body.into_bytes()
            } else {
                Vec::new()
            },
            ..req.clone()
        };
        add(trial, &raw, rng.below(2) == 0);
    }
    let (mut rng, count) = crate::suite_oracle::corpus(16);
    let oversized = [9_223_372_037, 10_000_000_000, u64::MAX];
    for seconds in oversized
        .into_iter()
        .chain((0..count).map(|_| rng.next_u64().max(oversized[0])))
    {
        cases.push(Array(vec![
            Value::string("deadline"),
            Value::integer(seconds.into()),
        ]));
        let result = socket_deadline(Duration::from_secs(seconds)).map(|_| Null);
        actual.push(Array(vec![outcome(result), Array(vec![])]));
    }
    compare(&cases, &actual);
}

// peer_link.py: def fetch_status(link_key, me, address, port, peer_node, peer_host, now)
fn record(req: &Request, keep: bool) -> Value {
    let record = Array(vec![
        Value::string(&req.address),
        Value::integer(req.port.into()),
        Value::string(&req.method),
        Value::string(&req.path),
        fields(&req.headers),
        Value::string(hex(&req.body)),
        Value::integer(req.limit as i128),
        Bool(keep),
    ]);
    Value::string(sha256::hexdigest(
        &try_canonical(&record).expect("fixture record"),
    ))
}

#[test]
// peer_link.py: def fetch_status(link_key, me, address, port, peer_node, peer_host, now)
fn signed_status_request_and_reply() {
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    let modes = [
        "ok",
        "denied",
        "tampered",
        "missing",
        "other",
        "nonascii",
        "stale",
        "duplicate",
        "malformed",
    ];
    for i in 0..modes.len() + count {
        let mode = *modes.get(i).unwrap_or_else(|| rng.choice(&modes));
        let body = match mode {
            "duplicate" => r#"{"a":1,"a":2}"#,
            "malformed" => "{",
            _ => STATUS,
        };
        let now = 1_700_000_000.0
            + if mode == "stale" {
                61.0
            } else {
                (rng.below(10000) as f64) / 1024.0
            };
        let trace = RefCell::new(Vec::new());
        let nc = RefCell::new(String::new());
        let result = fetch_status(
            b"fixture",
            "client",
            ("127.0.0.1", 0),
            ("server", "mac"),
            now,
            &|req| {
                trace.borrow_mut().push(record(req, false));
                let nonce = &req
                    .headers
                    .iter()
                    .find(|(key, _)| key == "X-Agiw-Nonce")
                    .expect("nonce")
                    .1;
                nc.replace(nonce.clone());
                let mut message = reply_header(nonce, "server", "client");
                message.extend_from_slice(body.as_bytes());
                let mut signature = hmac_hex(&Subkeys::new(b"fixture").reply, &message);
                if mode == "tampered" {
                    signature.push('0');
                }
                if mode == "nonascii" {
                    signature = "é".into();
                }
                let node = if mode == "other" { "other" } else { "server" };
                let mut headers = vec![("x-agiw-node".into(), node.into())];
                if mode != "missing" {
                    headers.push(("x-agiw-sig".into(), signature));
                }
                Ok(Response {
                    status: if mode == "denied" { 403 } else { 200 },
                    headers,
                    body: body.as_bytes().to_vec(),
                })
            },
            &|| now,
        );
        cases.push(Array(vec![
            Value::string("fetch"),
            Value::string(mode),
            Value::string(nc.into_inner()),
            Float(now),
            Value::string(body),
        ]));
        actual.push(Array(vec![outcome(result), Array(trace.into_inner())]));
    }
    compare(&cases, &actual);
}

#[test]
// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
fn authenticate_before_control() {
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    let modes = [
        "ok",
        "empty",
        "conflict",
        "malformed",
        "format",
        "unverified",
        "nonascii",
        "denied",
        "closed",
        "invalid",
        "oversized",
    ];
    for i in 0..modes.len() + count {
        let mode = *modes.get(i).unwrap_or_else(|| rng.choice(&modes));
        let body = match mode {
            "empty" => "",
            "invalid" => "{",
            _ => r#"{"answer":true}"#,
        };
        let payload = (i % 2 == 0).then(|| {
            Value::object(vec![
                ("z", Value::string(soup(&mut rng, 6))),
                ("a", Bool(true)),
            ])
        });
        let mut trace = Vec::new();
        let mut nc = String::new();
        let deadline = if mode == "oversized" {
            9_223_372_037
        } else {
            20
        };
        let method = if payload.is_some() { "POST" } else { "GET" };
        let result = control_request_with(
            "fixture",
            0,
            method,
            "/control/test",
            payload.as_ref(),
            512,
            |req, keep| {
                if !keep {
                    socket_deadline(Duration::from_secs(deadline))?;
                }
                trace.push(record(req, keep));
                if req.path != "/control/hello" {
                    return Ok((
                        Response {
                            status: if mode == "conflict" { 409 } else { 200 },
                            headers: Vec::new(),
                            body: body.as_bytes().to_vec(),
                        },
                        false,
                    ));
                }
                nc = req.headers[0].1.clone();
                let ns = if mode == "format" {
                    "A".repeat(32)
                } else {
                    "a".repeat(32)
                };
                let mut proof = control_server_proof("fixture", &nc, &ns);
                if mode == "unverified" {
                    proof.push('0');
                }
                if mode == "nonascii" {
                    proof = "é".into();
                }
                let body = if mode == "malformed" {
                    b"{".to_vec()
                } else {
                    try_canonical(&Value::object(vec![
                        ("ns", Value::string(ns)),
                        ("proof", Value::string(proof)),
                    ]))?
                };
                Ok((
                    Response {
                        status: if mode == "denied" { 401 } else { 200 },
                        headers: Vec::new(),
                        body,
                    },
                    mode != "closed",
                ))
            },
        )
        .map(|(status, doc)| Array(vec![Value::integer(status.into()), doc]));
        cases.push(Array(vec![
            Value::string("control"),
            Value::string(mode),
            Value::string(nc),
            payload.unwrap_or(Null),
            Value::string(body),
            Value::integer(deadline.into()),
        ]));
        actual.push(Array(vec![outcome(result), Array(trace)]));
    }
    compare(&cases, &actual);
}

struct FailedSocket {
    on_write: bool,
    error: io::ErrorKind,
}

impl Read for FailedSocket {
    // CPython 3.13, Lib/socket.py: def readinto(self, b)
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(self.error, "fixture"))
    }
}

impl Write for FailedSocket {
    // CPython 3.13, Lib/http/client.py: def send(self, data)
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.on_write {
            Err(io::Error::new(self.error, "fixture"))
        } else {
            Ok(bytes.len())
        }
    }

    // Rust std::io::Write::flush
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn socket_reset_errors() {
    use io::ErrorKind;
    let req = Request::<String> {
        address: "127.0.0.1".into(),
        port: 0,
        method: "GET".into(),
        path: "/".into(),
        headers: vec![],
        body: vec![],
        limit: 128,
    };
    let mut cases = vec![];
    let mut actual = vec![];
    for (class, error) in [
        ("ConnectionResetError", ErrorKind::ConnectionReset),
        ("ConnectionAbortedError", ErrorKind::ConnectionAborted),
        ("BrokenPipeError", ErrorKind::BrokenPipe),
        ("OSError", ErrorKind::Other),
    ] {
        for on_write in [false, true] {
            let mut stream = FailedSocket { on_write, error };
            cases.push(Array(vec![
                Value::string("failure"),
                Value::string(class),
                Bool(on_write),
            ]));
            actual.push(Array(vec![
                outcome(http_with(&req, &mut stream, false).map(|_| Null)),
                Array(vec![]),
            ]));
        }
    }
    compare(&cases, &actual);
}
