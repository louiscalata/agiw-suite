mod sigint;
pub mod suite_oracle;
mod tool_checkout;

use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use agiw_posix_sys::{kill, O_NONBLOCK, SIGINT, SIGTERM};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io::python};

const SOURCE: &str = include_str!("tool_programs_batch3.pyfragment");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const POOL: Tool = Tool("agiw.free_pool_call", env!("CARGO_BIN_EXE_free-pool-call"));
const PILOT: Tool = Tool(
    "agiw.fleet_local_pilot",
    env!("CARGO_BIN_EXE_fleet-local-pilot"),
);
const MONITOR: Tool = Tool("suite_monitor", env!("CARGO_BIN_EXE_suite-monitor"));
const TUNNEL: Tool = Tool("pc_tunnel", env!("CARGO_BIN_EXE_pc-tunnel"));
const ADAPTER: Tool = Tool(
    "eci_fast_check_adapter",
    env!("CARGO_BIN_EXE_eci-fast-check-adapter"),
);

struct Tool(&'static str, &'static str);
struct Scratch(PathBuf);

impl Drop for Scratch {
    // pc_tunnel.py: def main(argv=None)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Exit,
    Tunnel(i32),
    Interrupt,
    Request(&'a TcpListener),
}

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn fixture(dir: &Path) {
    let path = dir.join("ssh");
    fs::write(
        &path,
        "#!/bin/sh\nexec \"$FIXTURE_PYTHON\" -I -B \"$HOME/tool.py\" \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.join("tool.py"), SOURCE).unwrap();
    fs::write(dir.join("tunnel.json"),
        r#"{"user":"fixture","host":"127.0.0.1","identityFile":"/unused","forwards":[{"name":"fixture","localPort":1,"remotePort":1}]}"#).unwrap();
}

// pc_tunnel.py: def _stop(_signum, _frame)
fn pause(child: &mut ChildGuard, deadline: Instant, side: &str) {
    let pid = child.0.id();
    assert!(
        Instant::now() < deadline,
        "{side} PID {pid} readiness timed out"
    );
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "{side} PID {pid} exited before signal"
    );
    std::thread::sleep(Duration::from_millis(10));
}

// eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
fn request(
    listener: &TcpListener,
    child: &mut ChildGuard,
    deadline: Instant,
    expected: &str,
    side: &str,
) -> TcpStream {
    let stream = loop {
        match listener.accept() {
            Ok((stream, peer)) => {
                assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
                break stream;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => pause(child, deadline, side),
            Err(e) => panic!("accept: {e}"),
        }
    };
    let pid = child.0.id();
    let left = deadline.saturating_duration_since(Instant::now());
    assert!(!left.is_zero(), "{side} PID {pid} request timed out");
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(left)).unwrap();
    stream.set_write_timeout(Some(left)).unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, format!("{expected} HTTP/1.1\r\n"));
    let mut length = 0;
    loop {
        assert!(
            Instant::now() < deadline,
            "{side} PID {pid} request timed out"
        );
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("Content-Length") {
            length = value.trim().parse::<usize>().unwrap();
        }
    }
    assert_eq!(length > 0, expected.starts_with("POST "));
    assert!(length <= 65536);
    reader.read_exact(&mut vec![0; length]).unwrap();
    stream
}

// eci_fast_check_adapter.py: def discover(self)
fn hold_completion(
    listener: &TcpListener,
    child: &mut ChildGuard,
    deadline: Instant,
    side: &str,
) -> TcpStream {
    let post = "POST /v1/chat/completions";
    for (expected, body) in [
        (
            "GET /props",
            r#"{"model":{"id":"fixture","ftype":"Q4_K - Medium","size":128},"default_generation_settings":{"n_ctx":16384}}"#,
        ),
        ("GET /v1/models", r#"{"data":[{"id":"fixture"}]}"#),
        (
            post,
            r#"{"model":"fixture","choices":[{"message":{"content":"Answer: A"},"finish_reason":"stop"}]}"#,
        ),
    ] {
        let mut stream = request(listener, child, deadline, expected, side);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
    request(listener, child, deadline, post, side)
}

// pc_tunnel.py: def main(argv=None)
fn run(
    side: &str,
    mut cmd: Command,
    dir: &Path,
    args: &[&str],
    action: Action<'_>,
) -> (i32, Vec<u8>, Vec<u8>) {
    let stdout = dir.join("stdout");
    let stderr = dir.join("stderr");
    let reset_signals = matches!(
        action,
        Action::Interrupt | Action::Request(_) | Action::Tunnel(_)
    );
    if reset_signals {
        cmd = sigint::command(cmd);
    }
    let mut child = ChildGuard(
        cmd.args(args)
            .env_clear()
            .env("HOME", dir)
            .env("TMPDIR", dir)
            .env("PATH", dir)
            .env("COLUMNS", "80")
            .env("LC_ALL", "C.UTF-8")
            .env("FIXTURE_PYTHON", python())
            .env("AGIW_PC_SSH_CONFIG", dir.join("tunnel.json"))
            .env("AGIW_SUITE_CONFIG", dir.join("suite.json"))
            .env("AGIW_FREE_POOL_ROUTING", dir.join("routing.json"))
            .env("AGIW_FREE_POOL_MACHINE", dir.join("machine.json"))
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let timeout = Duration::from_secs(8);
    let deadline = Instant::now() + timeout;
    let pid = i32::try_from(child.0.id()).unwrap();
    let _writer;
    let _held_reply;
    let mut checkpoint = None;
    match action {
        Action::Exit => {}
        Action::Tunnel(signal) => {
            while !dir.join("started").exists() {
                pause(&mut child, deadline, side);
            }
            kill(pid, signal).unwrap();
        }
        Action::Interrupt => {
            _writer = loop {
                if let Ok(file) = File::options()
                    .write(true)
                    .custom_flags(O_NONBLOCK)
                    .open(dir.join("sample.pipe"))
                {
                    break file;
                }
                pause(&mut child, deadline, side);
            };
            checkpoint = Some(b"prior\n".to_vec());
            kill(pid, SIGINT).unwrap();
        }
        Action::Request(listener) => {
            _held_reply = hold_completion(listener, &mut child, deadline, side);
            let prior = fs::read(dir.join("out/checkpoint.jsonl")).unwrap();
            assert_eq!(prior.iter().filter(|&&b| b == b'\n').count(), 1);
            assert!(prior.ends_with(b"\n"));
            checkpoint = Some(prior);
            kill(pid, SIGINT).unwrap();
        }
    }
    let exit_deadline = if reset_signals {
        Instant::now() + timeout
    } else {
        deadline
    };
    let code = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status.code().expect("normal program exit");
        }
        assert!(
            Instant::now() < exit_deadline,
            "{side} PID {pid} timed out waiting for exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    if matches!(action, Action::Tunnel(_)) {
        for marker in ["started", "terminated"] {
            fs::remove_file(dir.join(marker)).expect("fixture lifecycle");
        }
    }
    if let Some(prior) = checkpoint {
        assert_eq!(fs::read(dir.join("out/checkpoint.jsonl")).unwrap(), prior);
        assert!(!dir.join("out/result.json").exists());
    }
    (code, fs::read(stdout).unwrap(), fs::read(stderr).unwrap())
}

impl Tool {
    // free_pool_call.py: def main(argv=None)
    fn compare(&self, args: &[&str], expected: i32, action: Action<'_>) {
        let scratch = Scratch(mkdtemp("agiw-tools-").expect("mkdtemp"));
        let dir = &scratch.0;
        match self.0 {
            "agiw.free_pool_call" => {
                fs::write(
                    dir.join("routing.json"),
                    r#"{"groups":{"official_1M":{"fleet_ceiling":100000}},
                        "models":{"fixture":{"group":"official_1M","enabled":true}},
                        "routes":{"docs":["fixture"]}}"#,
                )
                .unwrap();
                fs::write(
                    dir.join("machine.json"),
                    r#"{"receipts_dir":"~/receipts","disabled_file":"~/disabled.json"}"#,
                )
                .unwrap();
            }
            "pc_tunnel" if matches!(action, Action::Tunnel(_)) => fixture(dir),
            "pc_tunnel" => fs::write(dir.join("tunnel.json"), "{}").unwrap(),
            "eci_fast_check_adapter" if matches!(action, Action::Interrupt) => {
                fs::create_dir(dir.join("out")).unwrap();
                fs::write(dir.join("out/checkpoint.jsonl"), b"prior\n").unwrap();
            }
            "eci_fast_check_adapter" if matches!(action, Action::Request(_)) => {
                fs::write(
                    dir.join("sample.json"),
                    r#"{"arc":{"items":[
                    {"id":"1","question":"First?","choices":["left","right"],"answer":"A"},
                    {"id":"2","question":"Second?","choices":["left","right"],"answer":"A"}
                ]}}"#,
                )
                .unwrap();
            }
            _ => {}
        }
        let mut oracle = Command::new(python());
        oracle.args(["-I", "-B", "-c", SOURCE, ROOT, self.0]);
        let reference = run("python", oracle, dir, args, action);
        assert_eq!(reference.0, expected, "{} {args:?} {reference:?}", self.0);
        if matches!(action, Action::Request(_)) {
            fs::rename(dir.join("out"), dir.join("python-out")).unwrap();
        }
        let program;
        let binary = match self.0 {
            "agiw.free_pool_call" | "agiw.fleet_local_pilot" | "suite_monitor" => {
                program = tool_checkout::program(self.1, &[]);
                &program.path
            }
            _ => Path::new(self.1),
        };
        let result = run("rust", Command::new(binary), dir, args, action);
        assert_eq!(result, reference, "{} {args:?}", self.0);
    }

    // fleet_local_pilot.py: def main()
    fn check(&self, args: &[&str], expected: i32) {
        self.compare(args, expected, Action::Exit);
    }
}

