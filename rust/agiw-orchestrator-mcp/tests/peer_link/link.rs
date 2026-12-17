use super::{fuzz, oracle, outcome, Temp};
use agiw_orchestrator_mcp::{
    json::{self, Value},
    peer_link::{
        self as p,
        client::{Request, Response},
        Error, Options, PeerLink,
    },
};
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
        Arc::new(move || Ok(p::minimal_status(host, name, WALL))),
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
    let mut response = target.handle_request(&request);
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
        opts.transport = Arc::new(move |req| route(&table, mode, &trace, req));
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
            ),
            ADDRESS,
        )
    }
    let mut result = vec![
        a.snapshot(true),
        outcome(a.invite("missing")),
        outcome(b.accept("", "1")),
        outcome(b.accept("", "000000")),
    ];
    let shown = a.invite("two").expect("notify");
    let Some(Value::String(pin)) = shown.get("pin") else {
        panic!("PIN missing")
    };
    result.push(Array(vec![
        shown.get("peer").expect("peer").clone(),
        shown.get("expiresInSeconds").expect("ttl").clone(),
        Bool(pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())),
        Bool(
            shown.get("say")
                == Some(&Value::String(format!(
                    "Type {pin} on two within 5 minutes."
                ))),
        ),
    ]));
    result.extend([a.snapshot(false), b.snapshot(false)]);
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
            if matches!(mode, "ok" | "lost") {
                result.extend([outcome(a.invite("two")), a.snapshot(false)]);
                a.poll_once().expect("poll");
                result.push(a.snapshot(false));
                clock.fetch_add(16, Ordering::SeqCst);
                result.push(a.snapshot(false));
                clock.fetch_add(45, Ordering::SeqCst);
                result.push(a.snapshot(false));
                result.extend([outcome(a.unpair("two")), outcome(b.unpair("one"))]);
            }
        }
    }
    result.extend([a.snapshot(false), b.snapshot(false)]);
    Array(result)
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
    let (mut rng, count) = fuzz();
    let now = Arc::new(AtomicU64::new(0));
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
        let raw = p::make_hello(&node, "windows", &format!("sample-{n}"), 46000, 0.0);
        now.store(i as u64, Ordering::SeqCst);
        link.handle_datagram(&raw, address);
        events.push(Array(vec![
            Value::String(String::from_utf8(raw).expect("hello")),
            Value::string(address),
        ]));
    }
    let before = link.snapshot(false);
    now.fetch_add(61, Ordering::SeqCst);
    link.poll_once().expect("poll");
    cases.push(Array(vec![Value::string("discovery"), Array(events)]));
    actual.push(Array(vec![before, link.snapshot(false)]));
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

// peer_link.py: def start(self)
fn lifecycle(root: &Path) -> Result<Value, Error> {
    let mut opts = options(root, 1, &Arc::new(AtomicU64::new(0)));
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
    let temp = Temp::new();
    let result = outcome(lifecycle(&temp.0));
    let reference = oracle(
        include_str!("../peer_link_lifecycle.pyfragment"),
        &[Null],
        &temp.0,
    );
    assert_eq!(
        json::dumps(&result, json::DUMPS_COMPACT_SORTED),
        json::dumps(&reference[0], json::DUMPS_COMPACT_SORTED)
    );
    if let Array(values) = result {
        assert!(
            values[0] == Value::string("ok") || values[0] == Value::string("PERMISSIONERROR"),
            "unexpected startup failure {values:?}"
        );
    }
}

#[test]
// peer_link.py: def process_request_thread(self, request, client_address)
fn raw_request_response_bytes() {
    let temp = Temp::new();
    let link = PeerLink::new(options(&temp.0, 1, &Arc::new(AtomicU64::new(0)))).expect("fixture");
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
            cases.push(Value::String(format!(
                "{method} {path} HTTP/1.1\r\nContent-Length: 2\r\n\r\n{{}}"
            )));
        }
    }
    cases.push(Value::string("GET / HTTP/0.9\r\n\r\n"));
    cases.push(Value::string("GET /\r\n\r\n"));
    let expected = oracle(
        include_str!("../peer_link_stream.pyfragment"),
        &cases,
        &temp.0,
    );
    for (request, response) in cases.iter().zip(expected) {
        let Value::String(data) = request else {
            unreachable!()
        };
        let mut raw = Vec::new();
        p::process_request_thread(&link, data.as_bytes(), &mut raw, ADDRESS)
            .expect("in-memory request");
        assert_eq!(
            Value::String(String::from_utf8(raw).expect("ASCII")),
            response,
            "{data}"
        );
    }
}
