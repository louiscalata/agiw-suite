mod python_version;
use agiw_orchestrator_mcp::local_callers::endpoint;
use agiw_orchestrator_mcp::process::{run_os, Output};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "parity-token-0123456789";

// agiw/orchestrator_mcp.py: def main(argv=None)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_server() -> Command {
    Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    // agiw/orchestrator_mcp.py: def main(argv=None)
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    // agiw/orchestrator_mcp.py: def main(argv=None)
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn server_args(scratch: &Path) -> [std::ffi::OsString; 12] {
    [
        "--port".into(),
        "0".into(),
        "--token-file".into(),
        scratch.join("token").into_os_string(),
        "--root".into(),
        scratch.join("root").into_os_string(),
        "--gh".into(),
        scratch.join("absent").into_os_string(),
        "--repo".into(),
        "o/r".into(),
        "--free-pool-call".into(),
        scratch.join("absent").into_os_string(),
    ]
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn rust_port(child: &mut Child, scratch: &Path) -> u16 {
    let pid = child.id().to_string();
    let argv = [
        "/usr/sbin/lsof".into(),
        "-nP".into(),
        "-a".into(),
        "-p".into(),
        pid.clone().into(),
        "-i4TCP".into(),
        "-sTCP:LISTEN".into(),
        "-Fpn".into(),
    ];
    let env = [
        ("HOME".into(), scratch.into()),
        ("TMPDIR".into(), scratch.into()),
    ];
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.try_wait().unwrap().is_none(),
            "server exited during startup"
        );
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "server startup timed out");
        match run_os(&argv, Some(scratch), &env, remaining) {
            Output::Exited {
                code: Some(0),
                stdout,
                ..
            } => {
                let mut lines = stdout.lines();
                assert_eq!(
                    lines.next().and_then(|line| line.strip_prefix('p')),
                    Some(pid.as_str())
                );
                let (host, port) = lines
                    .find_map(|line| endpoint(line.strip_prefix('n')?))
                    .expect("child listener");
                assert_eq!(host, "127.0.0.1");
                return port;
            }
            Output::Exited {
                code: Some(1),
                stdout,
                stderr,
            } if stdout.is_empty() && stderr.is_empty() => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => panic!("lsof failed for server {pid}: {other:?}"),
        }
    }
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn python_port(ready: std::process::ChildStderr) -> u16 {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(ready);
        let mut line = String::new();
        let result = reader.read_line(&mut line).map(|_| line);
        drop(sender.send(result));
        drop(std::io::copy(&mut reader, &mut std::io::sink()));
    });
    let reply = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("server startup timed out")
        .expect("startup pipe");
    reply
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("server did not bind: {reply}"))
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn start(mut command: Command, scratch: &Path) -> Server {
    let rust = command.get_program() == env!("CARGO_BIN_EXE_agiw-orchestrator");
    let token_file = scratch.join("token");
    std::fs::write(&token_file, format!("{TOKEN}\n")).expect("token");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    command
        .args(server_args(scratch))
        .current_dir(scratch)
        .env_clear()
        .env("PATH", scratch)
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if rust { Stdio::null() } else { Stdio::piped() });
    let mut server = Server {
        child: command.spawn().expect("spawn server"),
        port: 0,
    };
    server.port = if rust {
        rust_port(&mut server.child, scratch)
    } else {
        python_port(server.child.stderr.take().unwrap())
    };
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "server exited during startup"
    );
    assert_ne!(server.port, 0);
    server
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn exchange(server: &mut Server, raw: &[u8]) -> (u16, String, String) {
    assert!(server.child.try_wait().unwrap().is_none(), "server exited");
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(raw).expect("send");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).expect("read");
    let text = String::from_utf8_lossy(&answer).to_string();
    if !text.is_empty() && !text.starts_with("HTTP/") {
        return (0, String::new(), text);
    }
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .map_or(0, |code| code.parse().expect("status code"));
    let content_type = head
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Type: ")
                .or_else(|| line.strip_prefix("content-type: "))
        })
        .unwrap_or("")
        .to_string();
    (status, content_type, body.to_string())
}

