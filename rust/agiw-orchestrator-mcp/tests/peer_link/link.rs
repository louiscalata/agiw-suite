use super::{fuzz, oracle, outcome, Temp};
use agiw_orchestrator_mcp::{
    json::{self, Value},
    peer_link::{
        self as p,
        client::{Request, Response},
        Error, Options, PeerLink,
    },
};
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use Value::{Array, Bool, Null};

const WALL: f64 = 1700000000.125;
const ADDRESS: &str = "127.0.0.1";
type Peers = Arc<Mutex<Vec<Weak<PeerLink>>>>;

// peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
fn options(root: &Path, number: usize, clock: &Arc<AtomicU64>) -> Options {
    let (host, name) = if number == 1 {
        ("mac", "one")
    } else {
        ("windows", "two")
    };
    let path = root.join(name);
    let node = format!("00000000-0000-4000-8000-{number:012}");
    p::storage::write_private(
        &path.join(p::storage::IDENTITY_FILE),
        &format!(r#"{{"nodeUuid":"{node}"}}"#),
    )
    .expect("fixture identity");
    let mut options = Options::new(
        path,
        host,
        name,
        Arc::new(move || p::minimal_status(host, name, WALL)),
    );
    let now = clock.clone();
    options.clock = Arc::new(move || now.load(Ordering::SeqCst) as f64);
    options.wall = Arc::new(|| WALL);
    options.status_port = 46000 + number as u16;
    options.bind = ADDRESS.into();
    options.allow_loopback = true;
    options.broadcast.clear();
    options
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn route(
    peers: &Peers,
    mode: &str,
    finishes: &Mutex<Vec<Value>>,
    req: &Request,
) -> Result<Response, Error> {
    let target = peers.lock().expect("peers")[usize::from(req.port - 46001)]
        .upgrade()
        .expect("link");
    let mut request = req.clone();
    request
        .headers
        .push(("Content-Length".into(), req.body.len().to_string()));
    let mut response = target.handle_request(
        &request,
        ([127, 0, 0, 1], target.options.status_port).into(),
    )?;
    if req.path.ends_with("/finish") {
        let mut calls = finishes.lock().expect("finish calls");
        calls.push(Value::integer(response.status.into()));
        match mode {
            "lost" if calls.len() == 1 => return Err(Error::new("TIMEOUTERROR", "lost")),
            "tamper" => response.body = br#"{"ack":"bad"}"#.to_vec(),
            "revoke" => {
                peers.lock().expect("peers")[1]
                    .upgrade()
                    .expect("link")
                    .unpair("one")?;
            }
            _ => (),
        }
    }
    Ok(response)
}

// peer_link.py: def accept(self, peer, pin)
fn play(root: &Path, mode: &'static str) -> Value {
    let peers: Peers = Arc::default();
    let finishes = Arc::new(Mutex::new(Vec::new()));
    let clock = Arc::new(AtomicU64::new(100));
    let make = |number| {
        let mut opts = options(root, number, &clock);
        let table = peers.clone();
        let trace = finishes.clone();
        let polls = AtomicU64::new(0);
        opts.transport = Arc::new(move |req| {
            if mode == "panic" && req.method == "GET" {
                assert_ne!(polls.fetch_add(1, Ordering::Relaxed), 1);
            }
            route(&table, mode, &trace, req)
        });
        let link = Arc::new(PeerLink::new(opts).expect("fixture link"));
        peers.lock().expect("peers").push(Arc::downgrade(&link));
        link
    };
    let (a, b) = (make(1), make(2));
    for (x, y) in [(&a, &b), (&b, &a)] {
        x.handle_datagram(
            &p::make_hello(
                &y.node,
                &y.options.host,
                &y.options.name,
                y.options.status_port.into(),
                0.0,
            )
            .expect("hello"),
            ADDRESS,
        )
    }
    let mut result = vec![
        a.snapshot(true).expect("snapshot"),
        outcome(a.invite("missing")),
        outcome(b.accept("", "1")),
        outcome(b.accept("", "000000")),
    ];
    let shown = a.invite("two").expect("notify");
    let Some(pin) = shown.get("pin").and_then(Value::as_str) else {
        panic!("PIN missing")
    };
    result.push(Array(vec![
        shown.get("peer").expect("peer").clone(),
        shown.get("expiresInSeconds").expect("ttl").clone(),
        Bool(pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())),
        Bool(
            shown.get("say")
                == Some(&Value::string(format!(
                    "Type {pin} on two within 5 minutes."
                ))),
        ),
    ]));
    result.extend([
        a.snapshot(false).expect("snapshot"),
        b.snapshot(false).expect("snapshot"),
    ]);
    match mode {
        "cancel" => result.extend([
            outcome(a.unpair("two")),
            outcome(b.unpair("one")),
            outcome(b.accept("", pin)),
        ]),
        "expire" => {
            clock.fetch_add(301, Ordering::SeqCst);
            a.poll_once().expect("poll");
            b.poll_once().expect("poll");
            result.extend([outcome(a.unpair("two")), outcome(b.accept("", pin))]);
        }
        _ => {
            if mode == "wrong" {
                let bad = if pin == "000000" { "111111" } else { "000000" };
                for _ in 0..4 {
                    result.push(outcome(b.accept("one", bad)))
                }
            } else {
                result.push(outcome(b.accept("", pin)))
            }
            result.push(Array(finishes.lock().expect("finish calls").clone()));
            if mode == "panic" {
                for known in [true, false, true] {
                    a.poll_once().unwrap();
                    let snapshot = a.snapshot(false).unwrap();
                    let Some(Array(peers)) = snapshot.get("peers") else {
                        panic!("peers")
                    };
                    assert_eq!(peers[0].get("status") != Some(&Null), known);
                }
            }
            if matches!(mode, "ok" | "lost") {
                result.extend([
                    outcome(a.invite("two")),
                    a.snapshot(false).expect("snapshot"),
                ]);
                a.poll_once().expect("poll");
                result.push(a.snapshot(false).expect("snapshot"));
                clock.fetch_add(16, Ordering::SeqCst);
                result.push(a.snapshot(false).expect("snapshot"));
                clock.fetch_add(45, Ordering::SeqCst);
                result.push(a.snapshot(false).expect("snapshot"));
                result.extend([outcome(a.unpair("two")), outcome(b.unpair("one"))]);
            }
        }
    }
    result.extend([
        a.snapshot(false).expect("snapshot"),
        b.snapshot(false).expect("snapshot"),
    ]);
    Array(result)
}

// peer_link.py: def on_notify(self, body, address)
fn notifications(root: &Path) -> (Value, Value) {
    let clock = Arc::new(AtomicU64::new(100));
    let link = PeerLink::new(options(root, 1, &clock)).expect("link");
    let mut events = vec![];
    let mut replies = vec![];
    let mut notify = |n: usize, name: &str, host: &str, port| {
        let node = format!("00000000-0000-4000-8000-{n:012}");
        let hello = p::make_hello(&node, "windows", "two", 46002, 0.0).expect("hello");
        link.handle_datagram(&hello, ADDRESS);
        let body = Value::object(vec![
            ("node", Value::string(node)),
            ("name", Value::string(name)),
            ("host", Value::string(host)),
            ("port", Value::integer(port)),
            ("invite", Value::string(format!("{n:032x}"))),
        ]);
        let (status, reply) = link.on_notify(&body, ADDRESS);
        let snapshot = link.snapshot(false).expect("snapshot");
        let Some(Array(peers)) = snapshot.get("peers") else {
            panic!("missing peers")
        };
        let waiting = peers
            .iter()
            .map(|peer| peer.get("inviteWaiting").expect("pending state").clone())
            .collect();
        replies.push(Array(vec![
            Value::integer(status.into()),
            reply,
            Array(waiting),
        ]));
        events.push(Array(vec![
            Value::string(String::from_utf8(hello).expect("hello")),
            body,
        ]));
    };
    notify(2, "two", "Windows", 46002);
    notify(2, "two", "windows.", 46002);
    notify(2, "Two", "windows", 46002);
    notify(2, "two", "mac", 46002);
    notify(2, "two", "windows", 46003);

    // Fill the remaining slots, then try the same new peer with and without a mismatch.
    let next = 2 + p::MAX_INBOUND_INVITES;
    for n in 3..next {
        notify(n, "two", "windows", 46002);
    }
    notify(next, "other", "windows", 46002);
    notify(next, "two", "windows", 46002);
    (Array(events), Array(replies))
}

#[test]
// peer_link.py: def on_finish(self, body)
fn pairing_retries_revocation_and_discovery() {
    let temp = Temp::new();
    let mut cases = vec![];
    let mut actual = vec![];
    for mode in [
        "ok", "lost", "wrong", "cancel", "expire", "tamper", "revoke",
    ] {
        cases.push(Array(vec![Value::string(mode), Null]));
        actual.push(play(&temp.0.join(mode), mode));
    }
    let (events, replies) = notifications(&temp.0.join("notify"));
    cases.push(Array(vec![Value::string("notify"), events]));
    actual.push(replies);
    let (mut rng, count) = fuzz();
    let now = Arc::new(AtomicU64::new(0));
    let Value::String(name) = &mut super::parse(&format!(r#""{}\ud800x""#, "a".repeat(63))) else {
        unreachable!()
    };
    let name = std::mem::take(name);
    let mut opts = options(&temp.0.join("lookup"), 1, &now);
    opts.name.clone_from(&name);
    let link = PeerLink::new(opts).unwrap();
    actual.push(Array(vec![
        Value::string(&link.options.name),
        outcome(link.invite(&name)),
        outcome(link.accept(&name, "000000")),
        outcome(link.accept("", &name)),
    ]));
    cases.push(Array(vec![Value::string("lookup"), Value::string(name)]));
    let mut opts = options(&temp.0.join("discovery"), 1, &now);
    opts.transport = Arc::new(|_| panic!("no trusted peers"));
    let link = Arc::new(PeerLink::new(opts).expect("link"));
    let mut events = vec![];
    for i in 0..count + 40 {
        let n = if i < 40 { i + 2 } else { rng.below(64) };
        let node = format!("00000000-0000-4000-8000-{n:012}");
        let address = if i < 40 {
            ADDRESS
        } else {
            *rng.choice(&[ADDRESS, "::1", "192.0.2.4", "8.8.8.8"])
        };
        let raw =
            p::make_hello(&node, "windows", format!("sample-{n}"), 46000, 0.0).expect("hello");
        now.store(i as u64, Ordering::SeqCst);
        link.handle_datagram(&raw, address);
        events.push(Array(vec![
            Value::string(String::from_utf8(raw).expect("hello")),
            Value::string(address),
        ]));
    }
    let before = link.snapshot(false).expect("snapshot");
    now.fetch_add(61, Ordering::SeqCst);
    link.poll_once().expect("poll");
    cases.push(Array(vec![Value::string("discovery"), Array(events)]));
    actual.push(Array(vec![before, link.snapshot(false).expect("snapshot")]));
    let expected = oracle(
        include_str!("../peer_link_link.pyfragment"),
        &cases,
        &temp.0,
    );
    for (i, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            json::dumps(got, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "scenario {i}"
        );
    }
}

// peer_link.py: def on_start(self, body)
fn invalid_invite(method: &str, invite: Value) {
    let temp = Temp::new();
    let link = PeerLink::new(options(&temp.0, 1, &Arc::new(AtomicU64::new(0)))).expect("fixture");
    let body = Value::object(vec![("invite", invite)]);
    let case = Array(vec![Value::string(method), body.clone()]);
    let (code, doc) = match method {
        "on_start" => link.on_start(&body),
        "on_finish" => link.on_finish(&body),
        _ => unreachable!(),
    }
    .expect("JSON refusal");
    assert_eq!(code, 404);
    assert_eq!(doc, super::parse(r#"{"error":"no such invite"}"#));
    assert_eq!(
        oracle(
            include_str!("../peer_link_link.pyfragment"),
            &[case],
            &temp.0
        ),
        vec![outcome(Ok(Array(vec![Value::integer(code.into()), doc])))]
    );
}

#[test]
fn non_string_invites() {
    for method in ["on_start", "on_finish"] {
        for invite in [
            Array(vec![]),
            Value::object(vec![]),
            Null,
            Bool(false),
            Value::integer(1),
        ] {
            invalid_invite(method, invite);
        }
    }
}

// peer_link.py: def start(self)
fn lifecycle(root: &Path, bind: &str) -> Result<Value, Error> {
    let mut opts = options(root, 1, &Arc::new(AtomicU64::new(0)));
    opts.bind = bind.into();
    opts.status_port = 0;
    opts.beacon_port = 0;
    let running = PeerLink::new(opts)?.start()?;
    let config = &running.link.options;
    let (status, doc) = p::client::control_request(
        &config.state_dir,
        config.status_port,
        "GET",
        "/control/status",
        None,
        p::MAX_STATUS_BYTES,
        std::time::Duration::from_secs(5),
    )?;
    Ok(Array(vec![
        Value::integer(status.into()),
        doc,
        Bool(config.status_port > 0),
        Bool(config.beacon_port > 0),
    ]))
}

#[test]
// peer_link.py: def stop(self)
fn lifecycle_and_loopback_control() {
    let invalid = format!("{}invalid", ("a".repeat(63) + ".").repeat(4));
    for bind in [ADDRESS, "localhost", &invalid] {
        let temp = Temp::new();
        let result = outcome(lifecycle(&temp.0, bind));
        let reference = oracle(
            include_str!("../peer_link_lifecycle.pyfragment"),
            &[Value::string(bind)],
            &temp.0,
        );
        assert_eq!(
            json::dumps(&result, json::DUMPS_COMPACT_SORTED),
            json::dumps(&reference[0], json::DUMPS_COMPACT_SORTED),
            "{bind}"
        );
        let Array(values) = &result else {
            unreachable!()
        };
        if bind == invalid {
            assert_eq!(values[0], Value::string("GAIERROR"));
        } else {
            assert!(
                values[0] == Value::string("ok") || values[0] == Value::string("PERMISSIONERROR"),
                "unexpected startup failure {values:?}"
            );
        }
    }
}

struct OpenClient;

impl Read for OpenClient {
    // peer_link.py: def process_request_thread(self, request, client_address)
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
}

#[test]
// peer_link.py: def process_request_thread(self, request, client_address)
fn reset_reading_post_body() {
    check_requests(
        &["/control/invite", "/agiw-peer/v2/pair/notify"].map(|path| {
            Value::string(format!(
                "POST {path} HTTP/1.1\r\nContent-Length: 2\r\nX-Failed-Body: yes\r\n\r\n"
            ))
        }),
    );
}

#[test]
// peer_link.py: def process_request_thread(self, request, client_address)
fn raw_request_response_bytes() {
    let mut cases = Vec::new();
    for method in ["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "PATCH"] {
        for path in [
            "/",
            "/control/status",
            "/control/hello",
            "/agiw-peer/v2/status",
            "/agiw-peer/v2/pair/notify",
            "//agiw-peer/v2/pair/start",
            "/agiw-peer/v2/pair/finish",
        ] {
            cases.push(Value::string(format!(
                "{method} {path} HTTP/1.1\r\nContent-Length: 2\r\n\r\n{{}}"
            )));
        }
    }
    cases.push(Value::string("GET / HTTP/0.9\r\n\r\n"));
    cases.push(Value::string("GET /\r\n\r\n"));
    cases.push(Value::string("GET /\r\n"));
    check_requests(&cases);
}

#[test]
// CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
fn raw_method_errors() {
    let mut cases = Vec::new();
    for method in ["TRACE", "PATCH", "UNKNOWN", "A<&>'", "ÉCHO"] {
        cases.push(Value::string(format!("{method} / HTTP/1.1\r\n\r\n")));
    }
    check_requests(&cases);
}

const TRUSTED: &str = "00000000-0000-4000-8000-000000000002";

fn offline_link(home: &Temp) -> PeerLink {
    let mut opts = options(&home.0, 1, &Arc::new(AtomicU64::new(100)));
    opts.transport = Arc::new(|_| Err(Error::new("TIMEOUTERROR", "offline")));
    let link = PeerLink::new(opts).unwrap();
    link.handle_datagram(
        &p::make_hello(TRUSTED, "windows", "two", 46002, 0.0).unwrap(),
        ADDRESS,
    );
    link
}

#[test]
fn offline_notice_retires_pin() {
    let home = Temp::new();
    let link = offline_link(&home);
    assert_eq!(link.invite("two").unwrap_err().code, "TIMEOUTERROR");
    assert_eq!(
        link.snapshot(false).unwrap().get("invitesShowingPin"),
        Some(&Array(vec![]))
    );
}

#[test]
fn existing_pairing_stops_accept_before_start() {
    let home = Temp::new();
    let link = offline_link(&home);
    link.store.pin(TRUSTED, "two", "windows", &[1; 32]).unwrap();
    let notice = Value::object(vec![
        ("node", Value::string(TRUSTED)),
        ("host", Value::string("windows")),
        ("name", Value::string("two")),
        ("invite", Value::string("a".repeat(32))),
        ("port", Value::integer(46002)),
    ]);
    assert_eq!(link.on_notify(&notice, ADDRESS).0, 200);
    let error = link.accept("two", "123456").unwrap_err();
    assert_eq!(error.code, "PERMISSIONERROR");
    assert!(error.message.as_str().unwrap().contains("unpair"));
    assert_eq!(link.store.load().unwrap()[TRUSTED].key, [1; 32]);
    assert_eq!(
        link.unpair("two").unwrap().get("unpaired"),
        Some(&Value::string(TRUSTED))
    );
    assert!(link.store.load().unwrap().is_empty());
}

#[test]
fn status_destination() {
    let home = Temp::new();
    let link = PeerLink::new(options(&home.0, 1, &Arc::new(AtomicU64::new(0)))).unwrap();
    link.store.pin(TRUSTED, "two", "windows", &[1; 32]).unwrap();
    for (host, port, expected) in [
        ("127.0.0.2", 46001, 403),
        (ADDRESS, 46002, 403),
        ("::ffff:127.0.0.1", 46001, 200),
        (ADDRESS, 46001, 200),
    ] {
        let result = p::client::fetch_status(
            &[1; 32],
            TRUSTED,
            (host, port),
            (&link.node, "mac"),
            WALL,
            &|req| {
                let mut incoming = req.clone();
                incoming.address = ADDRESS.into();
                incoming
                    .headers
                    .push(("Host".into(), format!("{host}:{port}")));
                let local = "[::ffff:127.0.0.1]:46001".parse().unwrap();
                let mut legacy = incoming.clone();
                let header = |name: &str| {
                    &incoming
                        .headers
                        .iter()
                        .find(|(key, _)| key == name)
                        .unwrap()
                        .1
                };
                let old = format!(
                    "GET\n{}\n{TRUSTED}\n{}\n{}\n{}",
                    req.path,
                    link.node,
                    header("X-Agiw-Ts"),
                    header("X-Agiw-Nonce")
                );
                legacy
                    .headers
                    .iter_mut()
                    .find(|(key, _)| key == "X-Agiw-Sig")
                    .unwrap()
                    .1 =
                    p::crypto::hmac_hex(&p::crypto::Subkeys::new(&[1; 32]).request, old.as_bytes());
                assert_eq!(link.handle_request(&legacy, local)?.status, 403);
                let reply = link.handle_request(&incoming, local)?;
                assert_eq!(reply.status, expected, "{host}:{port}");
                if expected == 200 {
                    assert_eq!(link.handle_request(&incoming, local)?.status, 403);
                }
                Ok(reply)
            },
            &|| WALL,
        );
        assert_eq!(result.is_ok(), expected == 200);
    }
}

#[test]
// peer_link.py: def _status(self)
fn raw_status_signatures() {
    let mut cases = Vec::new();
    let nonce = "1".repeat(32);
    for (peer, ts, challenge, sig) in [
        (TRUSTED, "1700000000.125", nonce.as_str(), "é"),
        (TRUSTED, "1700000000.125", nonce.as_str(), "wrong"),
        ("unknown", "1700000000.125", nonce.as_str(), "é"),
        (TRUSTED, "1", nonce.as_str(), "é"),
        (TRUSTED, "1700000000.125", "short", "é"),
    ] {
        cases.push(Value::string(format!(
            "GET /agiw-peer/v2/status HTTP/1.1\r\nX-Agiw-Node: {peer}\r\nX-Agiw-Ts: {ts}\r\nX-Agiw-Nonce: {challenge}\r\nX-Agiw-Sig: {sig}\r\n\r\n"
        )));
    }
    check_requests(&cases);
}

// peer_link.py: def process_request_thread(self, request, client_address)
fn check_requests(cases: &[Value]) {
    let temp = Temp::new();
    let link = PeerLink::new(options(&temp.0, 1, &Arc::new(AtomicU64::new(0)))).expect("fixture");
    link.store
        .pin(TRUSTED, "two", "windows", &[0; 32])
        .expect("fixture");
    let expected = oracle(
        include_str!("../peer_link_stream.pyfragment"),
        cases,
        &temp.0,
    );
    for (request, response) in cases.iter().zip(expected) {
        let Some(data) = request.as_str() else {
            unreachable!()
        };
        let mut raw = Vec::new();
        let bytes: Vec<_> = data
            .chars()
            .map(|c| u8::try_from(c).expect("Latin-1"))
            .collect();
        let reader = BufReader::new(bytes.as_slice().chain(OpenClient));
        p::process_request_thread(
            &link,
            reader,
            &mut raw,
            ADDRESS,
            ([127, 0, 0, 1], 46001).into(),
        )
        .expect("in-memory request");
        assert_eq!(
            Value::String(raw.into_iter().map(char::from).collect()),
            response,
            "{data}"
        );
    }
}

#[test]
// peer_link.py: def process_request_thread(self, request, client_address)
fn loopback_resets() {
    use crate::{interpreter, oracle_child, python_version, socket_resets};
    use std::io::{BufRead, Write};
    use std::process::{self, Command};
    use std::time::Duration;

    python_version::require_python();
    let home = Temp::new();
    let mut opts = options(&home.0, 1, &Arc::new(AtomicU64::new(0)));
    opts.status_port = 0;
    opts.beacon_port = 0;
    p::storage::write_private(&opts.state_dir.join("control-token"), &"c".repeat(64))
        .expect("fixture");
    let running = PeerLink::new(opts)
        .expect("link")
        .start()
        .expect("loopback server");
    let config = &running.link.options;
    let pid = process::id();
    let mut python = oracle_child::Process::spawn(
        Command::new(interpreter::python())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &home.0)
            .env("TMPDIR", &home.0)
            .current_dir(&home.0)
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../peer_link_resets.pyfragment"),
            ])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .arg(&home.0)
            .arg(config.status_port.to_string()),
    );
    let oracle_pid = python.child.0.id();
    let mut replies = BufReader::new(python.child.0.stdout.take().expect("stdout")).lines();
    let mut next = |p: &mut oracle_child::Process| {
        replies
            .next()
            .unwrap_or_else(|| p.fail("missing reply"))
            .expect("reply")
    };
    let port: u16 = next(&mut python).parse().expect("loopback port");
    for (name, data) in [
        ("empty", b"".as_slice()),
        ("line", b"GET /control"),
        ("headers", b"POST /control/invite HTTP/1.1\r\nContent-Len"),
        (
            "body",
            b"POST /control/invite HTTP/1.1\r\nContent-Length: 2\r\n\r\n{",
        ),
        (
            "unauthenticated",
            b"POST /control/invite HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}",
        ),
        ("authenticated", b""),
        ("idle", b""),
    ] {
        for endpoint in [config.status_port, port] {
            match name {
                "authenticated" => (),
                "idle" => {
                    for mut client in socket_resets::idle(endpoint, 20) {
                        let closed = client
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .and_then(|()| client.shutdown(std::net::Shutdown::Write))
                            .and_then(|()| client.read(&mut [0; 1]));
                        match closed {
                            Ok(n) => assert_eq!(n, 0),
                            Err(e) => assert!(matches!(
                                e.kind(),
                                io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::ConnectionAborted
                                    | io::ErrorKind::NotConnected
                                    | io::ErrorKind::InvalidInput
                            )),
                        }
                    }
                }
                _ => socket_resets::reset(
                    &home.0,
                    endpoint,
                    data,
                    if data.is_empty() { 50 } else { 1 },
                ),
            }
        }
        writeln!(python.child.0.stdin.as_mut().expect("stdin"), "{name}").expect("query");
        let expected = super::parse(&next(&mut python));
        let (code, doc) = p::client::control_request(
            &config.state_dir,
            config.status_port,
            "GET",
            "/control/peers",
            None,
            p::MAX_STATUS_BYTES,
            Duration::from_secs(3),
        )
        .expect("peer probe");
        assert_eq!(code, 200, "{name}");
        assert_eq!(pid, process::id());
        assert_eq!(python.child.0.try_wait().expect("server status"), None);
        let answer = Array(vec![
            Value::integer(oracle_pid.into()),
            Value::integer(code.into()),
            doc,
        ]);
        assert_eq!(
            p::try_canonical(&answer).expect("finite document"),
            p::try_canonical(&expected).expect("finite document"),
            "{name}"
        );
    }
    drop(python.child.0.stdin.take());
    assert!(replies.next().is_none());
    python.check();
}

#[test]
// peer_link.py: def do_POST(self)
fn malformed_invite_then_next_request() {
    let temp = Temp::new();
    let link = PeerLink::new(options(&temp.0, 1, &Arc::new(AtomicU64::new(0)))).expect("fixture");
    let hello = b"GET /control/hello HTTP/1.0\r\nX-Agiw-Client-Nonce: 0123456789abcdef0123456789abcdef\r\n\r\n";
    for path in ["/agiw-peer/v2/pair/start", "/agiw-peer/v2/pair/finish"] {
        for payload in [r#"{"invite":[]}"#, r#"{"invite":{}}"#] {
            let raw = format!(
                "POST {path} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            )
            .into_bytes();
            let mut out = Vec::new();
            p::process_request_thread(
                &link,
                raw.as_slice(),
                &mut out,
                ADDRESS,
                ([127, 0, 0, 1], 46001).into(),
            )
            .expect("request");
            assert!(out.starts_with(b"HTTP/1.0 404 "));
            assert!(out.ends_with(br#"{"error":"no such invite"}"#));
            out.clear();
            p::process_request_thread(
                &link,
                hello.as_slice(),
                &mut out,
                ADDRESS,
                ([127, 0, 0, 1], 46001).into(),
            )
            .expect("request");
            assert!(out.starts_with(b"HTTP/1.0 200 OK\r\n"));
        }
    }
}

#[test]
fn panic_in_pairing_exits_process() {
    if let Some(root) = std::env::var_os("AGIW_TEST_PAIR_PANIC") {
        let mut opts = options(Path::new(&root), 1, &Arc::new(AtomicU64::new(0)));
        opts.clock = Arc::new(|| panic!("pairing"));
        let link = PeerLink::new(opts).unwrap();
        let body = format!(r#"{{"node":"{TRUSTED}","host":"windows","name":"two","port":46002,"invite":"00000000000000000000000000000000"}}"#).into_bytes();
        let _ = link.handle_request(
            &Request {
                address: ADDRESS.into(),
                port: 46001,
                method: "POST".into(),
                path: format!("{}/pair/notify", p::PREFIX),
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body,
                limit: 4096,
            },
            ([127, 0, 0, 1], 46001).into(),
        );
        return;
    }
    let root = Temp::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "link::panic_in_pairing_exits_process"])
        .env("AGIW_TEST_PAIR_PANIC", &root.0)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[test]
fn panic_in_peer_poll_drops_old_status_until_retry() {
    play(&Temp::new().0, "panic");
}
