use super::*;

const GOOD: &str = "GET / HTTP/1.1\r\nConnection: close\r\n\r\n";

// http/server.py: def handle_one_request(self)
fn wire(link: &PeerLink, data: &str) -> String {
    let input: Vec<_> = data.chars().map(|c| u8::try_from(c).unwrap()).collect();
    let mut output = vec![];
    assert!(process_request_thread(
        link,
        input.as_slice(),
        &mut output,
        LOCAL,
        ([127, 0, 0, 1], 0).into()
    )
    .is_ok());
    output.into_iter().map(char::from).collect()
}

// http/server.py: def handle(self)
fn check(oracle: &mut Oracle, link: &PeerLink, data: &str, mode: &str) {
    let mut ask = |raw: &str, kind: &str| {
        oracle.ask(&Array(vec![
            Value::string("wire"),
            Value::string(raw),
            Value::string(kind),
        ]))
    };
    let want = ask(data, mode);
    let actual = if mode == "persistent" {
        let hello = format!(
            "GET /control/hello HTTP/1.1\r\nConnection: keep-alive\r\nX-Agiw-Client-Nonce: {}\r\n\r\n",
            "0".repeat(32)
        );
        let response = wire(link, &(hello + data));
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        let (_, rest) = response.split_once("\r\n\r\n").unwrap();
        rest.get(rest.find("HTTP/").unwrap_or(rest.len())..)
            .unwrap()
            .to_owned()
    } else {
        wire(link, data)
    };
    assert_eq!(Value::string(wire(link, GOOD)), ask(GOOD, "normal"));
    let valid = format!(
        "GET /control/hello HTTP/1.1\r\nX-Agiw-Client-Nonce: {}\r\n\r\n",
        "0".repeat(32)
    );
    let good = wire(link, &valid);
    assert!(good.starts_with("HTTP/1.0 200 OK\r\n"));
    let (_, body) = good.split_once("\r\n\r\n").unwrap();
    let hello = p::strict_json_text(body).unwrap();
    let nonce = hello.get("ns").and_then(Value::as_str).unwrap();
    assert!(link.take_control_challenge(nonce).is_some());
    assert!(
        want.as_str() == Some(&actual),
        "response mismatch for {mode}"
    );
}

#[test]
// http/server.py: def send_error(self, code, message=None, explain=None)
fn builtin_errors() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle);
    let mut inputs = vec![
        "GET / HTTP/2.0",
        "GET / extra HTTP/2.0",
        "GET / XYZ",
        "GET / a HTTP/1.1",
        "POST /",
        "GET",
        "GET / <&>",
    ]
    .into_iter()
    .map(|s| format!("{s}\r\n\r\n"))
    .collect::<Vec<_>>();
    inputs.extend([
        format!("GET / HTTP/1.1\r\n{}\r\n", "X: a\r\n".repeat(100)),
        format!("GET /{}\r\n", "a".repeat(65532)),
        format!("HEAD / HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(65536)),
        format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(65536)),
    ]);
    let (mut rng, count) = corpus(15);
    for _ in 0..count {
        inputs.push(format!(
            "GET / {}HTTP/{}.{}\r\n\r\n",
            rng.choice(&["", "extra "]),
            rng.below(5),
            rng.below(12)
        ));
    }
    for raw in inputs {
        check(&mut oracle, &link, &raw, "normal");
    }
}

#[test]
// http/server.py: def handle_expect_100(self)
fn expect_continue() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle);
    check(
        &mut oracle,
        &link,
        "POST /control/test HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\n{}",
        "persistent",
    );
}

#[test]
// http/server.py: def parse_request(self)
fn persistent() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle);
    for (version, fields) in [
        ("1.0", ""),
        ("1.0", "Connection: keep-alive\r\n"),
        ("1.1", "Expect: 100-continue\r\nConnection: close\r\n"),
        ("1.1", ""),
        ("1.0", "Expect: 100-continue\r\n"),
    ] {
        check(
            &mut oracle,
            &link,
            &format!("GET / HTTP/{version}\r\n{fields}\r\n{GOOD}"),
            "persistent",
        );
    }
}

#[test]
// peer_link.py: def do_POST(self)
fn http09() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle);
    for path in ["/", "/control/test"] {
        check(
            &mut oracle,
            &link,
            &format!("POST {path} HTTP/0.9\r\n\r\n"),
            "normal",
        );
    }
}

// peer_link.py: def _local_control(self, body)
fn authenticated(link: &PeerLink, method: &str, path: &str, body: &str, invalid: bool) -> String {
    let secret = link.control_token().unwrap();
    let nc = "c".repeat(32);
    let ns = link.new_control_challenge(&nc, &secret).unwrap().unwrap();
    let proof = if invalid {
        "é".to_string()
    } else {
        control_client_proof(&secret, &ns, &nc, method, path, body.as_bytes())
    };
    format!("{method} {path} HTTP/1.1\r\nX-Agiw-Control-Nonce: {ns}\r\nX-Agiw-Control-Proof: {proof}\r\nContent-Length: {}\r\n\r\n{body}",body.len())
}

#[test]
// peer_link.py: def _local_control(self, body)
fn non_ascii() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle);
    for (method, path, body) in [
        ("GET", "/control/peers", ""),
        ("POST", "/control/invite", "{}"),
    ] {
        let data = authenticated(&link, method, path, body, true);
        check(&mut oracle, &link, &data, "proof");
        assert!(wire(&link, &data).starts_with("HTTP/1.0 404 "));
    }
}

#[test]
// peer_link.py: def do_POST(self)
fn invite() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut link = fixture(&oracle);
    link.fixture_peer("B");
    for (mode, reply) in [
        ("bad", "oops\r\n".into()),
        ("protocol", "HTTP/2.0 200 OK\r\n".into()),
        ("closed", String::new()),
        ("long", "a".repeat(65537)),
    ] {
        link.options.transport = Arc::new(move |req| {
            client::http_with(req, &mut Stream(reply.as_bytes(), false), false)
                .map(|(response, _)| response)
        });
        let data = authenticated(&link, "POST", "/control/invite", r#"{"peer":"B"}"#, false);
        check(&mut oracle, &link, &data, mode);
    }
}
