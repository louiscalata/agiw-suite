mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value, LOADS};
use fuzz_support::{soup, XorShift64Star};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const NAMES: [&str; 5] = [
    "m5-macbook-pro",
    "dual-gpu-pc",
    "monterey-mac-pro",
    "other-box",
    "",
];

// agiw-suite, rust/agiw-orchestrator-mcp/tests/stdio_parity.rs: fn repository_root() -> PathBuf
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// agiw-suite, rust/agiw-orchestrator-mcp/tests/stdio_parity.rs: fn scratch(name: &str) -> PathBuf
fn scratch(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("agiw-fleet-parity-{}-{name}", std::process::id()));
    drop(std::fs::remove_dir_all(&path));
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

// CPython 3.13, Lib/socketserver.py: def serve_forever(self, poll_interval=0.5)
fn serve(listener: TcpListener, reply: Vec<u8>, stop: mpsc::Receiver<()>) {
    let deadline = Instant::now() + Duration::from_secs(60);
    for _ in 0..2 {
        let mut stream = loop {
            if Instant::now() >= deadline {
                return;
            }
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    let wait = stop.recv_timeout(Duration::from_millis(10));
                    if wait != Err(mpsc::RecvTimeoutError::Timeout) {
                        return;
                    }
                }
                Err(err) => panic!("accept: {err}"),
            }
        };
        stream.set_nonblocking(false).expect("blocking stream");
        let timeout = Some(Duration::from_secs(5));
        stream.set_read_timeout(timeout).expect("read timeout");
        stream.set_write_timeout(timeout).expect("write timeout");
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            if Instant::now() >= deadline {
                return;
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => request.extend_from_slice(&chunk[..count]),
            }
        }
        drop(stream.write_all(&reply));
        drop(stream.shutdown(std::net::Shutdown::Both));
    }
}

fn with_workers<T>(run: impl FnOnce(&mut dyn FnMut(Vec<u8>) -> u16) -> T) -> T {
    std::thread::scope(|scope| {
        // Dropping the senders wakes even workers skipped by both probes before the scope joins.
        let mut stops = Vec::new();
        run(&mut |reply| {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("address").port();
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let (stop, receiver) = mpsc::channel();
            stops.push(stop);
            std::thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn_scoped(scope, move || serve(listener, reply, receiver))
                .expect("spawn fake worker");
            port
        })
    })
}

// The scope joins every worker, so returning quickly means the unprobed one ended. Binding the port again
// would not prove it: a process started by the other test can briefly inherit the listener.
#[test]
fn unprobed_worker_ends_with_its_round() {
    let start = Instant::now();
    with_workers(|bind| bind(Vec::new()));
    assert!(start.elapsed() < Duration::from_secs(5));
}

// RFC 8259, Section 4: object = begin-object [ member *( value-separator member ) ] end-object
fn ready_body(rng: &mut XorShift64Star, name: &str) -> Vec<u8> {
    if rng.below(3) != 0 {
        let busy = rng.below(2) == 0;
        let model = rng.below(2) == 0;
        return format!("{{\"worker_id\":\"{name}\",\"busy\":{busy},\"model_ready\":{model}}}")
            .into_bytes();
    }
    let worker = match rng.below(8) {
        0 => "\"someone-else\"".to_string(),
        1 => "null".to_string(),
        _ => format!("\"{name}\""),
    };
    let busy = *rng.choice(&["true", "false", "false", "1", "null", "\"no\""]);
    let model = *rng.choice(&["true", "false", "1", "null"]);
    let mut text = match rng.below(12) {
        0 => format!("{{\"worker_id\":{worker},\"busy\":{busy}}}"),
        1 => format!(
            "{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model},\"busy\":{busy}}}"
        ),
        2 => {
            format!("{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model},\"x\":NaN}}")
        }
        3 => format!("[{{\"worker_id\":{worker}}}]"),
        4 => format!(
            "{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model},\"deep\":{}{}}}",
            "[".repeat(40),
            "]".repeat(40)
        ),
        5 => format!(" \n{{\"worker_id\" : {worker} , \"busy\":{busy},\"model_ready\":{model}}}\t"),
        6 => format!("{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model}}}x"),
        7 => format!(
            "{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model},\"big\":1e400}}"
        ),
        _ => format!("{{\"worker_id\":{worker},\"busy\":{busy},\"model_ready\":{model}}}"),
    };
    if rng.below(10) == 0 {
        text.push_str(&" ".repeat(65537));
    }
    match rng.below(14) {
        0 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        1 => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        2 => [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat(),
        3 => [text.as_bytes(), b"\xff"].concat(),
        _ => text.into_bytes(),
    }
}

// RFC 9112, Section 7.1: chunked-body = *chunk last-chunk trailer-section CRLF
fn chunked(rng: &mut XorShift64Star, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let take = (1 + rng.below(40)).min(rest.len());
        let size = match rng.below(10) {
            0 => format!("0x{take:x}"),
            1 => format!("{take:X};ext=1"),
            2 => format!(" {take:x}\t"),
            3 => format!("+{take:x}"),
            _ => format!("{take:x}"),
        };
        out.extend_from_slice(size.as_bytes());
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&rest[..take]);
        out.extend_from_slice(if rng.below(30) == 0 { b"??" } else { b"\r\n" });
        rest = &rest[take..];
    }
    match rng.below(10) {
        0 => out.extend_from_slice(b"-0\r\nTrailer: x\r\n\r\n"),
        1 => {}
        2 => out.extend_from_slice(b"zz\r\n"),
        _ => out.extend_from_slice(b"0\r\n\r\n"),
    }
    out
}

