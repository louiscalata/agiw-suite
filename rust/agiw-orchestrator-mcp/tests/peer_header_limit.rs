pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, peer_feed::control_response};
use std::io::{self, Read};
use suite_oracle::{corpus, Oracle};

struct End(bool);

impl Read for End {
    // CPython 3.13, Lib/http/client.py: def _read_headers(fp)
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        if self.0 {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(0)
        }
    }
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
fn header_limit() {
    let mut oracle = Oracle::new(include_str!("peer_header_limit.pyfragment"));
    let mut check = |count: usize, tail: &str, timeout: bool| {
        let wire = format!("HTTP/1.1 200 OK\r\n{}{tail}", "X: v\r\n".repeat(count));
        let expected = oracle.ask(&Value::Array(vec![
            Value::string(&wire),
            Value::Bool(timeout),
        ]));
        let result = control_response(wire.as_bytes().chain(End(timeout)), 65536);
        let actual = match result {
            Ok((code, body)) => Value::Array(vec![
                Value::integer(code.into()),
                Value::string(String::from_utf8(body).unwrap()),
            ]),
            Err(error) => Value::Array(vec![
                Value::string(error.class),
                Value::string(error.message),
            ]),
        };
        assert_eq!(
            actual,
            expected,
            "{count} headers, {} more bytes, timeout {timeout}",
            tail.len()
        );
    };
    for count in 99..=101 {
        check(count, "", true);
        for tail in ["\r\nbody", "\n", "Y: v\r\n\r\n", ""] {
            check(count, tail, false);
        }
        for size in [65536, 65537] {
            check(count, &format!("Y:{}\n", "v".repeat(size - 3)), false);
        }
    }
    let (mut rng, cases) = corpus(32);
    for _ in 0..cases {
        check(
            97 + rng.below(7),
            &"Y: v\r\n"[..rng.below(7)],
            rng.below(2) == 1,
        );
    }
}

#[test]
fn declared_body_must_be_complete() {
    for (status, header, want) in [
        (200, "", "{}"),
        (200, "Content-Length: 2\r\n", "{}"),
        (204, "Content-Length: 5\r\n", ""),
    ] {
        let wire = format!("HTTP/1.1 {status} OK\r\n{header}\r\n{{}}");
        assert_eq!(
            control_response(wire.as_bytes(), 1024).unwrap().1,
            want.as_bytes()
        );
    }
    let wire = b"HTTP/1.1 200 OK\r\nContent-Length: 25\r\n\r\n{\"peers\":[]}";
    assert_eq!(
        control_response(wire.as_slice(), 1024).unwrap_err().class,
        "IncompleteRead"
    );
}