#[test]
// free_pool_call.py: def main(argv=None)
fn free_pool_call_matches_python_before_credentials() {
    POOL.check(&["--help"], 0);
    POOL.check(&["--timeout", "invalid"], 2);
    POOL.check(&["--dry-run", "--routing", "absent.json"], 2);
    POOL.check(&["--dry-run", "--security"], 8);
    POOL.check(&["--precheck-only", "--source", "linear"], 8);
    POOL.check(&["--dry-run", "--max-output", "0"], 2);
    POOL.check(&["--precheck-only", "--kind", "docs"], 0);
    POOL.check(&["--dry-run", "--model", "fixture"], 0);
}

#[test]
// fleet_local_pilot.py: def main()
fn fleet_local_pilot_matches_python() {
    PILOT.check(&["--help"], 0);
    PILOT.check(&["--mode", "invalid"], 2);
    PILOT.check(&["--mode", "live"], 2);
}

#[test]
// suite_monitor.py: def main(argv=None)
fn suite_monitor_matches_python() {
    MONITOR.check(&["--help"], 0);
    MONITOR.check(&["route", "--help"], 0);
    MONITOR.check(&["route"], 2);
    MONITOR.check(&["route", "--task", "fixture", "--lane", "unknown"], 2);
    MONITOR.check(&["route", "--task", "fixture", "--lane", "nisi"], 0);
    MONITOR.check(&["record", "--lane", "unknown"], 1);
    MONITOR.check(&["record", "--lane", "astra", "--exit-code", "5"], 0);
}

