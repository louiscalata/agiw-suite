use super::*;
use agiw_orchestrator_mcp::eci_fast_check::values::s;
use std::os::unix::fs::{symlink, PermissionsExt};
use Value::{Array, Bool, Float, Null};

const SCRIPT: &str = include_str!("control.pyfragment");

// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
fn compare(home: &Path, tests: Vec<(Value, FeedResult<Value>)>) {
    let (inputs, answers): (Vec<_>, Vec<_>) = tests.into_iter().unzip();
    let expected = oracle(SCRIPT, home, &inputs);
    for (index, (result, want)) in answers.into_iter().zip(expected).enumerate() {
        assert_eq!(outcome(result), want, "case {index}");
    }
}

#[test]
// peer_feed.py: def _observer_token(state_dir)
fn state_refusals_are_read_only() {
    let home = temp();
    let mut tests = Vec::new();
    for name in [
        "absent",
        "file",
        "symlink",
        "writable",
        "wide",
        "missing",
        "variant",
        "linked",
        "directory",
        "loose",
        "empty",
    ] {
        let folder = home.path().join(name);
        let local = folder.join("control-token");
        match name {
            "absent" => (),
            "file" => fs::write(&folder, []).unwrap(),
            "symlink" => symlink(home.path(), &folder).unwrap(),
            _ => {
                fs::create_dir(&folder).unwrap();
                let mode = match name {
                    "writable" => 0o720,
                    "wide" => 0o750,
                    _ => 0o700,
                };
                fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
                match name {
                    "variant" => fs::write(folder.join("Control-Token"), []).unwrap(),
                    "linked" => symlink("absent", &local).unwrap(),
                    "directory" => fs::create_dir(&local).unwrap(),
                    "loose" | "empty" => {
                        fs::write(&local, []).unwrap();
                        fs::set_permissions(
                            &local,
                            fs::Permissions::from_mode(if name == "empty" { 0o600 } else { 0o640 }),
                        )
                        .unwrap();
                    }
                    _ => (),
                }
            }
        }
        let before = folder
            .symlink_metadata()
            .ok()
            .map(|m| m.permissions().mode());
        let result = check_observer_token(&folder).map(|()| Null);
        assert_eq!(
            before,
            folder
                .symlink_metadata()
                .ok()
                .map(|m| m.permissions().mode())
        );
        assert!(result.is_err());
        tests.push((Array(vec![s("observer"), s(name)]), result));
    }
    let missing = home.path().join("absent");
    tests.push((
        Array(vec![s("missing"), s("from_peer_link")]),
        from_peer_link(0.0, Some(&missing), Some(0)).map(|v| v.unwrap_or(Null)),
    ));
    tests.push((
        Array(vec![s("missing"), s("from_peer_link_hosts")]),
        from_peer_link_hosts(0.0, Some(&missing), Some(0)).map(Array),
    ));
    compare(home.path(), tests);
    assert!(!missing.exists());
}

