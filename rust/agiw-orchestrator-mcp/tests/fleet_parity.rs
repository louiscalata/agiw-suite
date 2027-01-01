mod checkout_bin;
mod fixture_dir;
mod fuzz_support;
mod oracle_batch;
mod program_file;
mod python_version;

use agiw_orchestrator_mcp::fleet::{self, worker_url};
use agiw_orchestrator_mcp::json::{self, Parsed, Value, LOADS};
use agiw_orchestrator_mcp::machine_links::RESERVED_PORTS;
use fixture_dir::FixtureDir;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

const NAMES: [&str; 5] = [
    "m5-macbook-pro",
    "dual-gpu-pc",
    "monterey-mac-pro",
    "other-box",
    "",
];

// agiw/orchestrator_mcp.py: def main(argv=None)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
fn scratch(name: &str) -> FixtureDir {
    FixtureDir::new(&format!("agiw-fleet-{name}-"))
}

type Workers = Vec<(TcpListener, Vec<u8>)>;

// CPython 3.13, Lib/socketserver.py: def serve_forever(self, poll_interval=0.5)
fn serve(workers: &Workers, stop: Receiver<()>) {
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(Duration::from_millis(1)) {
        for (listener, reply) in workers {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    continue
                }
                Err(e) => panic!("accept: {e}"),
            };
            stream.set_nonblocking(false).expect("blocking stream");
            let timeout = Some(Duration::from_secs(5));
            stream.set_read_timeout(timeout).expect("read timeout");
            stream.set_write_timeout(timeout).expect("write timeout");
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => request.extend_from_slice(&chunk[..count]),
                }
            }
            drop(stream.write_all(reply));
            drop(stream.shutdown(std::net::Shutdown::Both));
        }
    }
}

// agiw/fleet_router_client.py: def probe(self)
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

