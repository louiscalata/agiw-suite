mod python_version;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "parity-token-0123456789";

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port()
}

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    // Rust std, process.rs: pub fn kill(&mut self) -> io::Result<()>
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

fn start(mut command: Command, scratch: &PathBuf) -> Server {
    let port = free_port();
    let token_file = scratch.join("token");
    std::fs::write(&token_file, format!("{TOKEN}\n")).expect("token");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    command
        .args([
            "--port",
            &port.to_string(),
            "--token-file",
            token_file.to_str().expect("UTF-8"),
        ])
        .args([
            "--root",
            scratch.join("root").to_str().expect("UTF-8"),
            "--gh",
            "/nonexistent/gh",
            "--repo",
            "o/r",
        ])
        .env_clear()
        .env("PATH", std::env::var("PATH").expect("PATH"))
        .env("HOME", scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().expect("spawn server");
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not listen");
        std::thread::sleep(Duration::from_millis(20));
    }
    Server { child, port }
}

fn exchange(port: u16, raw: &[u8]) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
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
fn rust_http_matches_python_http() {
    python_version::require_python();
    let scratch = std::env::temp_dir().join(format!("agiw-http-parity-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&scratch));
    let python_scratch = scratch.join("python");
    let rust_scratch = scratch.join("rust");
    std::fs::create_dir_all(&python_scratch).expect("scratch");
    std::fs::create_dir_all(&rust_scratch).expect("scratch");
    let mut python_command = Command::new("python3");
    let bootstrap = "import sys; sys.path.insert(0, sys.argv.pop(1)); from agiw.orchestrator_mcp import main; raise SystemExit(main())";
    python_command.args([
        "-I",
        "-B",
        "-c",
        bootstrap,
        repository_root().to_str().expect("UTF-8"),
    ]);
    let python = start(python_command, &python_scratch);
    let rust = start(
        Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator")),
        &rust_scratch,
    );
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
        let (p_status, p_type, p_body) = exchange(python.port, raw);
        let (r_status, _, r_body) = exchange(rust.port, raw);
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
fn rust_token_file_refusals_match_python() {
    python_version::require_python();
    let scratch = std::env::temp_dir().join(format!("agiw-token-parity-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&scratch));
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
    let bootstrap = "import sys; sys.path.insert(0, sys.argv.pop(1)); from agiw.orchestrator_mcp import main; raise SystemExit(main())";
    for path in &paths {
        let mut answers = Vec::new();
        for python in [true, false] {
            let mut command = if python {
                let mut command = Command::new("python3");
                command.args([
                    "-I",
                    "-B",
                    "-c",
                    bootstrap,
                    repository_root().to_str().expect("UTF-8"),
                ]);
                command
            } else {
                Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
            };
            let output = command
                .args(["--port", "1", "--token-file", path.to_str().expect("UTF-8")])
                .env_clear()
                .env("PATH", std::env::var("PATH").expect("PATH"))
                .env("HOME", &scratch)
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
fn rust_sigint_exit_matches_python() {
    python_version::require_python();
    let scratch = std::env::temp_dir().join(format!("agiw-sigint-parity-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&scratch));
    let python_scratch = scratch.join("python");
    let rust_scratch = scratch.join("rust");
    std::fs::create_dir_all(&python_scratch).expect("scratch");
    std::fs::create_dir_all(&rust_scratch).expect("scratch");
    let mut python_command = Command::new("python3");
    let bootstrap = "import sys; sys.path.insert(0, sys.argv.pop(1)); from agiw.orchestrator_mcp import main; raise SystemExit(main())";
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
        start(
            Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator")),
            &rust_scratch,
        ),
    ] {
        let (status, _, _) = exchange(server.port, b"GET /healthz HTTP/1.1\r\n\r\n");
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
