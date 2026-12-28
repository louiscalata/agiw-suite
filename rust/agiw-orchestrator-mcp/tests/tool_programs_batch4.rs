mod checkout_bin;
pub mod suite_oracle;
mod tool_checkout;

use agiw_orchestrator_mcp::checkout::checkout_root;
use agiw_orchestrator_mcp::eci_fast_check_adapter::{AdapterResult, OpenAIAdapter, Transport};
use agiw_orchestrator_mcp::fleet::{ROUTER_CONFIG, WORKERS};
use agiw_orchestrator_mcp::inference_collect::loopback_get_with;
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::windows_worker_receipt_check::parse_receipt;
use agiw_orchestrator_mcp::worker_service::plist_path;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use suite_oracle::{corpus, oracle_io::python};
use tool_checkout::FixtureDir;

const SOURCE: &str = include_str!("tool_programs_batch4.pyfragment");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const WORKER: &str = WORKERS[0];
const SERVICE: Tool = Tool("worker_service", env!("CARGO_BIN_EXE_worker-service"));
const ROUTER: Tool = Tool(
    "fleet_router_client",
    env!("CARGO_BIN_EXE_fleet-router-client"),
);

struct Tool(&'static str, &'static str);

#[derive(Debug, PartialEq)]
struct Output {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    plist: Option<Vec<u8>>,
    launch: Option<String>,
    job: Option<Value>,
}

// fleet_router_client.py: def request(self, name, method, path, body=None)
fn listener() -> TcpListener {
    let socket = (0..64)
        .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
        .find(|s| s.local_addr().unwrap().port() > 40000)
        .expect("high ephemeral port");
    socket.set_nonblocking(true).unwrap();
    socket
}

// fleet_router_client.py: def request(self, name, method, path, body=None)
fn exchange(socket: &TcpListener, deadline: Instant, expected: &str, reply: &str) -> Vec<u8> {
    let stream = loop {
        assert!(Instant::now() < deadline, "fixture request timed out");
        match socket.accept() {
            Ok((stream, peer)) => {
                assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
                break stream;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("{e}"),
        }
    };
    let wait = deadline.saturating_duration_since(Instant::now());
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(wait)).unwrap();
    stream.set_write_timeout(Some(wait)).unwrap();
    let mut reader = BufReader::new(stream).take(65536);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, format!("{expected} HTTP/1.1\r\n"));
    let mut length = 0;
    let mut authenticated = false;
    loop {
        assert!(Instant::now() < deadline);
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse::<usize>().unwrap();
        }
        authenticated |= line == format!("Authorization: Bearer {}\r\n", "x".repeat(32));
    }
    assert!(authenticated && length <= 32768);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    write!(
        reader.get_mut().get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
    .unwrap();
    body
}

// fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn dispatch(socket: &TcpListener, deadline: Instant) -> Value {
    let ready =
        format!(r#"{{"worker_id":"{WORKER}","busy":false,"model_ready":true,"model":"fixture"}}"#);
    assert!(exchange(socket, deadline, "GET /v1/ready", &ready).is_empty());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |t| t.as_secs_f64());
    let receipt = format!(
        r#"{{
        "kind":"agiw.windows.job-receipt.v1","schema_version":2,
        "worker_id":"{WORKER}","job_id":"sample","model":"fixture","outcome":"COMPLETED",
        "program":"nisi-smoke.mjs","workerCommit":null,"reportStored":true,
        "route":{{"worker":"{WORKER}","preanalysis":"local","reason":"strict-local"}},
        "runId":"01234567-89ab-cdef-0123-456789abcdef","reportSha256":"{}",
        "reportPath":"report.txt","receiptPath":"receipt.json",
        "started_unix":{now},"finished_unix":{now}
    }}"#,
        "a".repeat(64)
    );
    let body = exchange(socket, deadline, "POST /v1/jobs", &receipt);
    parse_receipt(&body).unwrap()
}