// CPython 3.13, Lib/http/client.py: def _read_chunked(self, amt=None)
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

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn reply(rng: &mut XorShift64Star, name: &str, port: u16) -> Vec<u8> {
    let body = ready_body(rng, name);
    if rng.below(2) == 0 {
        return [
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(),
            &body,
        ]
        .concat();
    }
    let redirect = format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/");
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
        &redirect,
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
    if rng.below(40) == 0 {
        return match rng.below(5) {
            0 => "keychain:".to_string(),
            1 => "keychain:a b".to_string(),
            2 => "keychain:a/b".to_string(),
            3 => format!("keychain:{}", "a".repeat(129)),
            _ => "keychain:service\n".to_string(),
        };
    }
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

// agiw-suite, agiw/fleet_router_client.py: def worker_url(value, allow_lan=False) inputs
fn urls(port: u16) -> [String; 32] {
    [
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
    ]
}

// agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
fn url(rng: &mut XorShift64Star, port: u16) -> String {
    let choices = urls(port);
    let index = if rng.below(3) == 0 {
        rng.below(choices.len())
    } else {
        rng.below(2)
    };
    choices[index].clone()
}

// agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
fn fixture_url(raw: &str, port: u16) -> bool {
    let Parsed::Value(value) = json::loads(raw, LOADS) else {
        panic!("invalid fixture URL field");
    };
    let expected = format!("http://127.0.0.1:{port}");
    let allow_lan =
        value == Value::string(&expected) || value == Value::string(format!("{expected}/"));
    if let Ok(destination) = worker_url(Some(&value), allow_lan) {
        assert_eq!(destination, expected, "unowned fleet destination");
    }
    allow_lan
}

#[test]
// agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
fn live_urls_only_admit_the_bound_ipv4_endpoint() {
    let port = 49152;
    for raw in urls(port) {
        let allow_lan = fixture_url(&raw, port);
        let Parsed::Value(value) = json::loads(&raw, LOADS) else {
            panic!("fixture URL");
        };
        for lan in [false, allow_lan] {
            if let Ok(destination) = worker_url(Some(&value), lan) {
                assert_eq!(destination, "http://127.0.0.1:49152");
            }
        }
    }
    for host in ["localhost", "[::1]", "[v1.x]", "[V1.x]", "example.invalid"] {
        let raw = format!("\"http://{host}:{port}\"");
        assert!(!fixture_url(&raw, port));
    }
}

// agiw-suite, agiw/fleet_router_client.py: def load_workers(path) inputs
fn row(
    rng: &mut XorShift64Star,
    directory: &Path,
    index: usize,
    name: &str,
    workers: &mut Workers,
) -> String {
    if rng.below(40) == 0 {
        return "[]".to_string();
    }
    let listener = (0..64)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("bind"))
        .find(|listener| {
            let port = listener.local_addr().expect("address").port();
            !RESERVED_PORTS.contains(&port) && !matches!(port, 38400 | 38511)
        })
        .expect("unrestricted fleet fixture port");
    let port = listener.local_addr().expect("address").port();
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let response = reply(rng, name, port);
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
    let mut allow_lan = false;
    if rng.below(40) != 0 {
        let url = url(rng, port);
        allow_lan = fixture_url(&url, port);
        fields.push(format!("\"url\":{url}"));
    }
    workers.push((listener, response));
    match rng.below(4) {
        0 if allow_lan => fields.push("\"allow_lan\":true".to_string()),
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
    workers: &mut Workers,
) -> String {
    let path = directory.join(format!("fleet-{index}.json"));
    let text = match rng.below(60) {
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
                    row(rng, directory, index * 10 + slot, name, workers)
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
    let bytes: Vec<u8> = match rng.below(20) {
        0 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        1 => [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat(),
        _ => text.into_bytes(),
    };
    match rng.below(25) {
        0 => {
            return directory
                .join("absent.json")
                .to_str()
                .expect("UTF-8")
                .to_string()
        }
        1 => return directory.to_str().expect("UTF-8").to_string(),
        _ => std::fs::write(&path, bytes).expect("config"),
    }
    path.to_str().expect("UTF-8").to_string()
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn machines(mut command: Command, root: &Path, configs: &[String]) -> Value {
    command.args([
        "--stdio",
        "--no-auth",
        "--root",
        root.to_str().expect("UTF-8"),
        "--repo",
        "o/r",
    ]);
    command
        .arg("--gh")
        .arg(root.join("absent-gh"))
        .arg("--free-pool-call")
        .arg(root.join("absent-caller"));
    for config in configs {
        command.args(["--fleet-config", config]);
    }
    command
        .env_clear()
        .env("PATH", root)
        .env("HOME", root)
        .env("TMPDIR", root);
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}\n";
    let line = oracle_batch::run(&mut command, request);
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
    let text = text.as_str().expect("ASCII tool JSON");
    let Parsed::Value(status) = json::loads(text, LOADS) else {
        panic!("status is JSON: {text}");
    };
    status
        .get("machines")
        .cloned()
        .unwrap_or_else(|| panic!("machines present: {text}"))
}

#[test]
// agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
fn lan_worker_urls_match_without_connecting() {
    python_version::require_python();
    let home = scratch("urls");
    let mut python = Command::new(python_version::python());
    python
        .args(["-I", "-B", "-c", include_str!("fleet_url.pyfragment")])
        .arg(repository_root())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", &home.0)
        .env("TMPDIR", &home.0);
    let input = "http://localhost:49152\nhttp://[::1]:49152/\n";
    let expected = oracle_batch::run(&mut python, input);
    let mut actual = json::PyStr::new();
    for url in input.lines() {
        let normalized = worker_url(Some(&Value::string(url)), true).expect("valid worker URL");
        actual.append(&normalized);
        actual.push('\n');
    }
    assert_eq!(actual, expected);
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn python_server(ports: &str) -> Command {
    let mut python = Command::new(oracle_batch::python());
    python
        .args(["-I", "-B", "-c", include_str!("fleet_probe.pyfragment")])
        .arg(repository_root())
        .arg(ports);
    python
}

#[test]
// agiw/orchestrator_mcp.py: def _machines(self)
fn worker_defaults_without_socket_match_python() {
    python_version::require_python();
    let directory = scratch("defaults");
    let fixture = directory.0.join("fixture");
    std::fs::write(&fixture, [0xff; 32]).expect("invalid UTF-8 stops the probe before connect");
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let worker = Value::object(vec![
        ("token_file", Value::string("fixture")),
        ("url", Value::string("http://127.0.0.1:49152")),
    ]);
    let config = Value::object(vec![("workers", Value::object(vec![(NAMES[1], worker)]))]);
    std::fs::write(
        directory.0.join("workers.json"),
        json::dumps(&config, json::DUMPS_COMPACT),
    )
    .expect("config");
    let configs = ["workers.json".to_string()];
    let mut python = python_server("");
    python.current_dir(&directory.0);
    let binary = checkout_bin::binary("agiw-orchestrator");
    let mut rust = Command::new(binary.path());
    rust.current_dir(&directory.0);
    let expected = machines(python, &scratch("python").0, &configs);
    let Value::Array(rows) = &expected else {
        panic!("machines array");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("worker"), Some(&Value::string(NAMES[1])));
    assert_eq!(machines(rust, &scratch("rust").0, &configs), expected);
}

// agiw/orchestrator_mcp.py: def _machines(self)
fn copied_server(root: &Path) -> std::io::Result<PathBuf> {
    let bin = root.join("Contents/MacOS");
    fs::create_dir_all(&bin)?;
    let executable = bin.join("agiw-orchestrator");
    program_file::copy_program(env!("CARGO_BIN_EXE_agiw-orchestrator"), &executable)?;
    Ok(executable)
}

// agiw/fleet_router_client.py: def load_workers(path)
fn isolated_machines(executable: &Path, name: &str, mut settings: Value) -> std::io::Result<Value> {
    let cwd = scratch("cwd");
    let invalid_utf8 = cwd.0.join("invalid-utf8");
    fs::write(&invalid_utf8, [0xff; fleet::TOKEN_MINIMUM])?;
    fs::set_permissions(&invalid_utf8, fs::Permissions::from_mode(0o600))?;
    settings.set("token_file", Value::string("invalid-utf8"));
    settings.set("url", Value::string("http://127.0.0.1:49152"));
    let config = Value::object(vec![("workers", Value::object(vec![(name, settings)]))]);
    fs::write(
        cwd.0.join("fleet.json"),
        json::dumps(&config, json::DUMPS_COMPACT),
    )?;
    let mut server = Command::new(executable);
    server.current_dir(&cwd.0);
    Ok(machines(server, &scratch("home").0, &["fleet.json".into()]))
}

// agiw/orchestrator_mcp.py: def _machines(self)
fn config_error(code: &str) -> Value {
    Value::Array(vec![Value::object(vec![
        ("config", Value::string("fleet.json")),
        ("error", Value::string(code)),
    ])])
}

#[test]
// agiw-orchestrator-mcp f2f1a65, src/fleet.rs: pub fn lane_defaults(name: &str)
fn detached_server_matches_compiled_lanes() -> std::io::Result<()> {
    let root = scratch("detached");
    let executable = copied_server(&root.0)?;
    let config =
        json::loads_with_message(include_str!("../../../preview-pilot/fleet-workers.json"))
            .map_err(std::io::Error::other)?;
    let lanes = config
        .get("lanes")
        .ok_or_else(|| std::io::Error::other("missing lanes"))?;
    for name in fleet::WORKERS {
        let empty = Value::Object(Vec::new());
        let settings = lanes.get(name).unwrap_or(&empty);
        let expected = isolated_machines(&executable, name, settings.clone())?;
        assert_eq!(
            expected,
            Value::Array(vec![Value::object(vec![
                ("worker", Value::string(name)),
                ("reachable", Value::Bool(false)),
                ("model_ready", Value::Null),
                ("busy", Value::Null),
            ])])
        );
        assert_eq!(isolated_machines(&executable, name, empty)?, expected);
    }
    Ok(())
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn copied_server_obeys_changed_checkout_defaults() -> std::io::Result<()> {
    let root = scratch("changed");
    let executable = copied_server(&root.0)?;
    fs::write(
        root.0.join("Contents/pyproject.toml"),
        "[project]\nname = 'agiw'\n",
    )?;
    fs::write(root.0.join("pyproject.toml"), "[project]\nname = 'agiw'\n")?;
    fs::write(root.0.join("bundle_nisi.py"), [])?;
    fs::create_dir(root.0.join("preview-pilot"))?;
    let name = "monterey-mac-pro";
    for key in ["job_timeout_s", "response_format", "request_mode"] {
        let lane = Value::object(vec![(key, Value::string("invalid"))]);
        let config = Value::object(vec![("lanes", Value::object(vec![(name, lane)]))]);
        fs::write(
            root.0.join(fleet::ROUTER_CONFIG),
            json::dumps(&config, json::DUMPS_COMPACT),
        )?;
        assert_eq!(
            isolated_machines(&executable, name, Value::Object(Vec::new()))?,
            config_error(fleet::REFUSED),
            "{key}"
        );
    }
    Ok(())
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn broken_checkout_never_uses_bundled_lanes() -> std::io::Result<()> {
    let root = scratch("broken");
    let executable = copied_server(&root.0)?;
    let status = || isolated_machines(&executable, "monterey-mac-pro", Value::Object(Vec::new()));
    let manifest = root.0.join("pyproject.toml");
    fs::write(&manifest, "[project]\nname = 'agiw'\n")?;
    assert_eq!(status()?, config_error("FILENOTFOUNDERROR"));
    fs::write(root.0.join("bundle_nisi.py"), [])?;
    fs::create_dir(root.0.join("preview-pilot"))?;
    assert_eq!(status()?, config_error("FILENOTFOUNDERROR"));
    fs::write(root.0.join(fleet::ROUTER_CONFIG), "{")?;
    assert_eq!(status()?, config_error("JSONDECODEERROR"));
    fs::write(&manifest, "[project")?;
    assert_eq!(status()?, config_error("VALUEERROR"));
    fs::remove_file(&manifest)?;
    assert_eq!(status()?, config_error("FILENOTFOUNDERROR"));
    let module = root.0.join("bundle_nisi.py");
    fs::remove_file(&module)?;
    std::os::unix::fs::symlink("absent", module)?;
    assert_eq!(status()?, config_error("FILENOTFOUNDERROR"));
    Ok(())
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_machines_match_python_machines() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xF1EE_0001, |s| s.parse().expect("seed"));
    let rounds = std::env::var("AGIW_FUZZ_CASES").map_or(20, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut reachable = 0usize;
    let mut errors = 0usize;
    let binary = checkout_bin::binary("agiw-orchestrator");
    for round in 0..rounds {
        let directory = scratch(&format!("configs-{round}"));
        let mut workers = Vec::new();
        let configs: Vec<String> = (0..40)
            .map(|index| config_file(&mut rng, &directory.0, index, &mut workers))
            .collect();
        let python_root = scratch(&format!("python-{round}"));
        let rust_root = scratch(&format!("rust-{round}"));
        let ports = workers
            .iter()
            .map(|(listener, _)| {
                listener
                    .local_addr()
                    .expect("fixture endpoint")
                    .port()
                    .to_string()
            })
            .collect::<Vec<_>>();
        let python = python_server(&ports.join(","));
        let (expected, actual) = std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel();
            scope.spawn(|| serve(&workers, stopped));
            let expected = machines(python, &python_root.0, &configs);
            let actual = machines(Command::new(binary.path()), &rust_root.0, &configs);
            drop(stop);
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
    }
    assert!(
        reachable > 0 && errors > 0,
        "corpus must reach both reachable workers ({reachable}) and config errors ({errors})"
    );
}

#[test]
// agiw/fleet_router_client.py: def load_workers(path)
fn worker_paths_and_ports() {
    use agiw_orchestrator_mcp::fleet;
    let directory = scratch("worker-path");
    let input = directory.0.join("config.json");
    let mut missing =
        agiw_orchestrator_mcp::python_str::fsdecode(directory.0.join("missing-").as_os_str());
    missing.push_codepoint(0xdcff);
    let worker = Value::object(vec![("token_file", Value::string(missing))]);
    let contents = Value::object(vec![(
        "workers",
        Value::object(vec![("dual-gpu-pc", worker)]),
    )]);
    std::fs::write(&input, json::dumps(&contents, json::DUMPS_COMPACT)).unwrap();
    let root = repository_root();
    let mut urls = json::loads_with_message(r#"["http://127.0.0.1:1\ud800","http://[::1]:99","http://localhost:99","http://x\udcff:99/"]"#).unwrap();
    if let Value::Array(cases) = &mut urls {
        for zeros in [4299, 4300] {
            cases.push(Value::string(format!(
                "http://127.0.0.1:{}1",
                "0".repeat(zeros)
            )));
        }
    }
    let mut command = Command::new(oracle_batch::python());
    command
        .env_clear()
        .env("HOME", &directory.0)
        .env("TMPDIR", &directory.0)
        .current_dir(&directory.0)
        .args(["-I", "-B", "-c", include_str!("fleet_paths.pyfragment")])
        .arg(&root);
    let oracle = oracle_batch::run(&mut command, &json::dumps(&urls, json::DUMPS_COMPACT));
    let Value::Array(urls) = &urls else {
        unreachable!()
    };
    let config = input.to_str().unwrap();
    let mut cases: Vec<_> = [config, "", &format!("{config}/"), &format!("{config}/.")]
        .into_iter()
        .map(|path| Value::string(fleet::load_workers(&root, path).unwrap_err()))
        .collect();
    for url in urls {
        cases.push(fleet::worker_url(Some(url), true).map_or_else(Value::string, Value::string));
    }
    assert_eq!(
        Value::Array(cases),
        json::loads_with_message(&oracle).unwrap()
    );
}

#[test]
// agiw/fleet_router_client.py: def probe(self)
fn worker_reset_after_accept_matches_python() {
    python_version::require_python();
    let directory = scratch("reset");
    let mut excluded = RESERVED_PORTS.to_vec();
    excluded.extend([38400, 38511]);
    let attempts = 256;
    let mut process = oracle_batch::child::Process::spawn(
        Command::new(oracle_batch::python())
            .args(["-I", "-B", "-c", include_str!("fleet_reset.pyfragment")])
            .arg(
                excluded
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .arg((2 * attempts).to_string())
            .env_clear()
            .env("HOME", &directory.0)
            .env("TMPDIR", &directory.0)
            .current_dir(&directory.0),
    );
    let mut stdout = BufReader::new(process.child.0.stdout.take().expect("oracle stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("fixture port");
    assert!(line.ends_with('\n'));
    let port = line.trim().parse::<u16>().expect("fixture port");
    assert!(port > 0 && !excluded.contains(&port));
    let path = directory.0.join("fixture");
    std::fs::write(&path, [b'x'; 32]).expect("fixture");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let worker = Value::object(vec![
        ("token_file", Value::string("fixture")),
        ("url", Value::string(format!("http://127.0.0.1:{port}"))),
    ]);
    let config = Value::object(vec![("workers", Value::object(vec![(NAMES[1], worker)]))]);
    std::fs::write(
        directory.0.join("workers.json"),
        json::dumps(&config, json::DUMPS_COMPACT),
    )
    .expect("config");
    let configs = vec!["workers.json".to_string(); attempts];
    let mut python = python_server(&port.to_string());
    python.current_dir(&directory.0);
    let binary = checkout_bin::binary("agiw-orchestrator");
    let mut rust = Command::new(binary.path());
    rust.current_dir(&directory.0);
    let expected = machines(python, &scratch("python").0, &configs);
    let actual = machines(rust, &scratch("rust").0, &configs);
    assert_eq!(actual, expected);
    let row = Value::object(vec![
        ("worker", Value::string(NAMES[1])),
        ("reachable", Value::Bool(false)),
        ("model_ready", Value::Null),
        ("busy", Value::Null),
    ]);
    assert_eq!(actual, Value::Array(vec![row; attempts]));
    line.clear();
    stdout.read_line(&mut line).expect("done line");
    assert_eq!(line, "done\n");
    drop(process.child.0.stdin.take());
    let mut extra = String::new();
    stdout.read_to_string(&mut extra).expect("remaining stdout");
    assert_eq!(extra, "");
    process.check();
}

#[test]
// agiw/fleet_router_client.py: def probe(self)
fn worker_without_host_uses_localhost() {
    python_version::require_python();
    let directory = scratch("no-host");
    let fixture = directory.0.join("fixture");
    std::fs::write(&fixture, [b'x'; 32]).expect("fixture");
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let (listener_v4, listener_v6, port) = loop {
        let v4 = TcpListener::bind(("127.0.0.1", 0)).expect("v4");
        let port = v4.local_addr().unwrap().port();
        if RESERVED_PORTS.contains(&port) || port == 38400 || port == 38511 {
            continue;
        }
        let v6 = match TcpListener::bind(("::1", port)) {
            Ok(v6) => v6,
            Err(_) => continue,
        };
        break (v4, v6, port);
    };
    listener_v4.set_nonblocking(true).unwrap();
    listener_v6.set_nonblocking(true).unwrap();
    let body = format!(
        r#"{{"worker_id":"{}","model_ready":true,"busy":false}}"#,
        NAMES[1]
    );
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let workers = vec![(listener_v4, reply.clone()), (listener_v6, reply)];
    let config = Value::object(vec![(
        "workers",
        Value::object(vec![(
            NAMES[1],
            Value::object(vec![
                ("allow_lan", Value::Bool(true)),
                ("token_file", Value::string("fixture")),
                ("url", Value::string(format!("http://:{port}"))),
            ]),
        )]),
    )]);
    std::fs::write(
        directory.0.join("workers.json"),
        json::dumps(&config, json::DUMPS_COMPACT),
    )
    .unwrap();
    let configs = ["workers.json".to_string()];
    let (python, rust) = std::thread::scope(|scope| {
        let (stop_tx, stop_rx) = mpsc::channel();
        let serve = scope.spawn(|| serve(&workers, stop_rx));
        let mut python = python_server(&format!("*{port}"));
        python.current_dir(&directory.0);
        let python = machines(python, &scratch("python").0, &configs);
        let binary = checkout_bin::binary("agiw-orchestrator");
        let mut rust = Command::new(binary.path());
        rust.current_dir(&directory.0);
        let rust = machines(rust, &scratch("rust").0, &configs);
        drop(stop_tx);
        serve.join().unwrap();
        (python, rust)
    });
    assert_eq!(rust, python);
    let Value::Array(rows) = &python else {
        panic!("rows")
    };
    assert_eq!(
        rows,
        &vec![Value::object(vec![
            ("worker", Value::string(NAMES[1])),
            ("reachable", Value::Bool(cfg!(target_os = "macos"))),
            (
                "model_ready",
                if cfg!(target_os = "macos") {
                    Value::Bool(true)
                } else {
                    Value::Null
                }
            ),
            (
                "busy",
                if cfg!(target_os = "macos") {
                    Value::Bool(false)
                } else {
                    Value::Null
                }
            ),
        ])]
    );
}

#[test]
fn readiness_deadline_includes_send_and_read() {
    use agiw_orchestrator_mcp::http_client::get_with;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    let fetch = |delay| {
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
        get_with(Duration::from_millis(100), 32, |_| {
            std::thread::sleep(delay);
            Ok(OwnedFd::from(client).into())
        })
    };
    assert_eq!(fetch(Duration::ZERO).unwrap().body, b"{}");
    assert!(fetch(Duration::from_millis(120)).is_none());
}
