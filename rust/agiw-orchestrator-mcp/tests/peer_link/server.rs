use super::{fuzz, oracle, parse, Temp};
use crate::fuzz_support::soup;
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::peer_link::{
    client::{control_request_with, Request, Response},
    storage::write_private,
    LinkServer, Options, PeerLink,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use Value::{Array, Bool, Null};

const SCRIPT: &str = include_str!("../peer_link_server.pyfragment");
const LOCAL: &str = "127.0.0.1";
const LAN: &str = "10.0.0.1";

// peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
fn fixture(home: &Temp) -> PeerLink {
    let state = home.0.join("rust");
    write_private(&state.join("control-token"), &"c".repeat(64)).expect("fixture");
    let provider = Arc::new(|| {
        Ok(parse(
            r#"{"schemaVersion":1,"host":"mac","observedAt":"2023-11-14T22:13:20Z","models":[]}"#,
        ))
    });
    let mut options = Options::new(state, "mac", "fixture", provider);
    options.wall = Arc::new(|| 1_700_000_000.0);
    options.clock = options.wall.clone();
    options.transport = Arc::new(|_| panic!("unexpected transport"));
    let mut link = PeerLink::new(options).expect("private state");
    link.node = "00000000-0000-4000-8000-000000000001".into();
    link
}

#[test]
// peer_link.py: def _admit(self, client_address)
fn admission_and_release() {
    let home = Temp::new();
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for allow in [false, true] {
        let mut server = LinkServer::default();
        let mut steps = Vec::new();
        let mut replies = Vec::new();
        let mut run = |address: &str, admit: bool| {
            steps.push(Array(vec![Value::string(address), Bool(admit)]));
            if admit {
                let accepted = server.admit(address, allow);
                replies.push(Bool(accepted));
                accepted
            } else {
                server.release(address, allow);
                replies.push(Null);
                true
            }
        };
        let mut held = Vec::new();
        for address in std::iter::repeat_n(LOCAL, 9)
            .chain(std::iter::repeat_n(LAN, 3))
            .map(str::to_owned)
            .chain((2..=8).map(|i| format!("10.0.0.{i}")))
        {
            if run(&address, true) {
                held.push(address)
            }
        }
        for address in held {
            run(&address, false);
        }
        for _ in 0..count {
            let address = *rng.choice(&[LOCAL, LAN, "fd00::1", "127.0.0.2", "192.168.1.2"]);
            assert!(run(address, true));
            run(address, false);
        }
        cases.push(Array(vec![
            Value::string("admit"),
            Bool(allow),
            Array(steps),
        ]));
        actual.push(Array(replies));
    }
    assert_eq!(actual, oracle(SCRIPT, &cases, &home.0));
}

#[test]
// peer_link.py: def new_control_challenge(self, nc, token)
fn challenge_limit_single_use_and_expiry() {
    let home = Temp::new();
    let mut link = fixture(&home);
    let clock = Arc::new(AtomicU64::new(0));
    let read = clock.clone();
    link.options.clock = Arc::new(move || read.load(Ordering::Relaxed) as f64 / 1000.0);
    let mut steps = Vec::new();
    let mut actual = Vec::new();
    let mut issued = Vec::new();
    for (stamp, index) in std::iter::repeat_n((0, None), 65).chain([
        (1, Some(0usize)),
        (2, Some(0)),
        (3, None),
        (4, None),
        (9999, Some(1)),
        (10000, Some(2)),
        (10000, None),
        (10001, Some(3)),
        (10003, Some(65)),
    ]) {
        clock.store(stamp, Ordering::Relaxed);
        steps.push(Array(vec![
            Value::integer(stamp.into()),
            index.map_or(Null, |i| Value::integer(i as i128)),
        ]));
        match index {
            None => {
                let challenge = link
                    .new_control_challenge(&issued.len().to_string(), "fixture")
                    .expect("challenge");
                actual.push(Bool(challenge.is_some()));
                issued.push(challenge);
            }
            Some(i) => {
                let nonce = issued[i].as_deref().expect("accepted");
                actual.push(link.take_control_challenge(nonce).map_or(Null, |(nc, id)| {
                    Array(vec![Value::string(nc), Value::string(id)])
                }));
            }
        }
    }
    let case = Array(vec![Value::string("challenges"), Array(steps)]);
    assert_eq!(vec![Array(actual)], oracle(SCRIPT, &[case], &home.0));
}

// peer_link.py: def _send(self, code, body=b"", headers=None)
fn response(answer: &Response) -> Value {
    let headers = Value::Object(
        answer
            .headers
            .iter()
            .map(|(k, v)| (k.into(), Value::string(v)))
            .collect(),
    );
    Array(vec![
        Value::integer(answer.status.into()),
        headers,
        Value::string(std::str::from_utf8(&answer.body).expect("JSON")),
    ])
}

#[test]
// peer_link.py: def do_POST(self)
fn reject_malformed_or_unauthenticated_requests() {
    let home = Temp::new();
    let link = fixture(&home);
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    let mut add = |addr: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &str| {
        let req = Request {
            address: addr.into(),
            port: 0,
            method: method.into(),
            path: path.into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
            limit: 0,
        };
        let fields = Value::object(
            headers
                .iter()
                .map(|(k, v)| (*k, Value::string(v)))
                .collect(),
        );
        cases.push(Array(vec![
            Value::string("handle"),
            Value::string(addr),
            Value::string(method),
            Value::string(path),
            fields,
            Value::string(body),
        ]));
        actual.push(response(
            &link
                .handle_request(&req, ([127, 0, 0, 1], 0).into())
                .expect("response"),
        ));
    };
    for method in ["PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        add(LOCAL, method, "/control/peers", &[], "");
    }
    add(LOCAL, "GET", "/control/hello", &[], "");
    add(
        LOCAL,
        "GET",
        "/control/hello",
        &[("X-Agiw-Client-Nonce", "invalid")],
        "",
    );
    add(LOCAL, "GET", "/control/hello", &[("Origin", "null")], "");
    add(LAN, "GET", "/control/hello", &[], "");
    add(LOCAL, "GET", "/control/peers", &[], "");
    add(
        LOCAL,
        "GET",
        "/control/status",
        &[("X-Agiw-Control-Nonce", "expired")],
        "",
    );
    add(LOCAL, "GET", "/agiw-peer/v2/status", &[], "");
    for timestamp in ["", "1", "nan", "1700000000"] {
        add(
            LAN,
            "GET",
            "/agiw-peer/v2/status",
            &[("X-Agiw-Ts", timestamp)],
            "",
        );
    }
    add(
        LOCAL,
        "POST",
        "/agiw-peer/v2/pair/notify",
        &[("Content-Length", "2")],
        "{}",
    );
    for path in [
        "/agiw-peer/v2/pair/notify",
        "/agiw-peer/v2/pair/start",
        "/agiw-peer/v2/pair/finish",
        "/invalid",
    ] {
        for (length, body) in [
            ("", "{}"),
            ("-1", "{}"),
            ("0", "{}"),
            ("4097", "{}"),
            ("2", "{}"),
            ("2", "[]"),
            ("1", "{}"),
            ("1_0", "{}"),
            ("3", "NaN"),
            ("13", r#"{"a":1,"a":2}"#),
        ] {
            add(LAN, "POST", path, &[("content-length", length)], body);
        }
    }
    for length in ["", "1.0", "0", "-1", "4097", "2"] {
        add(
            LOCAL,
            "POST",
            "/control/invite",
            &[("content-length", length)],
            "{}",
        );
    }
    for i in 0..count {
        let body = soup(&mut rng, 10);
        let len = body.len().to_string();
        let length = *rng.choice(&[len.as_str(), "1", "4096", "invalid"]);
        let (addr, path) = if i % 2 == 0 {
            (LOCAL, "/control/invite")
        } else {
            (LAN, "/agiw-peer/v2/pair/start")
        };
        add(addr, "POST", path, &[("Content-Length", length)], &body);
    }
    for (i, (a, b)) in actual
        .iter()
        .zip(oracle(SCRIPT, &cases, &home.0))
        .enumerate()
    {
        assert_eq!(a, &b, "handler case {i}");
    }
}

#[test]
// peer_link.py: def _local_control(self, body)
fn authenticated_control_and_replay() {
    let home = Temp::new();
    let link = fixture(&home);
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    for (method, path, payload, mode) in [
        ("GET", "/control/peers", Null, "ok"),
        ("GET", "/control/status", Null, "ok"),
        ("GET", "/control/peers", Null, "origin"),
        ("GET", "/control/peers", Null, "wrong"),
        ("POST", "/control/invite", Array(vec![]), "ok"),
        (
            "POST",
            "/control/invite",
            parse(r#"{"peer":"unknown"}"#),
            "ok",
        ),
        (
            "POST",
            "/control/accept",
            parse(r#"{"peer":"unknown"}"#),
            "ok",
        ),
        (
            "POST",
            "/control/unpair",
            parse(r#"{"peer":"unknown"}"#),
            "ok",
        ),
        ("POST", "/control/other", parse("{}"), "ok"),
        ("POST", "/control/accept", parse("{}"), "wrong"),
    ] {
        let mut replies = Vec::new();
        let body = (payload != Null).then_some(&payload);
        let (status, doc) =
            control_request_with(&"c".repeat(64), 0, method, path, body, 8192, |req, keep| {
                let mut req = req.clone();
                if keep {
                    req.headers.push(("Connection".into(), "keep-alive".into()));
                    return Ok((link.handle_request(&req, ([127, 0, 0, 1], 0).into())?, true));
                }
                if mode == "origin" {
                    req.headers.push(("Origin".into(), "null".into()));
                }
                if mode == "wrong" {
                    let proof = req
                        .headers
                        .iter_mut()
                        .find(|(k, _)| k == "X-Agiw-Control-Proof")
                        .expect("proof");
                    proof.1.push('0');
                }
                if !req.body.is_empty() {
                    req.headers
                        .push(("Content-Length".into(), req.body.len().to_string()));
                }
                let answer = link.handle_request(&req, ([127, 0, 0, 1], 0).into())?;
                replies.push(response(&answer));
                replies.push(response(
                    &link.handle_request(&req, ([127, 0, 0, 1], 0).into())?,
                ));
                Ok((answer, false))
            })
            .expect("control response");
        cases.push(Array(vec![
            Value::string("control"),
            Value::string(method),
            Value::string(path),
            payload,
            Value::string(mode),
        ]));
        actual.push(Array(vec![
            Array(vec![Value::integer(status.into()), doc]),
            Array(replies),
        ]));
    }
    for (i, (a, b)) in actual
        .iter()
        .zip(oracle(SCRIPT, &cases, &home.0))
        .enumerate()
    {
        assert_eq!(a, &b, "control case {i}");
    }
}