#[test]
// pc_tunnel.py: def main(argv=None)
fn pc_tunnel_matches_python_without_forwards() {
    TUNNEL.check(&[], 1);
    TUNNEL.check(&["--help"], 1);
    TUNNEL.check(&["--unknown"], 1);
}

#[test]
// pc_tunnel.py: def _stop(_signum, _frame)
fn pc_tunnel_stops_fixture_on_both_signals() {
    for signal in [SIGTERM, SIGINT] {
        TUNNEL.compare(&[], 0, Action::Tunnel(signal));
    }
}

#[test]
// eci_fast_check_adapter.py: def main(argv=None)
fn adapter_matches_python_before_discovery() {
    ADAPTER.check(&["--help"], 0);
    ADAPTER.check(&[], 2);
    ADAPTER.check(
        &[
            "--base-url",
            "invalid",
            "--model",
            "fixture",
            "--samples",
            "missing",
            "--output-dir",
            "out",
        ],
        2,
    );
}

#[test]
// eci_fast_check_adapter.py: def main(argv=None)
fn adapter_interrupt_keeps_checkpoint() {
    ADAPTER.compare(
        &[
            "--base-url",
            "http://127.0.0.1:1",
            "--model",
            "fixture",
            "--samples",
            "sample.pipe",
            "--output-dir",
            "out",
        ],
        130,
        Action::Interrupt,
    );
}

#[test]
// eci_fast_check_adapter.py: def main(argv=None)
fn adapter_interrupt_during_request_keeps_checkpoint() {
    let listener = (0..32)
        .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
        .find(|socket| socket.local_addr().unwrap().port() > 40000)
        .expect("ephemeral fixture port");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    ADAPTER.compare(
        &[
            "--base-url",
            &url,
            "--model",
            "fixture",
            "--model-sha256",
            &"a".repeat(64),
            "--file-size-bytes",
            "128",
            "--available-memory-bytes",
            "4096",
            "--samples",
            "sample.json",
            "--output-dir",
            "out",
        ],
        130,
        Action::Request(&listener),
    );
}

#[test]
// free_pool_call.py: def parse_args(argv)
fn invalid_options_match_python() {
    let (mut rng, cases) = corpus(12);
    for _ in 0..cases {
        let tool = rng.choice(&[&POOL, &PILOT, &MONITOR, &ADAPTER]);
        let flag = format!("--invalid-{:x}", rng.next_u64());
        tool.check(&[&flag], 2);
    }
}
