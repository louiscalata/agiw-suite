mod fixture_dir;
mod python_version;
use agiw_orchestrator_mcp::local_callers::validate_output;
use agiw_orchestrator_mcp::machine_links::RESERVED_PORTS;
use agiw_orchestrator_mcp::process::{run, ChildGuard, Outcome};
use fixture_dir::FixtureDir;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "parity-token-0123456789";

// agiw/orchestrator_mcp.py: def main(argv=None)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

struct Server<'a> {
    child: ChildGuard,
    address: SocketAddr,
    home: &'a Path,
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn server_command(python: bool, scratch: &Path, port: u16, token_file: &Path) -> Command {
    let mut command = if python {
        let mut command = Command::new(python_version::python());
        command
            .args(["-I", "-B", "-c", include_str!("http_listener.pyfragment")])
            .arg(repository_root());
        command
    } else {
        Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
    };
    command
        .arg("--port")
        .arg(port.to_string())
        .arg("--token-file")
        .arg(token_file)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .stdin(Stdio::null());
    command
}

// local_callers.py: def _listeners(output, port)
fn owns_listener(listing: &str, pid: u32, address: SocketAddr) -> bool {
    let mut processes = listing.lines().filter(|line| line.starts_with('p'));
    let mut sockets = listing.lines().filter(|line| line.starts_with('n'));
    validate_output(listing, "LISTEN", address.port()).is_ok()
        && processes.next() == Some(format!("p{pid}").as_str())
        && processes.next().is_none()
        && sockets.next() == Some(format!("n{address}").as_str())
        && sockets.next().is_none()
}

#[test]
// local_callers.py: def _listeners(output, port)
fn listener_requires_a_single_matching_child_and_loopback_endpoint() {
    let address = ([127, 0, 0, 1], 50123).into();
    let owns = |listing| owns_listener(listing, 42, address);
    assert!(owns("p42\ncserver\nf3\nn127.0.0.1:50123\n"));
    assert!(!owns("p420\ncother\nn127.0.0.1:50123\n"));
    assert!(!owns("p42\ncserver\nn127.0.0.1:50124\n"));
    assert!(!owns("p42\ncserver\nn*:50123\n"));
    assert!(!owns("p42\ncserver\nn[::1]:50123\n"));
    assert!(!owns("p42\ncserver\np43\ncother\nn127.0.0.1:50123\n"));
    assert!(!owns("p42\ncserver\nn127.0.0.1:50123"));
}