// RFC 9112, Section 2.1: HTTP-message = start-line CRLF *( field-line CRLF ) CRLF [ message-body ]
fn reply(rng: &mut XorShift64Star, name: &str) -> Vec<u8> {
    let body = ready_body(rng, name);
    if rng.below(2) == 0 {
        return [
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(),
            &body,
        ]
        .concat();
    }
    let status = *rng.choice(&[
        "HTTP/1.1 200 OK",
        "HTTP/1.0 200 OK",
        "HTTP/1.1 200",
        "HTTP/1.1 0200 OK",
        "HTTP/1.1 +200 OK",
        "HTTP/1.1 2_00 OK",
        "HTTP/1.1 \u{ff12}00 OK",
        "HTTP/1.1\u{a0}200 OK",
        "HTTP/2.0 200 OK",
        "HTTP/1.9 200 OK",
        "HTTPS/1.1 200 OK",
        "HTTP/1.1 204 No Content",
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/",
        "HTTP/1.1 401 Unauthorized",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK",
        "HTTP/1.1 99 Low",
        "garbage",
    ]);
    let mut head: Vec<u8> = status
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect();
    head.extend_from_slice(b"\r\n");
    let mut framing = Vec::new();
    let mut payload = body.clone();
    match rng.below(14) {
        0 => framing.push("Transfer-Encoding: chunked".to_string()),
        1 => framing.push("Transfer-Encoding: Chunked ".to_string()),
        2 => framing.push("transfer-encoding:chunked".to_string()),
        3 => framing.push(format!("Content-Length: {}", body.len() + 5)),
        4 => framing.push(format!("Content-Length: {}", body.len().saturating_sub(3))),
        5 => framing.push(format!("Content-Length:  +{} ", body.len())),
        6 => framing.push(format!("Content-Length: {}\r\n 0", body.len())),
        7 => framing.push("Content-Length: -4".to_string()),
        8 => framing.push(format!("Content-Length: {}\rX-Split: y", body.len())),
        9 => {}
        _ => framing.push(format!("Content-Length: {}", body.len())),
    }
    if framing
        .first()
        .is_some_and(|line| line.to_ascii_lowercase().contains("chunked"))
    {
        payload = chunked(rng, &body);
    }
    let mut lines: Vec<String> = Vec::new();
    match rng.below(12) {
        0 => lines.extend((0..99).map(|index| format!("X-Pad-{index}: v"))),
        1 => lines.extend((0..100).map(|index| format!("X-Pad-{index}: v"))),
        2 => lines.push("Bad Header: v".to_string()),
        3 => lines.push(":no-name".to_string()),
        4 => lines.push(" leading continuation".to_string()),
        5 => lines.push("From someone".to_string()),
        _ => {}
    }
    if rng.below(2) == 0 {
        lines.extend(framing);
    } else {
        let mut both = framing;
        both.extend(lines);
        lines = both;
    }
    if rng.below(12) == 0 {
        lines.push("From trailing".to_string());
    }
    for line in lines {
        head.extend_from_slice(line.as_bytes());
        head.extend_from_slice(if rng.below(15) == 0 { b"\n" } else { b"\r\n" });
    }
    head.extend_from_slice(b"\r\n");
    head.extend_from_slice(&payload);
    match rng.below(40) {
        0 => Vec::new(),
        1 => head[..head.len() / 2].to_vec(),
        _ => head,
    }
}

