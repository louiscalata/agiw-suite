pub mod suite_oracle;

use agiw_orchestrator_mcp::fleet::{self, ROUTER_CONFIG, WORKERS};
use agiw_orchestrator_mcp::fleet_router_client::{RequestError, Transport};
use agiw_orchestrator_mcp::fleet_router_client_live::{load_workers, main, LiveTransport};
use agiw_orchestrator_mcp::json::{self, Value};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, Oracle};

const WAIT: Duration = Duration::from_secs(5);
const WORKER: &str = WORKERS[0];
const FAKE: &[u8] = b"  fixture-only-0123456789-abcdefghij-12345\n";

// agiw/windows_worker.py: def load_token(path)
fn fixture_file(root: &Path, name: &str, data: &[u8], mode: u32) -> Value {
    let path = root.join(name);
    fs::write(&path, data).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    Value::string(path.to_str().unwrap())
}

// agiw/fleet_router_client.py: def load_workers(path)
fn oracle() -> Oracle {
    let oracle = Oracle::new(include_str!("fleet_router_client_live.pyfragment"));
    fs::create_dir(oracle.home.join("preview-pilot")).unwrap();
    fs::write(oracle.home.join(ROUTER_CONFIG), "{}").unwrap();
    fixture_file(&oracle.home, "fixture", FAKE, 0o600);
    oracle
}

// agiw/fleet_router_client.py: def load_workers(path)
fn row(root: &Path, port: u16) -> Value {
    Value::object(vec![
        (
            "token_file",
            Value::string(root.join("fixture").to_str().unwrap()),
        ),
        ("url", Value::string(format!("http://127.0.0.1:{port}/"))),
        ("model", Value::string("fixture-model")),
        ("job_timeout_s", Value::Float(1.25)),
    ])
}

// agiw/fleet_router_client.py: def load_workers(path)
fn config(row: Value) -> Value {
    Value::object(vec![
        ("jev_preanalysis", Value::string("off")),
        ("workers", Value::object(vec![(WORKER, row)])),
    ])
}

// agiw/fleet_router_client.py: def load_workers(path)
fn save(root: &Path, config: &Value) {
    fs::write(
        root.join("config.json"),
        json::dumps(config, json::DUMPS_COMPACT),
    )
    .unwrap();
}