impl Server<'_> {
    // local_callers.py: def _pids(self, state, port, deadline)
    fn owns_listener(&self) -> bool {
        let pid = self.child.0.id();
        let home = self.home.to_str().expect("fixture path");
        let lsof = if Path::new("/usr/sbin/lsof").is_file() {
            "/usr/sbin/lsof"
        } else {
            "/usr/bin/lsof"
        };
        let result = run(
            &[
                lsof.into(),
                "-nP".into(),
                "-a".into(),
                "-p".into(),
                pid.to_string(),
                format!("-i4TCP:{}", self.address.port()),
                "-sTCP:LISTEN".into(),
                "-Fpcn".into(),
            ],
            None,
            &[("HOME".into(), home.into()), ("TMPDIR".into(), home.into())],
            Duration::from_secs(2),
        );
        matches!(result, Outcome::Exited { code: Some(0), stdout, stderr }
            if stderr.is_empty() && owns_listener(&stdout, pid, self.address))
    }
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn candidate(previous: &[SocketAddr]) -> SocketAddr {
    (0..64)
        .map(|_| {
            TcpListener::bind(("127.0.0.1", 0))
                .expect("select loopback fixture port")
                .local_addr()
                .expect("fixture address")
        })
        .find(|address| {
            !previous.contains(address)
                && !RESERVED_PORTS.contains(&address.port())
                && !matches!(address.port(), 38400 | 38511)
        })
        .expect("select a new unrestricted loopback port")
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn start(python: bool, scratch: &Path) -> Server<'_> {
    std::fs::create_dir(scratch).expect("server home");
    let token_file = scratch.join("token");
    std::fs::write(&token_file, format!("{TOKEN}\n")).expect("token");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let mut attempted = Vec::new();
    for _ in 0..5 {
        let address = candidate(&attempted);
        attempted.push(address);
        let mut command = server_command(python, scratch, address.port(), &token_file);
        command
            .arg("--root")
            .arg(scratch.join("root"))
            .args(["--gh", "/nonexistent/gh", "--repo", "o/r"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let server = Server {
            child: ChildGuard(command.spawn().expect("spawn server")),
            address,
            home: scratch,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline
            && agiw_posix_sys::peek_exit_code(&server.child.0)
                .expect("check server")
                .is_none()
        {
            if server.owns_listener() {
                return server;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let name = if python { "Python" } else { "Rust" };
    panic!("lsof could not verify {name} child listener ownership on five ports: {attempted:?}");
}

// CPython 3.13, Lib/subprocess.py: def wait(self, timeout=None)
fn wait(child: &mut ChildGuard) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait().expect("wait for server") {
            return status;
        }
        assert!(Instant::now() < deadline, "server did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// agiw/orchestrator_mcp.py: def _handler_class(orchestrator, token, allow_origins)
fn exchange(server: &Server<'_>, raw: &[u8]) -> (u16, String, String) {
    assert!(server.owns_listener(), "server no longer owns its listener");
    let timeout = Duration::from_secs(10);
    let mut stream = TcpStream::connect_timeout(&server.address, timeout).expect("connect");
    stream
        .set_read_timeout(Some(timeout))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(timeout))
        .expect("write timeout");
    assert_eq!(
        agiw_posix_sys::peek_exit_code(&server.child.0).expect("check server"),
        None
    );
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
// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn rust_http_matches_python_http() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-http-parity-").0;
    let python_home = scratch.join("python");
    let rust_home = scratch.join("rust");
    let python = start(true, &python_home);
    let rust = start(false, &rust_home);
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
        let (p_status, p_type, p_body) = exchange(&python, raw);
        let (r_status, _, r_body) = exchange(&rust, raw);
        let shown = String::from_utf8_lossy(raw);
        assert_eq!(p_status, r_status, "status for {shown:?}");
        if !p_type.starts_with("text/html") {
            assert_eq!(p_body, r_body, "body for {shown:?}");
        }
    }
    drop(python);
    drop(rust);
}

#[test]
// agiw/orchestrator_mcp.py: def _read_token(path)
fn rust_token_file_refusals_match_python() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-token-parity-").0;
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
    for path in &paths {
        let mut answers = Vec::new();
        for python in [true, false] {
            let mut child = ChildGuard(
                server_command(python, scratch, 0, path)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("run server"),
            );
            let status = wait(&mut child);
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            child
                .0
                .stdout
                .take()
                .expect("stdout")
                .read_to_end(&mut stdout)
                .expect("read stdout");
            child
                .0
                .stderr
                .take()
                .expect("stderr")
                .read_to_end(&mut stderr)
                .expect("read stderr");
            assert!(stdout.is_empty());
            answers.push((status.code(), stderr));
        }
        assert_eq!(answers[0], answers[1], "{path:?}");
        assert_eq!(answers[0].0, Some(2), "{path:?}");
    }
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_sigint_exit_matches_python() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-sigint-parity-").0;
    let mut codes = Vec::new();
    for python in [true, false] {
        let home = scratch.join(if python { "python" } else { "rust" });
        let mut server = start(python, &home);
        let (status, _, _) = exchange(&server, b"GET /healthz HTTP/1.1\r\n\r\n");
        assert_eq!(status, 200);
        let pid = i32::try_from(server.child.0.id()).expect("pid");
        agiw_posix_sys::kill(pid, agiw_posix_sys::SIGINT).expect("SIGINT");
        let status = wait(&mut server.child);
        use std::os::unix::process::ExitStatusExt;
        codes.push((status.code(), status.signal()));
    }
    assert_eq!(codes[0], codes[1]);
    assert_eq!(codes[0], (Some(0), None));
}