#[test]
// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
fn challenge_before_disclosure() {
    let home = temp();
    let proofs = oracle(SCRIPT, home.path(), &[Array(vec![s("proofs")])]);
    let Array(response) = &proofs[0] else {
        unreachable!()
    };
    let Array(pair) = &response[0] else {
        unreachable!()
    };
    let [Value::String(server), Value::String(client)] = pair.as_slice() else {
        unreachable!()
    };
    let (nc, ns) = ("1".repeat(32), "2".repeat(32));
    let mut random = rng();
    let kinds = [
        "nonce",
        "proof",
        "nonascii",
        r#"{"ns":"22222222222222222222222222222222","proof":"\ud800"}"#,
        r#"{"ns":"22222222222222222222222222222222","proof":["é"]}"#,
        r#"{"ns":"bad","proof":"\ud800"}"#,
        "refuse",
        "",
        "null",
        "[]",
        "{",
        "NaN",
        r#"{"ns":1,"ns":2}"#,
        "pass",
    ];
    let mut tests = Vec::new();
    for i in 0..kinds.len() + cases() {
        let mode = if i < kinds.len() {
            kinds[i]
        } else if random.below(2) == 0 {
            "pass"
        } else {
            *random.choice(&kinds)
        };
        let status = *random.choice(&[200, 403, 500]);
        let payload = *random.choice(&[
            "",
            r#"{"peers":[]}"#,
            "null",
            r#"{"x":1,"x":2}"#,
            "Infinity",
            "-Infinity",
            "NaN",
            "{}",
            "[",
            r#"{"x":"🍎"}"#,
        ]);
        let seconds = *random.choice(&[0.25, 1.0, 3.1, 12.0]);
        let mut hello = Value::object(vec![("ns", s(&ns)), ("proof", Value::string(server))]);
        match mode {
            "nonce" => hello.set("ns", Value::string("A".repeat(32))),
            "proof" => hello.set("proof", s("")),
            "nonascii" => hello.set("proof", s("é")),
            _ => (),
        }
        let raw = match mode {
            "pass" | "nonce" | "proof" | "nonascii" | "refuse" => {
                json::dumps(&hello, json::DUMPS_COMPACT)
            }
            _ => mode.into(),
        };
        let mut calls = 0;
        let result = control_get_with(&[b'0'; 64], &nc, 0, "/control/peers", seconds, |request| {
            calls += 1;
            assert_eq!(request.port, 0);
            if calls == 1 {
                assert_eq!(request.path, "/control/hello");
                assert!(request.headers == [("X-Agiw-Client-Nonce", nc.as_str())]);
                assert_eq!(request.deadline, seconds.min(3.0));
                assert_eq!(request.limit, 1024);
                Ok((
                    if mode == "refuse" { 403 } else { 200 },
                    raw.as_bytes().to_vec(),
                ))
            } else {
                assert_eq!(mode, "pass");
                assert_eq!(request.path, "/control/peers");
                assert!(
                    request.headers
                        == [
                            ("X-Agiw-Control-Nonce", ns.as_str()),
                            ("Content-Type", "application/json"),
                            ("X-Agiw-Control-Proof", client.as_str().unwrap())
                        ]
                );
                assert_eq!(request.deadline, seconds);
                assert_eq!(request.limit, CONTROL_LIMIT - raw.len());
                Ok((status, payload.as_bytes().to_vec()))
            }
        })
        .map(|(status, value)| Array(vec![Value::integer(status.into()), value]));
        assert_eq!(calls, if mode == "pass" { 2 } else { 1 });
        tests.push((
            Array(vec![
                s("handshake"),
                s(mode),
                Value::integer(status.into()),
                s(payload),
                Float(seconds),
            ]),
            result,
        ));
    }
    compare(home.path(), tests);
}

#[test]
// peer_feed.py: def from_peer_link(now, state_dir=None, port=None)
fn windows_selection() {
    let home = temp();
    let mut random = rng();
    let mut tests = Vec::new();
    let doc = Value::object(vec![
        ("host", s("windows")),
        ("models", Array(vec![])),
        ("schemaVersion", Value::integer(1)),
        ("observedAt", s("1970-01-01T00:00:00Z")),
    ]);
    let row = Value::object(vec![
        ("host", s("windows")),
        ("state", s("connected")),
        ("paired", Bool(true)),
        ("status", doc),
    ]);
    let mut values = vec![
        Null,
        s("ab"),
        Bool(true),
        Array(vec![Null]),
        Array(vec![s("x")]),
        Array(vec![]),
        Array(vec![row.clone()]),
    ];
    for _ in 0..cases() {
        let mut rows = Vec::new();
        for _ in 0..random.below(5) {
            let mut entry = row.clone();
            match random.below(7) {
                0 => entry.set("host", s("mac")),
                1 => entry.set("paired", Bool(false)),
                2 => entry.set("status", Bool(true)),
                3 => entry.set("state", s("connecting")),
                4 => entry.set("status", Null),
                5 => entry.set("paired", Value::integer(1)),
                _ => (),
            }
            rows.push(entry);
        }
        values.push(Array(rows));
    }
    for (i, peers) in values.into_iter().enumerate() {
        let status = if i > 6 && random.below(9) == 0 {
            403
        } else {
            200
        };
        let now = *random.choice(&[0.0, 30.0, 30.01, 60.1, -2.01]);
        let listing = Value::object(vec![("peers", peers)]);
        let result = windows_peer(now, status, &listing).map(|v| v.unwrap_or(Null));
        tests.push((
            Array(vec![
                s("windows"),
                Value::integer(status.into()),
                listing,
                Float(now),
            ]),
            result,
        ));
    }
    compare(home.path(), tests)
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
fn socket_read_errors() {
    use std::io::{self, Read};
    struct Reset;
    impl Read for Reset {
        // CPython 3.13, Lib/socket.py: def readinto(self, b)
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "fixture reset",
            ))
        }
    }
    let home = temp();
    let mut random = rng();
    let mut tests = Vec::new();
    let reply = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntrue\r\n0\r\n\r\n";
    let offsets = [0, 17, reply.len() - 9];
    for i in 0..offsets.len() + cases() {
        let wire = &reply[..offsets
            .get(i)
            .copied()
            .unwrap_or_else(|| random.below(reply.len()))];
        tests.push((
            Array(vec![s("reset"), s(wire), Value::integer(16)]),
            control_response(wire.as_bytes().chain(Reset), 16).map(|_| Null),
        ));
    }
    compare(home.path(), tests)
}