// agiw-suite, agiw/windows_worker.py: def load_token(path) inputs
fn token_file(rng: &mut XorShift64Star, directory: &Path, index: usize) -> String {
    let path = directory.join(format!("token-{index}"));
    let core = "t0k3n-abcdefghijklmnopqrstuvwxyz-0123456789";
    if rng.below(3) != 0 {
        std::fs::write(&path, core).expect("token");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        return path.to_str().expect("UTF-8").to_string();
    }
    let content: Vec<u8> = match rng.below(14) {
        0 => b"short".to_vec(),
        1 => vec![b'a'; 4097],
        2 => format!("\x0b {core}\n\x0c").into_bytes(),
        3 => format!("{core}\n tail").into_bytes(),
        4 => format!("{core}\nnext").into_bytes(),
        5 => [core.as_bytes(), b"\xff\xfe"].concat(),
        6 => format!("{core}\u{e9}").into_bytes(),
        7 => format!("{core}\u{263a}").into_bytes(),
        8 => format!("{core}\r").into_bytes(),
        9 => format!("{core}{}", soup(rng, 6)).into_bytes(),
        _ => core.as_bytes().to_vec(),
    };
    match rng.below(16) {
        0 => {
            return directory
                .join("missing")
                .to_str()
                .expect("UTF-8")
                .to_string()
        }
        1 => {
            std::fs::create_dir_all(&path).expect("directory");
            return path.to_str().expect("UTF-8").to_string();
        }
        2 => {
            std::fs::write(&path, &content).expect("token");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
            let link = directory.join(format!("link-{index}"));
            std::os::unix::fs::symlink(&path, &link).expect("symlink");
            return link.to_str().expect("UTF-8").to_string();
        }
        3 => {
            std::fs::write(&path, &content).expect("token");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("mode");
        }
        4 => return format!("{}/", path.to_str().expect("UTF-8")),
        _ => {
            std::fs::write(&path, &content).expect("token");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        }
    }
    let text = path.to_str().expect("UTF-8").to_string();
    match rng.below(10) {
        0 => text.replacen('/', "//", 2),
        1 => format!("{text}/"),
        _ => text,
    }
}

// A raw NUL cannot occur in a JSON-encoded path or other field.
const PORT_MARKER: &str = "\0";

// agiw-suite, agiw/fleet_router_client.py: def worker_url(value, allow_lan=False) inputs
fn url(rng: &mut XorShift64Star, port: &str) -> String {
    let choices = [
        format!("\"http://127.0.0.1:{port}\""),
        format!("\"http://127.0.0.1:{port}/\""),
        format!("\"http://127.0.0.1:{port}//\""),
        format!("\"HTTP://127.0.0.1:{port}\""),
        format!("\" \\t http://127.0.0.1:{port}\""),
        format!("\"http://127.0.0.1:0{port}\""),
        format!("\"http://localhost:{port}\""),
        format!("\"http://u@127.0.0.1:{port}\""),
        format!("\"http://@127.0.0.1:{port}\""),
        format!("\"http://:@127.0.0.1:{port}\""),
        format!("\"http://127.0.0.1:{port}?q\""),
        format!("\"http://127.0.0.1:{port}#f\""),
        format!("\"http://127.0.0.1:{port}/x\""),
        format!("\"https://127.0.0.1:{port}\""),
        format!("\"http://127.0.0.1:{port}\\uff0f\""),
        format!("\"http://127.0.0.1\\u2100:{port}\""),
        format!("\"http://[::1]:{port}\""),
        format!("\"http://[v1.x]:{port}\""),
        format!("\"http://[V1.x]:{port}\""),
        format!("\"http://[127.0.0.1]:{port}\""),
        format!("\"http://[::1%]:{port}\""),
        format!("\"http://[::1:{port}\""),
        format!("\"http://127.0.0.1:{port}]\""),
        format!("\"http://127.0.0.1:\\uff11{port}\""),
        "\"http://127.0.0.1:0\"".to_string(),
        "\"http://127.0.0.1:\"".to_string(),
        "\"http://127.0.0.1\"".to_string(),
        "\"http://127.0.0.1:99999\"".to_string(),
        "\"http://127.0.0.1:-1\"".to_string(),
        "\"\"".to_string(),
        "null".to_string(),
        "7".to_string(),
    ];
    let index = if rng.below(3) == 0 {
        rng.below(choices.len())
    } else {
        rng.below(2)
    };
    choices[index].clone()
}