// worker_service.py: def main(argv=None)
fn run(mut command: Command, home: &Path, args: &[&str], socket: Option<&TcpListener>) -> Output {
    let stdout = home.join("stdout");
    let stderr = home.join("stderr");
    let mut child = ChildGuard(
        command
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", home)
            .env("COLUMNS", "80")
            .env("LC_ALL", "C.UTF-8")
            .env("AGIW_NODE", home.join("node"))
            .env("AGIW_GIT", home.join("git"))
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let job = socket.map(|listener| dispatch(listener, deadline));
    let code = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status.code().expect("normal exit");
        }
        assert!(Instant::now() < deadline, "program timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let path = plist_path(WORKER, home).unwrap();
    let plist = path.exists().then(|| {
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(home.join("Library/Logs/agiw").is_dir());
        assert!(!path.with_extension("plist.tmp").exists());
        let data = fs::read(path).unwrap();
        fs::remove_dir_all(home.join("Library")).unwrap();
        data
    });
    let marker = home.join("invocation");
    let launch = marker.exists().then(|| {
        let args = fs::read_to_string(&marker).unwrap();
        fs::remove_file(marker).unwrap();
        args
    });
    Output {
        code,
        stdout: fs::read(stdout).unwrap(),
        stderr: fs::read(stderr).unwrap(),
        plist,
        launch,
        job,
    }
}

// worker_service.py: def main(argv=None)
fn oracle(home: &Path, module: &str) -> Command {
    let interpreter = home.join("python3");
    symlink(python(), &interpreter).unwrap();
    let mut command = Command::new(interpreter);
    command.args(["-I", "-B", "-c", SOURCE, ROOT, module]);
    command
}

impl Tool {
    // fleet_router_client.py: def main(argv=None)
    fn compare(
        &self,
        home: &Path,
        args: &[&str],
        code: i32,
        socket: Option<&TcpListener>,
    ) -> Output {
        let program = tool_checkout::program(self.1, &[ROUTER_CONFIG]);
        let mut reference = oracle(home, self.0);
        reference.arg(checkout_root(Ok(program.path.clone())));
        let expected = run(reference, home, args, socket);
        assert_eq!(expected.code, code, "{args:?} {expected:?}");
        let actual = run(Command::new(&program.path), home, args, socket);
        assert_eq!(actual, expected, "{} {args:?}", self.0);
        actual
    }

    // worker_service.py: def main(argv=None)
    fn check(&self, args: &[&str], code: i32) -> Output {
        let home = FixtureDir::new("agiw-tool-");
        self.compare(&home.0, args, code, None)
    }
}

#[test]
// worker_service.py: def main(argv=None)
fn worker_arguments_and_render() {
    SERVICE.check(&["--help"], 0);
    SERVICE.check(&[], 2);
    SERVICE.check(&["bad"], 2);
    SERVICE.check(&["render", "--", "--token=refused"], 2);
    SERVICE.check(&["install", "--worker-id", WORKER], 2);
    SERVICE.check(&["render", "--token-file=fixture"], 2);
    SERVICE.check(
        &["install", "--token-file=fixture", "--worker-id=unknown"],
        2,
    );
    let result = SERVICE.check(
        &[
            "render",
            "--",
            "--worker-id",
            WORKER,
            "--token-file=fixture",
            "a & b<>",
        ],
        0,
    );
    assert!(result.plist.is_none() && result.launch.is_none());
}

#[test]
// worker_service.py: def render_plist(worker_args, *, home=None, python=None, env=None, which=shutil.which, repo_root=None)
fn worker_path_bytes() {
    use std::os::unix::ffi::OsStringExt;

    let home = FixtureDir::new("agiw-worker-path-");
    let binary = checkout_bin::binary("worker-service");
    let interpreter = python();
    let mut reference = Command::new(&interpreter);
    reference
        .args(["-I", "-B", "-c", SOURCE, ROOT, "worker_service"])
        .arg(checkout_root(Ok(binary.path().into())));
    symlink(&interpreter, home.0.join("python3")).unwrap();
    for name in ["node", "git"] {
        symlink("/usr/bin/true", home.0.join(name)).unwrap();
    }
    let args = [
        "render",
        "--",
        "--worker-id",
        WORKER,
        "--token-file=fixture",
    ];
    reference.args(args);
    let mut malformed = home.0.as_os_str().as_encoded_bytes().to_vec();
    malformed.extend_from_slice(b":/usr/bin/\xff");
    for path in [
        std::env::join_paths([interpreter.parent().unwrap(), &home.0]).unwrap(),
        std::ffi::OsString::from_vec(malformed),
    ] {
        let environment = |cmd: &mut Command| {
            let output = cmd
                .env_clear()
                .env("HOME", &home.0)
                .env("PATH", &path)
                .output()
                .unwrap();
            assert!(
                output.status.success() && output.stderr.is_empty(),
                "{output:?}"
            );
            let plist = String::from_utf8(output.stdout).unwrap();
            let (_, variables) = plist.split_once("<key>EnvironmentVariables</key>").unwrap();
            variables.split_once("</dict>").unwrap().0.to_owned()
        };
        let expected = environment(&mut reference);
        assert_eq!(
            environment(Command::new(binary.path()).args(args)),
            expected
        );
    }
}

#[test]
// worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
fn worker_install_and_load() {
    for status in [None, Some(0), Some(7)] {
        let home = FixtureDir::new("agiw-launch-");
        let fake = home.0.join("launchctl");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/invocation\"\nprintf 'fixture stdout\\n'\nprintf 'fixture stderr\\n' >&2\nexit {}\n",
                status.unwrap_or(1)
            ),
        )
        .unwrap();
        fs::set_permissions(fake, fs::Permissions::from_mode(0o700)).unwrap();
        let mut args = vec![
            "install",
            "--",
            "--worker-id",
            WORKER,
            "--token-file=fixture",
        ];
        if status.is_some() {
            args.insert(0, "--load");
        }
        let output = SERVICE.compare(&home.0, &args, if status == Some(7) { 2 } else { 0 }, None);
        assert!(output.plist.is_some());
        assert_eq!(
            output.launch,
            status.map(|_| format!(
                "bootstrap\ngui/{}\n{}\n",
                agiw_posix_sys::getuid(),
                plist_path(WORKER, &home.0).unwrap().display()
            ))
        );
    }
}

