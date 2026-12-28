mod fixture_dir;
pub mod fuzz_support;
#[path = "oracle_io/child.rs"]
mod oracle_child;
mod python_version;
mod sigint;
mod socket_resets;
use agiw_orchestrator_mcp::local_callers::{endpoint, validate_output};
use agiw_orchestrator_mcp::machine_links::RESERVED_PORTS;
use agiw_orchestrator_mcp::process::{run_os, ChildGuard, Outcome};
use fixture_dir::FixtureDir;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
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
fn server_command(
    bootstrap: Option<&str>,
    scratch: &Path,
    token_file: &Path,
    reset_sigint: bool,
) -> Command {
    let mut command = if let Some(bootstrap) = bootstrap {
        let mut command = Command::new(python_version::python());
        command
            .args(["-I", "-B", "-c", bootstrap])
            .arg(repository_root());
        command
    } else {
        Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
    };
    if reset_sigint {
        command = sigint::command(command);
    }
    command
        .args(["--port", "0"])
        .arg("--token-file")
        .arg(token_file)
        .env_clear()
        .current_dir(scratch)
        .env("PATH", scratch)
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

// local_callers.py: def _pids(self, state, port, deadline)
fn listener(child: &ChildGuard, home: &Path, timeout: Duration) -> Option<SocketAddr> {
    let pid = child.0.id();
    let lsof = if Path::new("/usr/sbin/lsof").is_file() {
        "/usr/sbin/lsof"
    } else {
        "/usr/bin/lsof"
    };
    let argv = [
        lsof.into(),
        "-nP".into(),
        "-a".into(),
        "-p".into(),
        pid.to_string().into(),
        "-i4TCP".into(),
        "-sTCP:LISTEN".into(),
        "-Fpcn".into(),
    ];
    let env = [("HOME".into(), home.into()), ("TMPDIR".into(), home.into())];
    match run_os(&argv, Some(home), &env, timeout) {
        Outcome::Exited {
            code: Some(0),
            stdout,
            stderr,
        } if stderr.is_empty() => {
            assert_eq!(stdout.lines().next(), Some(format!("p{pid}").as_str()));
            let (host, port) = stdout
                .lines()
                .find_map(|line| endpoint(line.strip_prefix('n')?))
                .expect("child listener");
            assert_eq!(host, "127.0.0.1");
            assert_ne!(port, 0);
            let address = ([127, 0, 0, 1], port).into();
            assert!(
                owns_listener(&stdout, pid, address),
                "unverified child listener"
            );
            Some(address)
        }
        Outcome::Exited {
            code: Some(1),
            stdout,
            stderr,
        } if stdout.is_empty() && stderr.is_empty() => None,
        other => panic!("lsof failed for server {pid}: {other:?}"),
    }
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn python_port(ready: std::process::ChildStderr, mut log: std::fs::File, pid: u32) -> u16 {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(ready);
        let mut line = String::new();
        let result = reader.read_line(&mut line).map(|_| line);
        drop(sender.send(result));
        drop(std::io::copy(&mut reader, &mut log));
    });
    let reply = receiver
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|err| panic!("python PID {pid} server startup: {err}"))
        .expect("startup pipe");
    reply
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("server did not bind: {reply}"))
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn start(python: bool, home: &Path) -> Server<'_> {
    start_with_temp(python, home, home, false)
}

// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn start_with_temp<'a>(
    python: bool,
    home: &'a Path,
    tmpdir: &Path,
    reset_sigint: bool,
) -> Server<'a> {
    let side = if python { "python" } else { "rust" };
    let scratch = home.join(side);
    std::fs::create_dir(&scratch).expect("server directory");
    let token_file = scratch.join("token");
    std::fs::write(&token_file, format!("{TOKEN}\n")).expect("token");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let mut attempted = Vec::new();
    for _ in 0..5 {
        let log = std::fs::File::create(scratch.join("stderr")).expect("server log");
        let bootstrap = python.then_some(include_str!("http_bound.pyfragment"));
        let mut command = server_command(bootstrap, home, &token_file, reset_sigint);
        command
            .arg("--root")
            .arg(scratch.join("root"))
            .arg("--gh")
            .arg(scratch.join("absent-gh"))
            .args(["--repo", "o/r"])
            .arg("--free-pool-call")
            .arg(scratch.join("absent-caller"))
            .stdout(Stdio::null())
            .stderr(if python {
                Stdio::piped()
            } else {
                log.try_clone().expect("stderr").into()
            });
        if tmpdir != home {
            command.env("TMPDIR", tmpdir).env("TEMP", home);
        }
        let mut child = ChildGuard(command.spawn().expect("spawn server"));
        let pid = child.0.id();
        let bound = python.then(|| {
            python_port(
                child.0.stderr.take().expect("Python startup pipe"),
                log,
                pid,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert_eq!(
                agiw_posix_sys::peek_exit_code(&child.0).expect("check server"),
                None,
                "server exited during startup"
            );
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "{side} PID {pid} server startup timed out"
            );
            if let Some(address) = listener(&child, home, remaining.min(Duration::from_secs(2))) {
                if let Some(port) = bound {
                    assert_eq!(address.port(), port, "Python bound a different port");
                }
                if attempted.contains(&address) {
                    break;
                }
                attempted.push(address);
                if RESERVED_PORTS.contains(&address.port())
                    || matches!(address.port(), 38400 | 38511)
                {
                    break;
                }
                assert_eq!(
                    agiw_posix_sys::peek_exit_code(&child.0).expect("check server"),
                    None,
                    "server exited during startup"
                );
                return Server {
                    child,
                    address,
                    home,
                };
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let name = if python { "Python" } else { "Rust" };
    panic!("lsof could not verify {name} child listener ownership in five attempts: {attempted:?}");
}

// CPython 3.13, Lib/subprocess.py: def wait(self, timeout=None)
fn wait(child: &mut ChildGuard, python: bool) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    let side = if python { "python" } else { "rust" };
    let pid = child.0.id();
    loop {
        if let Some(status) = child.0.try_wait().expect("wait for server") {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "{side} PID {pid} server did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// agiw/orchestrator_mcp.py: def _handler_class(orchestrator, token, allow_origins)
fn exchange(server: &Server<'_>, raw: &[u8]) -> (u16, String, String) {
    assert_eq!(
        listener(&server.child, server.home, Duration::from_secs(2)),
        Some(server.address),
        "server no longer owns its listener"
    );
    assert_eq!(
        agiw_posix_sys::peek_exit_code(&server.child.0).expect("check server"),
        None,
        "server exited"
    );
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
// agiw/orchestrator_mcp.py: def do_POST(self)
fn unwritable_tmpdir_http_status_then_healthz() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-http-temp-").0;
    let blocked = home.join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o500)).unwrap();
    std::os::unix::fs::symlink(python_version::python(), home.join("python3")).unwrap();
    let request = post(
        br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status","arguments":{"include_github":false}}}"#,
        &format!("Authorization: Bearer {TOKEN}\r\n"),
    );
    let replies = [true, false].map(|python| {
        let server = start_with_temp(python, home, &blocked, false);
        let dir = home.join(if python { "python" } else { "rust" });
        std::fs::write(
            dir.join("absent-caller"),
            r#"print('{"budget":{"developer_billed":7}}')"#,
        )
        .unwrap();
        let (status, _, body) = exchange(&server, &request);
        assert_eq!(status, 200);
        assert_eq!(exchange(&server, b"GET /healthz HTTP/1.1\r\n\r\n").0, 200);
        body
    });
    assert_eq!(replies[0], replies[1]);
    assert!(replies[1].contains(r#""developer_billed":7"#));
    assert!(replies[1].contains(r#""isError":false"#));
}

#[test]
// agiw/orchestrator_mcp.py: def make_http_server(config, orchestrator=None)
fn rust_http_matches_python_http() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-http-parity-").0;
    let python = start(true, scratch);
    let rust = start(false, scratch);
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
        post(("[".repeat(10_000) + &"]".repeat(10_000)).as_bytes(), &auth),
        post(
            (r#"{"a":"#.repeat(10_000) + "1" + &"}".repeat(10_000)).as_bytes(),
            &auth,
        ),
        post(
            br#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":[]}}"#,
            &auth,
        ),
        post(
            br#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":{}}}"#,
            &auth,
        ),
        post(
            br#"{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":[]}}"#,
            &auth,
        ),
        post(ping, &auth),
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
// agiw/orchestrator_mcp.py: def queue_task(self, arguments)
fn http_queue_task_brief_depth_matches_python() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-http-brief-").0;
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let [python, rust] = [true, false].map(|python| {
        let server = start(python, home);
        let inbox = home.join(if python { "python" } else { "rust" }).join("root/inbox");
        [981, 982, 1100].map(|depth| {
            let value = "[".repeat(depth) + &"]".repeat(depth);
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_task","arguments":{"title":"T","project":"none","brief":{"k":VALUE}}}}"#.replace("VALUE", &value);
            let (status, _, reply) = exchange(&server, &post(body.as_bytes(), &auth));
            assert_eq!(status, 200);
            let mut files = std::fs::read_dir(&inbox).unwrap();
            if reply.contains("RECURSIONERROR") {
                assert!(files.next().is_none(), "partial record at depth {depth}");
                return (true, String::new());
            }
            let path = files.next().unwrap().unwrap().path();
            let record = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            let brief = record.split_once(r#""brief":"#).unwrap().1.to_owned();
            (false, brief)
        })
    });
    assert_eq!(rust, python);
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
        for bootstrap in [Some(include_str!("http_listener.pyfragment")), None] {
            let mut child = ChildGuard(
                server_command(bootstrap, scratch, path, false)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("run server"),
            );
            let status = wait(&mut child, bootstrap.is_some());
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
// agiw/orchestrator_mcp.py: def call_tool(self, name, arguments)
fn unopenable_files_return_codes_and_keep_the_server() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-http-files-").0;
    std::os::unix::fs::symlink(python_version::python(), home.join("python3"))
        .expect("link python3");
    let mut all = Vec::new();

    for python in [true, false] {
        let dir = home.join(if python { "python" } else { "rust" });
        let server = start(python, home);
        let auth = format!("Authorization: Bearer {TOKEN}\r\n");
        std::fs::write(dir.join("absent-caller"), b"x").expect("seed absent-caller");

        let call = |body: &str| -> String {
            let (status, _, answer) = exchange(&server, &post(body.as_bytes(), &auth));
            assert_eq!(status, 200);
            assert_eq!(exchange(&server, b"GET /healthz HTTP/1.1\r\n\r\n").0, 200);
            answer
        };

        let plan = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plan","arguments":{"request":"do a thing","project":"nisi"}}}"#;
        let queue = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_task","arguments":{"title":"a title that is at least forty characters long","brief":"b","project":"nisi"}}}"#;
        let mut answers = Vec::new();

        let answer = call(plan);
        assert!(answer.contains("CALLER_REFUSED"), "{answer}");
        answers.push(answer);

        std::fs::remove_file(dir.join("root/receipts/orchestrator-lane.jsonl"))
            .expect("remove receipt");
        std::fs::create_dir(dir.join("root/receipts/orchestrator-lane.jsonl"))
            .expect("mkdir receipt path");
        let answer = call(plan);
        assert!(answer.contains("ISADIRECTORYERROR"), "{answer}");
        answers.push(answer);

        std::fs::remove_dir_all(dir.join("root")).expect("remove root");
        std::fs::create_dir_all(dir.join("root")).expect("mkdir root");
        std::fs::write(dir.join("root/receipts"), b"x").expect("file receipts");
        std::fs::write(dir.join("root/inbox"), b"x").expect("file inbox");
        let answer = call(plan);
        assert!(answer.contains("FILEEXISTSERROR"), "{answer}");
        answers.push(answer);
        let answer = call(queue);
        assert!(answer.contains("FILEEXISTSERROR"), "{answer}");
        answers.push(answer);

        std::fs::remove_dir_all(dir.join("root")).expect("remove root");
        std::fs::write(dir.join("root"), b"x").expect("file root");
        let answer = call(plan);
        assert!(answer.contains("NOTADIRECTORYERROR"), "{answer}");
        answers.push(answer);
        let answer = call(queue);
        assert!(answer.contains("NOTADIRECTORYERROR"), "{answer}");
        answers.push(answer);

        std::fs::remove_file(dir.join("root")).expect("remove file root");
        if cfg!(target_os = "linux") {
            std::os::unix::fs::symlink("root", dir.join("root")).expect("link root");
        } else {
            let mut deep = dir.join("deep");
            while deep.as_os_str().len() < 960 {
                let want = (960usize
                    .saturating_sub(deep.as_os_str().len())
                    .saturating_sub(1))
                .clamp(1, 200);
                deep.push("d".repeat(want));
            }
            std::fs::create_dir_all(&deep).expect("create deep");
            std::os::unix::fs::symlink(&deep, dir.join("root")).expect("link root");
        }
        let answer = call(queue);
        assert!(answer.contains("OSERROR"), "{answer}");
        answers.push(answer);

        all.push(answers);
    }

    assert_eq!(all[0], all[1]);
    assert_eq!(all[0].len(), 7);
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn rust_sigint_exit_matches_python() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-sigint-parity-").0;
    let mut codes = Vec::new();
    for python in [true, false] {
        let mut server = start_with_temp(python, scratch, scratch, true);
        let (status, _, _) = exchange(&server, b"GET /healthz HTTP/1.1\r\n\r\n");
        assert_eq!(status, 200);
        let pid = i32::try_from(server.child.0.id()).expect("pid");
        agiw_posix_sys::kill(pid, agiw_posix_sys::SIGINT).expect("SIGINT");
        let status = wait(&mut server.child, python);
        use std::os::unix::process::ExitStatusExt;
        codes.push((status.code(), status.signal()));
    }
    assert_eq!(codes[0], codes[1]);
    assert_eq!(codes[0], (Some(0), None));
}

#[test]
// agiw/orchestrator_mcp.py: def process_request_thread(self, request, client_address)
fn http_survives_resets_and_idle_connections() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-http-resets-").0;
    let servers = [start(true, home), start(false, home)];
    let pids = servers.each_ref().map(|server| server.child.0.id());
    let probe = || {
        let [expected, actual] = servers.each_ref().map(|server| {
            let answer = exchange(server, b"GET /healthz HTTP/1.1\r\n\r\n");
            assert_eq!(
                agiw_posix_sys::peek_exit_code(&server.child.0).expect("alive"),
                None
            );
            answer
        });
        assert_eq!(servers.each_ref().map(|server| server.child.0.id()), pids);
        assert_eq!(expected.0, 200);
        assert_eq!(expected.2, r#"{"ok":true}"#);
        assert_eq!(actual, expected);
    };
    let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let authorized = post(ping, &format!("Authorization: Bearer {TOKEN}\r\n"));
    let unauthenticated = post(ping, "");
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xA61_0013, |s| s.parse().expect("seed"));
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(4, |s| s.parse().expect("cases"));
    let mut rng = fuzz_support::XorShift64Star::new(seed);
    let fixed = [
        b"".as_slice(),
        b"POST /mc",
        b"POST /mcp HTTP/1.1\r\nContent-Len",
        &authorized[..authorized.len() - 1],
        &unauthenticated,
        &authorized,
    ];
    let partial = (0..cases).map(|_| &authorized[..1 + rng.below(authorized.len() - 1)]);
    for payload in fixed.into_iter().chain(partial) {
        for server in &servers {
            socket_resets::reset(
                home,
                server.address.port(),
                payload,
                if payload.is_empty() { 50 } else { 1 },
            );
        }
        probe();
    }
    let idle = servers
        .each_ref()
        .map(|server| socket_resets::idle(server.address.port(), 20));
    std::thread::sleep(Duration::from_millis(1500));
    probe();
    drop(idle);
    for name in ["python", "rust"] {
        let log = std::fs::read_to_string(home.join(name).join("stderr")).expect("server log");
        assert_eq!(
            log.lines()
                .filter(|line| *line == "'GET' '/healthz' '200'")
                .count(),
            fixed.len() + cases + 1,
            "{name}: {log}"
        );
        assert!(
            log.lines().any(|line| line == "'-' '-' '-'"),
            "{name}: {log}"
        );
        assert!(
            log.lines().all(|line| matches!(
                line,
                "'-' '-' '-'"
                    | "'GET' '/healthz' '200'"
                    | "'POST' '/mcp' '401'"
                    | "'POST' '/mcp' '200'"
            )),
            "{name}: {log}"
        );
    }
}

#[test]
#[cfg(target_os = "macos")]
// agiw/orchestrator_mcp.py: def _read_token(path)
fn rust_keychain_reference_refusals_match_python() {
    python_version::require_python();
    let scratch = &FixtureDir::new("agiw-keychain-parity-").0;
    let long = format!("keychain:{}", "a".repeat(129));
    let references = ["keychain:", "keychain:a/b", "keychain:a b", long.as_str()];
    for reference in references {
        for bootstrap in [Some(include_str!("http_listener.pyfragment")), None] {
            let mut child = ChildGuard(
                server_command(bootstrap, scratch, Path::new(reference), false)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("run server"),
            );
            let status = wait(&mut child, bootstrap.is_some());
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
            assert!(stdout.is_empty(), "{reference}");
            let text = String::from_utf8_lossy(&stderr);
            if bootstrap.is_some() {
                assert_eq!(status.code(), Some(1), "{reference}");
                let last = text
                    .lines()
                    .rev()
                    .find(|line| !line.is_empty())
                    .unwrap_or("");
                assert!(
                    last.ends_with("KEYCHAIN_SERVICE_INVALID"),
                    "{reference}: {last}"
                );
            } else {
                assert!(!status.success(), "{reference}");
                assert_ne!(status.code(), Some(2), "{reference}");
                assert!(text.contains("REFUSED"), "{reference}: {text}");
                assert!(
                    !text.contains("token file is required"),
                    "{reference}: {text}"
                );
            }
        }
    }
}

#[test]
// agiw/orchestrator_mcp.py: def _is_loopback(host)
fn byte_loopback_scope() {
    use std::os::unix::ffi::OsStrExt;
    let home = FixtureDir::new("agiw-scope-");
    for host in [b"::1%\xff", b"::2%\xff", b"::1%a"] {
        let [python, rust] =
            [Some(include_str!("http_listener.pyfragment")), None].map(|bootstrap| {
                let output = server_command(bootstrap, &home.0, Path::new("missing"), false)
                    .arg("--host")
                    .arg(std::ffi::OsStr::from_bytes(host))
                    .output()
                    .unwrap();
                (
                    output.status.code(),
                    String::from_utf8(output.stderr).unwrap(),
                )
            });
        assert_eq!(rust, python);
    }
}