#[test]
// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
fn negative_chunk_sizes() {
    let home = temp();
    let mut tests = Vec::new();
    for size in [
        "-2",
        "-1",
        "-0",
        "-x",
        "-8000000000000001",
        "2\r\nok\r\n-2;ext",
    ] {
        let wire = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\nhi\r\n0\r\n\r\n"
        );
        let result = control_response(wire.as_bytes(), 1024).map(|(status, bytes)| {
            Array(vec![
                Value::integer(status.into()),
                s(String::from_utf8(bytes).unwrap()),
            ])
        });
        tests.push((
            Array(vec![s("response"), s(wire), Value::integer(1024)]),
            result,
        ));
    }
    compare(home.path(), tests);
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
fn framed_responses() {
    let home = temp();
    let mut tests = Vec::new();
    let mut response = |wire: &str, limit| {
        let result = control_response(wire.as_bytes(), limit).map(|(status, bytes)| {
            Array(vec![
                Value::integer(status.into()),
                Value::string(String::from_utf8(bytes).unwrap()),
            ])
        });
        tests.push((
            Array(vec![s("response"), s(wire), Value::integer(limit as i128)]),
            result,
        ));
    };
    for wire in [
        "",
        "bad\r\n",
        "HTTP/3 200 OK\r\n\r\n",
        "HTTP/1.0 200 OK\r\n\r\n{}",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\n{}",
        "HTTP/1.1 204 No Content\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;x\r\n{}\r\n0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nx\r\n",
    ] {
        for limit in [1, 2, 5] {
            response(wire, limit);
        }
    }
    let header = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    for body in [
        "2710\r\n{}",
        "2\r\n{",
        "2\r\n{}",
        "2\r\n{}\r",
        "2\r\n{}\r\n",
        "2\r\n{}\r\nx\r\n",
        "1\r\n{\r\n2\r\n}",
        "1\r\n{\r\n1\r\n}\r\n0\r\n\r\n",
    ] {
        for limit in [1, 2, 5] {
            response(&format!("{header}{body}"), limit);
        }
    }
    for length in [8191, 8192, 8193] {
        let payload = "a".repeat(length);
        for limit in [1, 8191, 8192, 8193] {
            response(&format!("{header}2001\r\n{payload}"), limit);
            response(&format!("{header}{length:x}\r\n{payload}\r\n2\r\nb"), limit);
        }
    }
    for count in [100, 101] {
        let trailers = "X-Test: t\r\n".repeat(count);
        for limit in [1, 2] {
            response(&format!("{header}2\r\n{{}}\r\n0\r\n{trailers}\r\n"), limit);
        }
    }
    let mut random = rng();
    for _ in 0..cases() {
        let length = 1 + random.below(64);
        let body = format!(
            "1\r\nx\r\n{length:x}\r\n{}\r\n0\r\n\r\n",
            "y".repeat(length)
        );
        let end = random.below(body.len() + 1);
        response(
            &format!("{header}{}", &body[..end]),
            random.below(length + 2),
        );
    }
    assert_eq!(tests.len(), 82 + cases());
    for raw in [
        "null",
        "{",
        "1e999",
        r#"{"d":true,"d":false}"#,
        "[1,NaN]",
        "[-Infinity]",
        "[Infinity]",
        "\u{feff}{}",
        "\n[3,]",
        "{\"a\":1}",
        r#"{"\ud800":"\udcff"}"#,
        r#"{"\ud800":1,"\ufffd":2}"#,
        r#"{"\ud800":1,"\ud800":2}"#,
    ] {
        tests.push((
            Array(vec![s("strict"), s(raw)]),
            strict_json(raw.as_bytes()),
        ));
    }
    compare(home.path(), tests);
}