#[test]
// fleet_router_client.py: def main(argv=None)
fn router_inputs() {
    ROUTER.check(&["--help"], 0);
    ROUTER.check(&[], 2);
    ROUTER.check(&["--config", "missing", "--workload", "bad"], 2);
    let args = ["--config", "router.json", "--job-id", "sample"];
    ROUTER.check(&args, 2);
    for invalid in ["{", "{}", r#"{"jev_preanalysis":"bad"}"#] {
        let home = FixtureDir::new("agiw-config-");
        fs::write(home.0.join("router.json"), invalid).unwrap();
        ROUTER.compare(&home.0, &args, 2, None);
    }
}

#[test]
// fleet_router_client.py: def main(argv=None)
fn router_dispatch_without_judge() {
    let home = FixtureDir::new("agiw-router-");
    let file = home.0.join("fixture");
    fs::write(&file, [b'x'; 32]).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    let socket = listener();
    fs::write(
        home.0.join("router.json"),
        format!(
            r#"{{
        "jev_preanalysis":"off","workers":{{"{WORKER}":{{
            "url":"http://{}","model":"fixture","token_file":"fixture","job_timeout_s":3
        }}}}
    }}"#,
            socket.local_addr().unwrap()
        ),
    )
    .unwrap();
    let output = ROUTER.compare(
        &home.0,
        &["--config", "router.json", "--job-id", "sample"],
        0,
        Some(&socket),
    );
    assert!(std::str::from_utf8(&output.stdout)
        .unwrap()
        .contains("COMPLETED"));
}

#[test]
// worker_service.py: def main(argv=None)
fn generated_arguments() {
    let (mut rng, cases) = corpus(12);
    for _ in 0..cases {
        let text = format!("fixture-{:x}", rng.next_u64());
        match rng.below(4) {
            0 => SERVICE.check(&["render", "--worker-id", &text, "--token-file=fixture"], 2),
            1 => SERVICE.check(
                &[
                    "render",
                    "--worker-id",
                    WORKER,
                    "--token-file",
                    &format!("{text} & <é>"),
                ],
                0,
            ),
            2 => ROUTER.check(&["--config", "missing", "--job-id", &text], 2),
            _ => rng
                .choice(&[&SERVICE, &ROUTER])
                .check(&[&format!("--{text}")], 2),
        };
    }
}

struct Unconnected;

impl Transport for Unconnected {
    // eci_fast_check_adapter.py: def request(self, method, path, payload=None, *, optional=False, array=False)
    fn send(&self, _: u16, _: Duration, _: &[u8]) -> AdapterResult<Box<dyn Read>> {
        panic!("overflow must precede transport")
    }
}

#[test]
// inference_collect.py: def loopback_get(url, timeout=0.4, limit=1024 * 1024, *, strict=False)
fn oversized_socket_timeout() {
    let home = FixtureDir::new("agiw-timeout-");
    let socket = listener();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let timeout = 1e30;
    let expected = run(
        oracle(&home.0, "timeout"),
        &home.0,
        &[&url, &timeout.to_string()],
        None,
    );
    assert_eq!(expected.code, 0, "{expected:?}");
    let options = Value::object(vec![("timeout", Value::Float(timeout))]);
    let adapter = OpenAIAdapter::with_transport(
        &Value::string(&url),
        &Value::string("fixture"),
        &options,
        &Unconnected,
    )
    .unwrap();
    let error = adapter.request("GET", "/", None, false, false).unwrap_err();
    let probe = loopback_get_with(
        &url,
        timeout,
        1024,
        false,
        |_, _| -> io::Result<io::Cursor<Vec<u8>>> { panic!("overflow must precede transport") },
        || 0.0,
    )
    .unwrap_err();
    let actual = format!(
        "{} {}\n{} {}\n",
        error.code(),
        error.message,
        probe.code,
        probe.message.as_str().unwrap()
    );
    assert_eq!(actual.as_bytes(), expected.stdout);
}