// agiw-suite, agiw/fleet_router_client.py: def load_workers(path) inputs
fn row(
    rng: &mut XorShift64Star,
    directory: &Path,
    index: usize,
    name: &str,
    replies: &mut Vec<Vec<u8>>,
) -> String {
    if rng.below(40) == 0 {
        return "[]".to_string();
    }
    let response = reply(rng, name);
    let mut fields = Vec::new();
    match rng.below(40) {
        0 => {}
        1 => fields.push("\"token_file\":\"\"".to_string()),
        2 => fields.push("\"token_file\":3".to_string()),
        _ => {
            let mut text = String::new();
            json::encode_basestring_ascii(&token_file(rng, directory, index), &mut text);
            fields.push(format!("\"token_file\":{text}"));
        }
    }
    if rng.below(40) != 0 {
        let address = url(rng, PORT_MARKER);
        if address.contains(PORT_MARKER) {
            replies.push(response);
        }
        fields.push(format!("\"url\":{address}"));
    }
    match rng.below(4) {
        0 => fields.push("\"allow_lan\":true".to_string()),
        1 => fields.push("\"allow_lan\":1".to_string()),
        _ => {}
    }
    if rng.below(6) == 0 {
        let value = *rng.choice(&[
            "1",
            "1200",
            "0",
            "1201",
            "1.5",
            "1200.0",
            "true",
            "\"5\"",
            "null",
            "1e400",
            "-0",
            "900",
            "12000000000000000000000000000",
        ]);
        fields.push(format!("\"job_timeout_s\":{value}"));
    }
    if rng.below(6) == 0 {
        let value = *rng.choice(&[
            "\"json-object\"",
            "\"json-schema\"",
            "\"text\"",
            "null",
            "1",
        ]);
        fields.push(format!("\"response_format\":{value}"));
    }
    if rng.below(6) == 0 {
        let value = *rng.choice(&[
            "\"chat\"",
            "\"completion-grammar\"",
            "\"other\"",
            "null",
            "[]",
        ]);
        fields.push(format!("\"request_mode\":{value}"));
    }
    if rng.below(6) == 0 {
        fields.push("\"model\":\"m\",\"max_tokens\":64,\"disable_thinking\":true".to_string());
    }
    format!("{{{}}}", fields.join(","))
}