// agiw/fleet_router_client.py: def load_workers(path)
fn compare_load(oracle: &mut Oracle, reason: Option<&str>) {
    let answer = oracle.ask(&Value::object(vec![]));
    if let Some(reason) = reason {
        assert_eq!(answer.as_str(), Some(reason));
    }
    let actual = match load_workers(&oracle.home, &oracle.home.join("config.json")) {
        Ok((workers, config)) => Value::Array(vec![workers.rows().clone(), config]),
        Err(e) if e.code == fleet::REFUSED => Value::string(e.message),
        Err(e) => Value::string(e.code),
    };
    assert_eq!(actual, answer);
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn listener() -> (TcpListener, u16) {
    (0..64)
        .find_map(|_| {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            (port >= 40000).then_some((listener, port))
        })
        .expect("OS-assigned high port")
}

#[test]
fn default_and_explicit_wait_at_same_value() {
    let mut oracle = oracle();
    for wait in [Value::Null, Value::integer(90)] {
        let mut item = row(&oracle.home, 9);
        item.set("job_timeout_s", wait);
        save(&oracle.home, &config(item));
        compare_load(&mut oracle, None);
    }
}

#[test]
// agiw/fleet_router_client.py: def load_workers(path)
fn load_workers_parity() {
    let mut oracle = oracle();
    let root = oracle.home.clone();
    let (_listener, port) = listener();
    for (raw, reason) in [
        ("{", "CONFIG_INVALID"),
        ("[]", "CONFIG_INVALID"),
        (r#"{"x":0,"x":1}"#, "CONFIG_INVALID"),
        (r#"{"x":NaN}"#, "CONFIG_INVALID"),
        (r#"{"jev_preanalysis":null}"#, "JEV_PREANALYSIS_INVALID"),
        ("{}", "WORKERS_REQUIRED"),
        (r#"{"workers":{}}"#, "WORKERS_REQUIRED"),
        (r#"{"workers":{"":{}}}"#, "WORKER_CONFIG_INVALID"),
        (r#"{"workers":{"other":null}}"#, "WORKER_CONFIG_INVALID"),
        (r#"{"workers":{"other":{}}}"#, "UNKNOWN_WORKER_ID"),
    ] {
        fs::write(root.join("config.json"), raw).unwrap();
        compare_load(&mut oracle, Some(reason));
    }
    save(&root, &config(Value::object(vec![])));
    compare_load(&mut oracle, Some("TOKEN_REQUIRED"));
    symlink(root.join("fixture"), root.join("link")).unwrap();
    for (key, value, reason) in [
        ("token_file", Value::string(""), "TOKEN_REQUIRED"),
        (
            "token_file",
            Value::string(root.join("link").to_str().unwrap()),
            "TOKEN_FILE_UNSAFE",
        ),
        (
            "token_file",
            fixture_file(&root, "mode", FAKE, 0o644),
            "TOKEN_MODE_UNSAFE",
        ),
        (
            "token_file",
            fixture_file(&root, "large", &[b'x'; 4097], 0o600),
            "TOKEN_TOO_LARGE",
        ),
        (
            "token_file",
            fixture_file(&root, "small", &[b'x'; 31], 0o600),
            "TOKEN_TOO_SHORT",
        ),
        (
            "token_file",
            Value::string(root.join("absent").to_str().unwrap()),
            "FILENOTFOUNDERROR",
        ),
        ("url", Value::Null, "URL_REQUIRED"),
        (
            "url",
            Value::string(format!("https://127.0.0.1:{port}")),
            "URL_REFUSED",
        ),
        ("url", Value::string("http://127.0.0.1:bad"), "VALUEERROR"),
        (
            "url",
            Value::string(format!("http://192.0.2.1:{port}")),
            "NON_LOOPBACK_URL_REQUIRES_ALLOW_LAN",
        ),
        ("job_timeout_s", Value::Bool(true), "JOB_TIMEOUT_INVALID"),
        ("job_timeout_s", Value::integer(1201), "JOB_TIMEOUT_INVALID"),
        (
            "response_format",
            Value::string("other"),
            "RESPONSE_FORMAT_INVALID",
        ),
        (
            "request_mode",
            Value::string("other"),
            "REQUEST_MODE_INVALID",
        ),
    ] {
        let mut item = row(&root, port);
        item.set(key, value);
        save(&root, &config(item));
        compare_load(&mut oracle, Some(reason));
    }
    let mut item = row(&root, port);
    item.set("job_timeout_s", Value::Null);
    save(&root, &config(item));
    for lane in [
        Value::object(vec![]),
        Value::object(vec![
            ("model_timeout_s", Value::Float(22.5)),
            ("request_mode", Value::string("completion-grammar")),
        ]),
        Value::object(vec![
            ("job_timeout_s", Value::integer(1200)),
            ("response_format", Value::string("json-object")),
        ]),
        Value::object(vec![("job_timeout_s", Value::Null)]),
        Value::Null,
    ] {
        let defaults = Value::object(vec![("lanes", Value::object(vec![(WORKER, lane)]))]);
        fs::write(
            root.join(ROUTER_CONFIG),
            json::dumps(&defaults, json::DUMPS_COMPACT),
        )
        .unwrap();
        compare_load(&mut oracle, None);
    }
    fs::write(root.join(ROUTER_CONFIG), "{}").unwrap();
    let (mut rng, count) = corpus(48);
    for _ in 0..count {
        let mut item = row(&root, port);
        let seconds = rng.below(1300) as i128;
        item.set(
            "job_timeout_s",
            rng.choice(&[
                Value::Null,
                Value::Bool(false),
                Value::Float(1.5),
                Value::integer(seconds),
            ])
            .clone(),
        );
        item.set(
            "disable_thinking",
            rng.choice(&[Value::integer(1), Value::Bool(true)]).clone(),
        );
        item.set(
            "response_format",
            rng.choice(&[
                Value::Null,
                Value::string("json-schema"),
                Value::string("invalid"),
            ])
            .clone(),
        );
        item.set(
            "request_mode",
            Value::string(*rng.choice(&["chat", "completion-grammar", "invalid"])),
        );
        save(&root, &config(item));
        compare_load(&mut oracle, None);
    }
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn exchange(stream: TcpStream, reply: &[u8]) -> Vec<u8> {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    let mut input = BufReader::new(stream);
    let mut request = Vec::new();
    let mut length = 0;
    loop {
        let mut line = Vec::new();
        assert!(
            input
                .by_ref()
                .take(8192)
                .read_until(b'\n', &mut line)
                .unwrap()
                > 0
        );
        if let Some(size) = line.strip_prefix(b"Content-Length: ") {
            length = std::str::from_utf8(size)
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap();
        }
        if !line.starts_with(b"User-Agent: ") {
            request.extend_from_slice(&line);
        }
        if line == b"\r\n" {
            break;
        }
        assert!(request.len() < 32768);
    }
    assert!(length < 32768);
    assert_eq!(
        input
            .by_ref()
            .take(length as u64)
            .read_to_end(&mut request)
            .unwrap(),
        length
    );
    input.get_mut().write_all(reply).unwrap();
    request
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn serve<B: AsRef<[u8]> + Send + 'static>(
    listener: TcpListener,
    replies: Vec<B>,
) -> Receiver<Vec<Vec<u8>>> {
    listener.set_nonblocking(true).unwrap();
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies.iter().chain(&replies) {
            let deadline = Instant::now() + WAIT;
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        requests.push(exchange(stream, reply.as_ref()));
                        break;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => return,
                }
            }
        }
        let _ = send.send(requests);
    });
    recv
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn compare_wire(wire: Receiver<Vec<Vec<u8>>>) {
    let requests = wire.recv_timeout(WAIT).unwrap();
    let (python, rust) = requests.split_at(requests.len() / 2);
    assert!(!python.is_empty());
    assert_eq!(python, rust);
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn reply(status: u16, body: &str) -> String {
    let extra = if status == 302 {
        "Location: /refused\r\n"
    } else {
        ""
    };
    format!(
        "HTTP/1.1 {status} fixture\r\n{extra}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn compare_request(oracle: &mut Oracle, method: &str, body: Value, response: Option<String>) {
    let (listener, port) = listener();
    save(&oracle.home, &config(row(&oracle.home, port)));
    let wire = match response {
        Some(response) => Some(serve(listener, vec![response])),
        None => {
            drop(listener);
            None
        }
    };
    let path = if method == "POST" {
        "/v1/jobs"
    } else {
        "/v1/ready"
    };
    let answer = oracle.ask(&Value::object(vec![
        ("name", Value::string(WORKER)),
        ("method", Value::string(method)),
        ("path", Value::string(path)),
        ("body", body.clone()),
    ]));
    let (workers, _) = load_workers(&oracle.home, &oracle.home.join("config.json")).unwrap();
    let mut transport = LiveTransport {
        workers: &workers,
        worker_timeouts: Default::default(),
    };
    let actual =
        match transport.request(WORKER, method, path, (body != Value::Null).then_some(&body)) {
            Ok((status, value)) => Value::Array(vec![Value::integer(status.into()), value]),
            Err(RequestError::Http) => Value::string("http"),
            Err(RequestError::Probe) => Value::string("probe"),
            Err(RequestError::ReceiptUnread(reason)) => Value::string(reason),
            Err(RequestError::Other(kind)) => panic!("{kind}"),
        };
    assert_eq!(actual, answer);
    if let Some(wire) = wire {
        compare_wire(wire);
    } else {
        assert_eq!(actual.as_str(), Some("probe"));
    }
}

#[test]
// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn request_parity() {
    let mut oracle = oracle();
    let data = Value::object(vec![
        ("z", Value::string("a\n\"é😀")),
        (
            "a",
            Value::Array(vec![Value::Float(2.5), Value::Null, Value::Bool(false)]),
        ),
    ]);
    for response in [
        reply(200, r#"{"ok":true}"#),
        reply(201, "[]"),
        reply(404, "invalid"),
        reply(302, "{}"),
        "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n".into(),
        "HTTP/1.1 302 Found\r\nLocation: data:,fixture\r\n\r\n".into(),
        reply(200, "{"),
        reply(200, r#"{"a":1,"a":2}"#),
        reply(200, "Infinity"),
        reply(200, &format!("\"{}\"", "x".repeat(65536))),
        reply(200, &format!("{}42x", " ".repeat(65535))),
        format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10002\r\n{}42x\r\n0\r\n\r\n", " ".repeat(65535)),
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1\r\n}\r\n0\r\n\r\n".into(),
    ] {
        compare_request(&mut oracle, "GET", Value::Null, Some(response.clone()));
        compare_request(&mut oracle, "POST", data.clone(), Some(response));
    }
    compare_request(&mut oracle, "GET", Value::Null, None);
    compare_request(&mut oracle, "POST", Value::Null, Some(reply(200, "true")));
    let (mut rng, count) = corpus(12);
    for _ in 0..count {
        let body = Value::object(vec![
            ("text", Value::string(suite_oracle::soup(&mut rng, 8))),
            ("n", Value::integer(rng.next_u64().into())),
        ]);
        compare_request(&mut oracle, "POST", body, Some(reply(200, "null")));
    }
}

// agiw/fleet_router_client.py: def main(argv=None)
fn compare_cli(oracle: &mut Oracle, args: &[&str], expected_code: u8) -> String {
    let argv = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let answer = oracle.ask(&Value::object(vec![(
        "argv",
        Value::Array(argv.iter().map(Value::string).collect()),
    )]));
    let (code, out, err) = main(
        &argv,
        Some("80"),
        &oracle.home,
        Some(&mut |_, _| Ok(Value::Null)),
        &mut || 1700000000.0,
        || 741,
    );
    assert_eq!(
        Value::Array(vec![
            Value::integer(code.into()),
            Value::string(&out),
            Value::string(err)
        ]),
        answer
    );
    assert_eq!(code, expected_code);
    out
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn receipt() -> Value {
    let route = agiw_orchestrator_mcp::fleet_routing_plan::RoutePlan::for_local(WORKER, false);
    Value::object(vec![
        ("kind", Value::string("agiw.windows.job-receipt.v1")),
        ("schema_version", Value::integer(2)),
        ("worker_id", Value::string(WORKER)),
        ("job_id", Value::string("sample")),
        ("model", Value::string("fixture-model")),
        ("outcome", Value::string("COMPLETED")),
        ("program", Value::string("nisi-smoke.mjs")),
        ("route", route.as_dict()),
        ("workerCommit", Value::Null),
        ("reportStored", Value::Bool(true)),
        (
            "runId",
            Value::string("01234567-89ab-cdef-0123-456789abcdef"),
        ),
        ("reportSha256", Value::string("a".repeat(64))),
        ("reportPath", Value::string("report.txt")),
        ("receiptPath", Value::string("receipt.json")),
        ("started_unix", Value::integer(1699999999)),
        ("finished_unix", Value::integer(1700000000)),
    ])
}

// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn padded_receipt(size: usize) -> String {
    let mut body = json::dumps(&receipt(), json::DUMPS_COMPACT);
    assert!(body.len() <= size);
    body.extend(std::iter::repeat_n(' ', size - body.len()));
    body
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn compare_dispatch(oracle: &mut Oracle, post: impl AsRef<[u8]>, code: u8, marker: &str) {
    let (listener, port) = listener();
    save(&oracle.home, &config(row(&oracle.home, port)));
    let ready = reply(
        200,
        &format!(
            r#"{{"worker_id":"{WORKER}","busy":false,"model_ready":true,"model":"fixture-model"}}"#
        ),
    );
    let wire = serve(listener, vec![ready.into_bytes(), post.as_ref().to_vec()]);
    let file = oracle.home.join("config.json");
    let args = ["--config", file.to_str().unwrap(), "--job-id", "sample"];
    let out = compare_cli(oracle, &args, code);
    assert!(out.contains(marker), "{out}");
    compare_wire(wire);
}

// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn chunk(body: &str, end: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n{end}",
        body.len()
    )
}

const RECEIPT_LIMIT: usize = 3_407_872;

#[test]
// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn padded_receipt_has_exact_byte_length() {
    for size in [RECEIPT_LIMIT, RECEIPT_LIMIT + 1] {
        assert_eq!(padded_receipt(size).len(), size);
    }
}

#[test]
// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn post_preserves_an_artifact_larger_than_metadata() {
    let mut oracle = oracle();
    let mut receipt = receipt();
    receipt.set(
        "artifact",
        Value::object(vec![("content", Value::string("x".repeat(70_000)))]),
    );
    let response = reply(200, &json::dumps(&receipt, json::DUMPS_COMPACT));
    compare_request(&mut oracle, "POST", Value::Null, Some(response.clone()));
    compare_dispatch(&mut oracle, response, 0, "COMPLETED");
}

#[test]
// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn post_accepts_the_full_receipt_limit() {
    let mut oracle = oracle();
    let body = padded_receipt(RECEIPT_LIMIT);
    compare_dispatch(&mut oracle, reply(200, &body), 0, "COMPLETED");
    compare_dispatch(&mut oracle, chunk(&body, "0\r\n\r\n"), 0, "COMPLETED");
    compare_dispatch(&mut oracle, chunk(&body, ""), 2, "RECEIPT_INCOMPLETE");
}

#[test]
// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn post_rejects_one_extra_byte_before_parsing() {
    let mut oracle = oracle();
    let body = padded_receipt(RECEIPT_LIMIT + 1);
    for response in [
        reply(200, &body),
        chunk(&body, "0\r\n\r\n"),
        format!("HTTP/1.1 200 OK\r\n\r\n{body}"),
    ] {
        compare_dispatch(&mut oracle, response, 2, "RECEIPT_TOO_LARGE");
    }
}

#[test]
// agiw/fleet_router_client.py: def _read_capped(response, limit=RECEIPT_BODY_LIMIT)
fn post_rejects_short_bodies_even_with_valid_json() {
    let mut oracle = oracle();
    for response in [
        "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Length: 3407873\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{}",
    ] {
        compare_dispatch(&mut oracle, response, 2, "RECEIPT_INCOMPLETE");
    }
}

#[test]
// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn post_detects_cut_json_and_unicode_without_a_declared_length() {
    let mut oracle = oracle();
    for response in [
        &b"HTTP/1.1 200 OK\r\n\r\n{\"a\":"[..],
        &b"HTTP/1.1 200 OK\r\n\r\n{\"a\":\"\xc3"[..],
    ] {
        compare_dispatch(&mut oracle, response, 2, "RECEIPT_INCOMPLETE");
    }
}

#[test]
// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn post_distinguishes_invalid_receipts_from_incomplete_reads() {
    let mut oracle = oracle();
    for response in [
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{",
        "HTTP/1.1 201 Created\r\n\r\n{",
        "HTTP/1.1 200 OK\r\n\r\n{\"a\":1,\"a\":2}",
        "HTTP/1.1 200 OK\r\n\r\nInfinity",
    ] {
        compare_dispatch(&mut oracle, response, 2, "DISPATCH_FAILED");
    }
}

#[test]
// agiw/fleet_router_client.py: def probe(self)
fn ready_probe_keeps_its_metadata_limit() {
    let mut oracle = oracle();
    let ready = format!(
        r#"{{"worker_id":"{WORKER}","busy":false,"model_ready":true,"pad":"{}"}}"#,
        "x".repeat(70_000)
    );
    compare_request(&mut oracle, "GET", Value::Null, Some(reply(200, &ready)));
}

#[test]
// agiw/fleet_router_client.py: def main(argv=None)
fn main_parity() {
    let mut oracle = oracle();
    let file = oracle.home.join("config.json");
    let path = file.to_str().unwrap();
    compare_cli(&mut oracle, &["--help"], 0);
    compare_cli(&mut oracle, &[], 2);
    compare_cli(&mut oracle, &["--config", path, "--workload", "other"], 2);
    assert!(compare_cli(&mut oracle, &["--config", path], 2).contains("ROUTER_INPUT_INVALID"));
    fs::create_dir(&file).unwrap();
    compare_cli(&mut oracle, &["--config", path], 2);
    fs::remove_dir(&file).unwrap();
    fs::write(&file, "{").unwrap();
    assert!(compare_cli(&mut oracle, &["--config", path], 2).contains("CONFIG_INVALID"));
    let ready = reply(
        200,
        &format!(
            r#"{{"worker_id":"{WORKER}","busy":false,"model_ready":true,"model":"fixture-model"}}"#
        ),
    );
    for (replies, code, marker) in [
        (vec![reply(302, "{}")], 2, "no-verified-local-worker"),
        (vec![ready.clone(), reply(302, "{}")], 2, "DISPATCH_FAILED"),
        (vec![ready.clone(), reply(404, "{}")], 2, "DISPATCH_FAILED"),
        (vec![ready.clone(), reply(201, "{}")], 2, "DISPATCH_REFUSED"),
        (
            vec![
                ready.clone(),
                reply(200, &json::dumps(&receipt(), json::DUMPS_COMPACT)),
            ],
            0,
            "COMPLETED",
        ),
    ] {
        let (listener, port) = listener();
        let mut item = row(&oracle.home, port);
        item.set("max_tokens", Value::integer(64));
        item.set("disable_thinking", Value::Bool(true));
        item.set("request_mode", Value::string("completion-grammar"));
        let mut cfg = config(item);
        cfg.set("workload", Value::string("gpu-heavy"));
        save(&oracle.home, &cfg);
        let wire = serve(listener, replies);
        let out = compare_cli(&mut oracle, &["--config", path, "--job-id", "sample"], code);
        assert!(out.contains(marker));
        compare_wire(wire);
    }
    assert!(
        compare_cli(&mut oracle, &["--config", path, "--program", "unknown"], 2)
            .contains("PROGRAM_REFUSED")
    );
    let (listener, port) = listener();
    save(
        &oracle.home,
        &Value::object(vec![(
            "workers",
            Value::object(vec![(WORKER, row(&oracle.home, port))]),
        )]),
    );
    fs::write(
        oracle.home.join(agiw_orchestrator_mcp::fleet_jev::TASKS),
        r#"{"schemaVersion":1,"tasks":{"nisi-smoke.mjs":{"taskId":"demo","mode":"analysis","language":"javascript","allowedFiles":["nisi-smoke.mjs"],"acceptanceCriteria":["fixture"]}}}"#,
    ).unwrap();
    let wire = serve(listener, vec![ready]);
    let out = compare_cli(&mut oracle, &["--config", path], 2);
    assert!(out.contains("JEV_PREANALYSIS_FAILED:JEV_RESPONSE_INVALID"));
    compare_wire(wire);
}