// agiw/orchestrator_mcp.py: def do_POST(self)
fn post(body: &[u8], headers: &str) -> Vec<u8> {
    let mut raw = format!(
        "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_http_matches_python_http() {
    python_version::require_python();
    let root = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp("agiw-http-parity-"));
    let scratch = root.0.clone();
    let python_scratch = scratch.join("python");
    let rust_scratch = scratch.join("rust");
    std::fs::create_dir_all(&python_scratch).expect("scratch");
    std::fs::create_dir_all(&rust_scratch).expect("scratch");
    let mut python_command = Command::new(python_version::python());
    let bootstrap = include_str!("http_bound.pyfragment");
    python_command.args([
        "-I",
        "-B",
        "-c",
        bootstrap,
        repository_root().to_str().expect("UTF-8"),
    ]);
    let mut python = start(python_command, &python_scratch);
    let mut rust = start(rust_server(), &rust_scratch);
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let ping = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
    let call = b"{\"jsonrpc\":\"2.0\",\"id\":\"c\",\"method\":\"tools/call\",\"params\":{\"name\":\"task_result\",\"arguments\":{}}}";
    let requests: Vec<Vec<u8>> = vec![
        b"GET /healthz HTTP/1.1\r\n\r\n".to_vec(),
        b"GET //healthz HTTP/1.1\r\n\r\n".to_vec(),
        b"GET /healthz?x=1 HTTP/1.1\r\n\r\n".to_vec(),
        b"GET /mcp HTTP/1.1\r\n\r\n".to_vec(),
        b"DELETE /mcp HTTP/1.1\r\n\r\n".to_vec(),
        b"DELETE /x HTTP/1.1\r\n\r\n".to_vec(),
        b"PUT /mcp HTTP/1.1\r\n\r\n".to_vec(),
        b"GET /healthz HTTP/2.0\r\n\r\n".to_vec(),
        b"GET /healthz HTTP/1\r\n\r\n".to_vec(),
        b"GET\r\n\r\n".to_vec(),
        b"POST /x HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
        post(ping, ""),
        post(ping, "Authorization: Bearer wrong\r\n"),
        post(ping, &format!("Authorization: bearer {TOKEN}\r\n")),
        post(ping, &format!("Authorization: Bearer {TOKEN} \r\n")),
        post(ping, &format!("{auth}Origin: https://evil.example\r\n")),
        post(ping, &format!("{auth}Origin: https://chatgpt.com\r\n")),
        post(
            ping,
            &format!("{auth}Origin: https://chatgpt.com\r\nOrigin: https://evil.example\r\n"),
        ),
        post(ping, &auth),
        post(call, &auth),
        post(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}",
            &auth,
        ),
        post(b"{", &auth),
        post(b"null", &auth),
        post(b"\xff\xfe", &auth),
        post(b"\xef\xbb\xbf{}", &auth),
        format!("POST /mcp HTTP/1.1\r\n{auth}Content-Length: abc\r\n\r\n").into_bytes(),
        format!("POST /mcp HTTP/1.1\r\n{auth}Content-Length: -1\r\n\r\n").into_bytes(),
        format!("POST /mcp HTTP/1.1\r\n{auth}Content-Length: 65537\r\n\r\n").into_bytes(),
        format!("POST /mcp HTTP/1.1\r\n{auth}Content-Length: \u{663}\r\n\r\n").into_bytes(),
        format!("POST /mcp HTTP/1.1\r\n{auth}\r\n").into_bytes(),
        post(
            ping,
            &format!("{auth}Origin: https://chatgpt.com\r\n evil\r\n"),
        ),
        post(ping, &format!("Authorization: Bearer\r\n {TOKEN}\r\n")),
        post(ping, &format!("Bad Header: x\r\n{auth}")),
        post(
            ping,
            &format!("{auth}Origin: https://evil.example\rX: y\r\n"),
        ),
        post(ping, &format!("From me\r\n{auth}")),
        post(ping, &format!("{auth}:no-name\r\n")),
        post(ping, &format!(" folded first\r\n{auth}")),
        post(ping, &format!("{auth}{}", "X-Pad: v\r\n".repeat(96))),
        post(ping, &format!("{auth}{}", "X-Pad: v\r\n".repeat(97))),
        b"GET /healthz extra HTTP/2.0\r\n\r\n".to_vec(),
        b"GET /healthz extra HTTP/1.1\r\n\r\n".to_vec(),
        b"GET\x1c/healthz\x1cHTTP/1.1\r\n\r\n".to_vec(),
        b"GET\xa0/healthz\x85HTTP/1.1\r\n\r\n".to_vec(),
        b"GET /healthz HTTP/\xb2.0\r\n\r\n".to_vec(),
        b"POST /mcp\r\n\r\n".to_vec(),
        b"GET /healthz\r\n".to_vec(),
        b"GET /mcp\r\n".to_vec(),
        b"GET /nothing\r\n".to_vec(),
    ];
    for raw in &requests {
        let (p_status, p_type, p_body) = exchange(&mut python, raw);
        let (r_status, _, r_body) = exchange(&mut rust, raw);
        let shown = String::from_utf8_lossy(raw);
        assert_eq!(p_status, r_status, "status for {shown:?}");
        if !p_type.starts_with("text/html") {
            assert_eq!(p_body, r_body, "body for {shown:?}");
        }
    }
    drop(python);
    drop(rust);
    std::fs::remove_dir_all(scratch).expect("cleanup");
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_token_file_refusals_match_python() {
    python_version::require_python();
    let root = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp(
        "agiw-token-parity-",
    ));
    let scratch = root.0.clone();
    std::fs::create_dir_all(scratch.join("directory")).expect("scratch");
    let cases: [(&[u8], u32); 8] = [
        (b"\xff", 0o600),
        (b"tok\xe2\x82", 0o600),
        (b"t\xc0\xafk", 0o600),
        (b"\xed\xa0\x80", 0o600),
        (b"", 0o600),
        (b" \r\n\t", 0o600),
        (b"token\r\n", 0o644),
        (b"\xff", 0o644),
    ];
    let mut paths: Vec<PathBuf> = vec![scratch.join("missing"), scratch.join("directory")];
    for (index, (bytes, mode)) in cases.iter().enumerate() {
        let path = scratch.join(format!("token-{index}"));
        std::fs::write(&path, bytes).expect("token");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(*mode)).expect("chmod");
        paths.push(path);
    }
    let bootstrap = include_str!("http_bound.pyfragment");
    for path in &paths {
        let mut answers = Vec::new();
        for python in [true, false] {
            let mut command = if python {
                let mut command = Command::new(python_version::python());
                command.args([
                    "-I",
                    "-B",
                    "-c",
                    bootstrap,
                    repository_root().to_str().expect("UTF-8"),
                ]);
                command
            } else {
                rust_server()
            };
            let output = command
                .args(["--port", "1", "--token-file", path.to_str().expect("UTF-8")])
                .env_clear()
                .env("PATH", &scratch)
                .env("HOME", &scratch)
                .env("TMPDIR", &scratch)
                .stdin(Stdio::null())
                .output()
                .expect("run server");
            answers.push((
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).to_string(),
            ));
        }
        assert_eq!(answers[0], answers[1], "{path:?}");
        assert_eq!(answers[0].0, Some(2), "{path:?}");
    }
    std::fs::remove_dir_all(scratch).expect("cleanup");
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_sigint_exit_matches_python() {
    python_version::require_python();
    let root = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp(
        "agiw-sigint-parity-",
    ));
    let scratch = root.0.clone();
    let python_scratch = scratch.join("python");
    let rust_scratch = scratch.join("rust");
    std::fs::create_dir_all(&python_scratch).expect("scratch");
    std::fs::create_dir_all(&rust_scratch).expect("scratch");
    let mut python_command = Command::new(python_version::python());
    let bootstrap = include_str!("http_bound.pyfragment");
    python_command.args([
        "-I",
        "-B",
        "-c",
        bootstrap,
        repository_root().to_str().expect("UTF-8"),
    ]);
    let mut codes = Vec::new();
    for mut server in [
        start(python_command, &python_scratch),
        start(rust_server(), &rust_scratch),
    ] {
        let (status, _, _) = exchange(&mut server, b"GET /healthz HTTP/1.1\r\n\r\n");
        assert_eq!(status, 200);
        let pid = i32::try_from(server.child.id()).expect("pid");
        agiw_posix_sys::kill(pid, agiw_posix_sys::SIGINT).expect("SIGINT");
        let status = server.child.wait().expect("wait");
        use std::os::unix::process::ExitStatusExt;
        codes.push((status.code(), status.signal()));
    }
    assert_eq!(codes[0], codes[1]);
    assert_eq!(codes[0], (Some(0), None));
    std::fs::remove_dir_all(scratch).expect("cleanup");
}