// agiw-suite, agiw/fleet_router_client.py: def load_workers(path) config files
fn config_file(
    rng: &mut XorShift64Star,
    directory: &Path,
    index: usize,
    bind: &mut dyn FnMut(Vec<u8>) -> u16,
) -> String {
    let path = directory.join(format!("fleet-{index}.json"));
    let mut replies = Vec::new();
    let mut text = match rng.below(60) {
        0 => "[]".to_string(),
        1 => "{\"workers\":{}}".to_string(),
        2 => "{\"workers\":[]}".to_string(),
        3 => "{\"workers\":{\"dual-gpu-pc\":{}},\"x\":NaN}".to_string(),
        4 => "{not json".to_string(),
        _ => {
            let count = 1 + rng.below(3);
            let offset = rng.below(3);
            let mut rows = Vec::new();
            for slot in 0..count {
                let name = if rng.below(12) == 0 {
                    *rng.choice(&NAMES)
                } else {
                    NAMES[(offset + slot) % 3]
                };
                rows.push(format!(
                    "\"{name}\":{}",
                    row(rng, directory, index * 10 + slot, name, &mut replies)
                ));
            }
            let jev = match rng.below(30) {
                0 => "\"jev_preanalysis\":\"off\",",
                1 => "\"jev_preanalysis\":\"maybe\",",
                2 => "\"jev_preanalysis\":null,",
                _ => "",
            };
            format!("{{{jev}\"workers\":{{{}}}}}", rows.join(","))
        }
    };
    let encoding = rng.below(20);
    match rng.below(25) {
        0 => {
            return directory
                .join("absent.json")
                .to_str()
                .expect("UTF-8")
                .to_string()
        }
        1 => return directory.to_str().expect("UTF-8").to_string(),
        _ => {}
    }
    // Preserve the seeded draws, but bind only for URLs in configs we actually write.
    for response in replies {
        text = text.replacen(PORT_MARKER, &bind(response).to_string(), 1);
    }
    let bytes: Vec<u8> = match encoding {
        0 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        1 => [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat(),
        _ => text.into_bytes(),
    };
    std::fs::write(&path, bytes).expect("config");
    path.to_str().expect("UTF-8").to_string()
}

// agiw-suite, rust/agiw-orchestrator-mcp/tests/stdio_parity.rs: fn run(mut command: Command, root: &Path, input: &str) -> Vec<String>
fn machines(mut command: Command, root: &Path, configs: &[String]) -> Value {
    command.args([
        "--stdio",
        "--no-auth",
        "--root",
        root.to_str().expect("UTF-8"),
        "--gh",
        "/nonexistent/gh",
        "--repo",
        "o/r",
    ]);
    for config in configs {
        command.args(["--fleet-config", config]);
    }
    command
        .env_clear()
        .env("PATH", std::env::var("PATH").expect("PATH"))
        .env("HOME", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().expect("spawn server");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}\n";
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(request.as_bytes())
        .expect("request");
    let output = child.wait_with_output().expect("server output");
    assert!(
        output.status.success(),
        "server exited with {:?}",
        output.status
    );
    let line = String::from_utf8(output.stdout).expect("UTF-8");
    let Parsed::Value(response) = json::loads(line.trim_end(), LOADS) else {
        panic!("response is JSON: {line}");
    };
    let content = response
        .get("result")
        .and_then(|result| result.get("content"))
        .expect("tool content");
    let Value::Array(items) = content else {
        panic!("content array: {line}");
    };
    let Some(Value::String(text)) = items[0].get("text") else {
        panic!("text content: {line}");
    };
    let Parsed::Value(status) = json::loads(text, LOADS) else {
        panic!("status is JSON: {text}");
    };
    status
        .get("machines")
        .cloned()
        .unwrap_or_else(|| panic!("machines present: {text}"))
}

#[test]
fn rust_machines_match_python_machines() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xF1EE_0001, |s| s.parse().expect("seed"));
    let rounds = std::env::var("AGIW_FUZZ_CASES").map_or(20, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut reachable = 0usize;
    let mut errors = 0usize;
    for round in 0..rounds {
        let directory = scratch(&format!("configs-{round}"));
        let python_root = scratch(&format!("python-{round}"));
        let rust_root = scratch(&format!("rust-{round}"));
        let mut python = Command::new("python3");
        python.args(["-I", "-B", "-c", "import sys; sys.path.insert(0, sys.argv.pop(1)); from agiw.orchestrator_mcp import main; raise SystemExit(main())", repository_root().to_str().expect("UTF-8")]);
        let (expected, actual) = with_workers(|bind| {
            let configs: Vec<String> = (0..40)
                .map(|index| config_file(&mut rng, &directory, index, bind))
                .collect();
            let expected = machines(python, &python_root, &configs);
            let actual = machines(
                Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator")),
                &rust_root,
                &configs,
            );
            (expected, actual)
        });
        let Value::Array(expected_items) = &expected else {
            panic!("machines array");
        };
        let Value::Array(actual_items) = &actual else {
            panic!("machines array");
        };
        assert_eq!(
            expected_items.len(),
            actual_items.len(),
            "round {round} seed {seed}: entry counts differ"
        );
        let mut differences = Vec::new();
        for (index, (left, right)) in expected_items.iter().zip(actual_items).enumerate() {
            if left != right {
                differences.push(format!(
                    "#{index}\n  python {}\n  rust   {}",
                    json::dumps(left, json::DUMPS_COMPACT),
                    json::dumps(right, json::DUMPS_COMPACT)
                ));
            }
            if left.get("reachable") == Some(&Value::Bool(true)) {
                reachable += 1;
            }
            if left.get("error").is_some() {
                errors += 1;
            }
        }
        assert!(
            differences.is_empty(),
            "round {round} seed {seed}: {} differ\n{}",
            differences.len(),
            differences.join("\n")
        );
        drop(std::fs::remove_dir_all(directory));
        drop(std::fs::remove_dir_all(python_root));
        drop(std::fs::remove_dir_all(rust_root));
    }
    assert!(
        reachable > 0 && errors > 0,
        "corpus must reach both reachable workers ({reachable}) and config errors ({errors})"
    );
}
