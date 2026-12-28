pub mod suite_oracle;

use agiw_orchestrator_mcp::fleet::{ROUTER_CONFIG, WORKERS};
use agiw_orchestrator_mcp::fleet_local_pilot::PROGRAMS;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::sha256::hexdigest;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use agiw_orchestrator_mcp::windows_worker::BODY_LIMIT;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use suite_oracle::oracle_io::{child::Process, python, Oracle};
use suite_oracle::{corpus, soup, Cleanup};

const WAIT: Duration = Duration::from_secs(10);
const SCRIPT: &str = include_str!("fleet_worker_live.pyfragment");
const AUTH: &str = "Bearer fixture-only-0123456789-abcdefghijklmnop";
const MODELS: &str = r#"{"data":[{"id":"fixture"}]}"#;

// windows_worker.py: def main(argv=None)
fn fixture() -> Cleanup {
    let home = Cleanup(mkdtemp("worker-live-").unwrap().canonicalize().unwrap());
    let root = &home.0;
    let pilot = root.join("preview-pilot");
    fs::create_dir_all(pilot.join("empty-home")).unwrap();
    fs::write(root.join("pyproject.toml"), "[project]\nname = \"agiw\"\n").unwrap();
    fs::write(root.join("bundle_nisi.py"), "").unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_fleet-worker"),
        root.join("fleet-worker"),
    )
    .unwrap();
    let config = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        (
            "workers",
            Value::Array(WORKERS.iter().map(Value::string).collect()),
        ),
    ]);
    fs::write(
        root.join(ROUTER_CONFIG),
        json::dumps(&config, json::DUMPS_COMPACT),
    )
    .unwrap();
    fs::write(
        pilot.join("program-tasks.json"),
        r#"{"tasks":{"tiny-arithmetic.mjs":{"acceptanceCriteria":["fixture criterion"]}}}"#,
    )
    .unwrap();
    symlink(python(), root.join("python3")).unwrap();
    for name in ["git", "node", "jev-task", "analyzer.py"] {
        let path = root.join(name);
        fs::write(&path, format!("#!{}/python3 -I\n{SCRIPT}", root.display())).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let token = root.join("fixture");
    fs::write(&token, format!("  {}\n", &AUTH[7..])).unwrap();
    fs::set_permissions(token, fs::Permissions::from_mode(0o600)).unwrap();
    home
}

// windows_worker.py: def main(argv=None)
fn start(root: &Path, rust: bool, endpoint: u16, extra: &[&str]) -> (Process, Value) {
    let mut cmd = if rust {
        Command::new(root.join("fleet-worker"))
    } else {
        let mut cmd = Command::new(python());
        cmd.args([
            "-I",
            "-u",
            "-B",
            "-c",
            SCRIPT,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ]);
        cmd
    };
    let mut process = Process::spawn(
        cmd.env_clear()
            .current_dir(root)
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("PATH", root)
            .env("AGIW_GIT", root.join("git"))
            .env("AGIW_NODE", root.join("node"))
            .env("AGIW_JEV_TASK", root.join("analyzer.py"))
            .env("AGIW_JEV_TASK_TIMEOUT", "1")
            .args([
                "--worker-id",
                WORKERS[0],
                "--model",
                "fixture",
                "--token-file",
                "fixture",
                "--model-endpoint",
                &format!("http://127.0.0.1:{endpoint}/v1/chat/completions"),
                "--disable-thinking",
                "--response-format",
                "json-object",
                "--max-tokens",
                "72",
            ])
            .args(extra),
    );
    let stdout = process.child.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = tx.send(result);
    });
    let line = rx.recv_timeout(WAIT).unwrap().unwrap();
    let message = if line.is_empty() {
        Value::Null
    } else {
        json::loads_with_message(&line).unwrap()
    };
    (process, message)
}

// windows_worker.py: def main(argv=None)
fn wait(process: &mut Process) -> ExitStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = process.child.0.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}

// windows_worker.py: def main(argv=None)
fn terminate(process: &mut Process) {
    let pid = i32::try_from(process.child.0.id()).unwrap();
    assert!(pid > 0 && process.child.0.try_wait().unwrap().is_none());
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGTERM).unwrap();
    assert_eq!(wait(process).signal(), Some(agiw_posix_sys::SIGTERM));
}

// windows_worker.py: def create_server(worker, token, bind="127.0.0.1", port=0, allow_lan=False)
fn server(root: &Path, rust: bool, endpoint: u16, extra: &[&str]) -> (Process, u16) {
    for _ in 0..32 {
        let (mut process, ready) = start(root, rust, endpoint, extra);
        if ready == Value::Null {
            process.fail("missing startup response");
        }
        assert_eq!(ready.get("worker_id"), Some(&Value::string(WORKERS[0])));
        assert_eq!(ready.get("bind"), Some(&Value::string("127.0.0.1")));
        let Some(Value::Integer(port)) = ready.get("port") else {
            panic!("port")
        };
        let port = port.parse().unwrap();
        if port >= 40000 {
            return (process, port);
        }
        terminate(&mut process);
    }
    panic!("no high ephemeral port")
}

// fleet_local_pilot.py: def get(url)
fn model() -> (TcpListener, u16) {
    (0..32)
        .find_map(|_| {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            (port >= 40000).then_some((listener, port))
        })
        .unwrap()
}

// fleet_local_pilot.py: def get(url)
fn incoming(model: &TcpListener, route: &str) -> TcpStream {
    let (stream, body) = request(model, route);
    if route.starts_with("POST ") {
        assert_eq!(body, b"{}");
    }
    stream
}

// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn request(model: &TcpListener, route: &str) -> (TcpStream, Vec<u8>) {
    let deadline = Instant::now() + WAIT;
    let mut stream = loop {
        match model.accept() {
            Ok((stream, address)) => {
                assert!(address.ip().is_loopback());
                break stream;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("model {route}: {e}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    let mut input = BufReader::new(&mut stream);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    assert!(line.starts_with(&format!("{route} HTTP/")));
    let mut length = 0;
    for _ in 0..100 {
        line.clear();
        input.read_line(&mut line).unwrap();
        if line == "\r\n" {
            assert!(length <= 4 * 1024 * 1024);
            let mut body = vec![0; length];
            input.read_exact(&mut body).unwrap();
            return (stream, body);
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
        assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
    }
    panic!("missing header terminator")
}

// fleet_local_pilot.py: def get(url)
fn reply(mut stream: TcpStream, json: &str) {
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{json}", json.len()).unwrap();
}

// windows_worker.py: def do_POST(self)
fn send(port: u16, route: &str, auth: &str, length: &str, body: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    write!(stream, "{route} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").unwrap();
    stream.write_all(body).unwrap();
    stream
}

// windows_worker.py: def _send(self, code, payload)
fn response(stream: TcpStream, code: u16) -> Value {
    let mut raw = String::new();
    stream.take(128 * 1024).read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with(&format!("HTTP/1.1 {code} ")), "{head}");
    assert!(head.contains(&format!("Content-Length: {}", body.len())));
    json::loads_with_message(body).unwrap()
}

// windows_worker.py: def _validate_job(self, job)
fn job() -> Value {
    Value::object(vec![
        ("job_id", Value::string("one /job")),
        ("program", Value::string(PROGRAMS[1])),
        ("model_timeout_s", Value::integer(3)),
        (
            "route",
            Value::object(vec![
                ("worker", Value::string(WORKERS[0])),
                ("preanalysis", Value::string("local")),
                ("reason", Value::string("strict-local")),
            ]),
        ),
    ])
}

// windows_worker.py: def do_POST(self)
fn submit(port: u16, job: &Value) -> TcpStream {
    let body = json::dumps(job, json::DUMPS_COMPACT);
    send(
        port,
        "POST /v1/jobs",
        AUTH,
        &body.len().to_string(),
        body.as_bytes(),
    )
}

// windows_worker.py: def ready(self)
fn ready(port: u16, model: &TcpListener, busy: bool) -> Value {
    let stream = send(port, "GET /v1/ready", AUTH, "0", b"");
    reply(incoming(model, "GET /health"), r#"{"status":"ok"}"#);
    reply(incoming(model, "GET /v1/models"), MODELS);
    let mut data = response(stream, 200);
    assert_eq!(data.get("busy"), Some(&Value::Bool(busy)));
    assert_eq!(data.get("model_ready"), Some(&Value::Bool(true)));
    assert_eq!(data.get("commit"), Some(&Value::string("a".repeat(40))));
    assert!(matches!(data.get("observed_at"), Some(Value::Float(_))));
    data.set("observed_at", Value::Null);
    data
}

// windows_worker.py: def write_receipt(directory, receipt)
fn receipt(root: &Path, stream: TcpStream) -> Value {
    let mut data = response(stream, 200);
    let path = Path::new(data.get("receiptPath").unwrap().as_str().unwrap());
    assert_eq!(
        path.parent().unwrap(),
        root.join("preview-pilot/worker-receipts")
    );
    assert!(path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("one__job-"));
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let stored = fs::read_to_string(path).unwrap();
    assert!(!stored.contains(&AUTH[7..]));
    assert_eq!(
        stored,
        json::dumps(&data, json::DUMPS_DEFAULT_SORTED) + "\n"
    );
    assert!(!fs::read_dir(root)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("agiw-jev-")));
    for key in ["started_unix", "finished_unix"] {
        assert!(matches!(data.get(key), Some(Value::Float(_))));
        data.set(key, Value::Null);
    }
    data.set("receiptPath", Value::Null);
    data
}

// windows_worker.py: def run_job(self, job)
fn run(port: u16, root: &Path, model: &TcpListener, code: &str) -> Vec<Value> {
    let mut results = vec![ready(port, model, false)];
    let worker = submit(port, &job());
    reply(incoming(model, "GET /health"), r#"{"status":"ok"}"#);
    reply(incoming(model, "GET /v1/models"), MODELS);
    reply(
        incoming(model, "GET /slots"),
        r#"[{"is_processing":false}]"#,
    );
    let request = incoming(model, "POST /v1/chat/completions");
    if code == "OK" {
        results.push(ready(port, model, true));
        results.push(response(submit(port, &job()), 409));
    }
    let outcome = if code == "FAILED" {
        "FAILED"
    } else {
        "COMPLETED"
    };
    reply(
        request,
        &format!(r#"{{"outcome":"{outcome}","code":"{code}"}}"#),
    );
    let data = receipt(root, worker);
    assert_eq!(data.get("outcome"), Some(&Value::string(outcome)));
    assert_eq!(data.get("reportStored"), Some(&Value::Bool(true)));
    let post = data.get("jevPost");
    let (key, expected) = match code {
        "ERROR" => ("errorCode", "JEV_UNAVAILABLE"),
        "DELAY" => ("errorCode", "JEV_TIMEOUT"),
        "FAILED" => ("verdict", "FLAGGED"),
        "OFF" => {
            assert!(post.is_none());
            results.push(data);
            return results;
        }
        _ => ("verdict", "READY"),
    };
    assert_eq!(post.unwrap().get(key), Some(&Value::string(expected)));
    results.push(data);
    results
}

#[test]
// windows_worker.py: def main(argv=None)
fn startup_failures() {
    let home = fixture();
    let (_model, endpoint) = model();
    let root = &home.0;
    for (name, bytes, mode) in [
        ("short", 31, 0o600),
        ("large", 4097, 0o600),
        ("loose", 40, 0o644),
    ] {
        let path = root.join(name);
        fs::write(&path, vec![b'x'; bytes]).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    symlink("fixture", root.join("linked")).unwrap();
    for (extra, code) in [
        (["--port", "65536"], 1),
        (["--port", "-1"], 1),
        (["--port", "invalid"], 2),
        (["--model-endpoint", "invalid"], 1),
        (["--response-format", "invalid"], 2),
    ] {
        for rust in [false, true] {
            let (mut process, message) = start(root, rust, endpoint, &extra);
            assert_eq!(wait(&mut process).code(), Some(code));
            assert_eq!(message, Value::Null);
        }
    }
    for extra in [
        ["--bind", ""],
        ["--bind", "0.0.0.0"],
        ["--token-file", "missing"],
        ["--token-file", "short"],
        ["--token-file", "large"],
        ["--token-file", "loose"],
        ["--token-file", "linked"],
        ["--worker-id", "unregistered"],
        ["--model-timeout-s", "901"],
        ["--max-tokens", "4097"],
    ] {
        let [expected, actual] = [false, true].map(|rust| {
            let (mut process, message) = start(root, rust, endpoint, &extra);
            assert_eq!(wait(&mut process).code(), Some(2));
            assert_eq!(message.get("outcome"), Some(&Value::string("BLOCKED")));
            message
        });
        assert_eq!(actual, expected, "{extra:?}");
    }
}

#[test]
// windows_worker.py: def do_POST(self)
fn refusals_and_limits() {
    let home = fixture();
    let (_model, endpoint) = model();
    let (mut oracle, py) = server(&home.0, false, endpoint, &[]);
    let (mut program, rs) = server(&home.0, true, endpoint, &[]);
    let compare = |route: &str, auth: &str, length: &str, body: &[u8], status| {
        let [expected, actual] =
            [py, rs].map(|port| response(send(port, route, auth, length, body), status));
        assert_eq!(actual, expected);
    };
    let jobs = "POST /v1/jobs";
    compare("GET /v1/ready", "", "0", b"", 401);
    compare("GET /other", AUTH, "0", b"", 404);
    compare(jobs, "Bearer wrong", "2", b"{}", 401);
    compare("POST /other", AUTH, "2", b"{}", 404);
    compare(jobs, AUTH, "invalid", b"", 400);
    compare(jobs, AUTH, "-1", b"", 413);
    compare(jobs, AUTH, "0", b"", 413);
    let limit = vec![b' '; BODY_LIMIT];
    compare(jobs, AUTH, &BODY_LIMIT.to_string(), &limit, 400);
    compare(jobs, AUTH, &(BODY_LIMIT + 1).to_string(), &limit, 413);
    for body in [
        b"[".as_slice(),
        b"\xff",
        b"null",
        b"{}",
        b"{\"a\":1,\"a\":2}",
        b"{\"x\":NaN}",
    ] {
        compare(jobs, AUTH, &body.len().to_string(), body, 400);
    }
    for (key, value) in [
        ("job_id", Value::string("x".repeat(201))),
        ("program", Value::string("unknown")),
        ("route", Value::Null),
        ("model_timeout_s", Value::integer(0)),
        ("max_tokens", Value::integer(4097)),
        ("request_mode", Value::string("unknown")),
        ("disable_thinking", Value::string("yes")),
        ("program", Value::string("repo-patch")),
    ] {
        let mut input = job();
        input.set(key, value);
        input.set("payload", Value::object(vec![]));
        let [expected, actual] = [py, rs].map(|port| response(submit(port, &input), 400));
        assert_eq!(actual, expected);
    }
    let (mut rng, count) = corpus(32);
    for _ in 0..count {
        let body = format!("!{}", soup(&mut rng, 150));
        compare(jobs, AUTH, &body.len().to_string(), body.as_bytes(), 400);
        let mut input = job();
        input.set("program", Value::string(format!("!{}", soup(&mut rng, 50))));
        input.set("job_id", Value::string(soup(&mut rng, 220)));
        let [expected, actual] = [py, rs].map(|port| response(submit(port, &input), 400));
        assert_eq!(actual, expected);
    }
    assert!(!home.0.join("preview-pilot/worker-receipts").exists());
    terminate(&mut oracle);
    terminate(&mut program);
}

#[test]
// windows_worker.py: def run_job(self, job)
fn preview_jobs() {
    let home = fixture();
    let (model, endpoint) = model();
    let root = &home.0;
    for (extra, codes) in [
        (&[][..], &["OK", "FAILED", "ERROR", "DELAY"][..]),
        (&["--jev-task", "auto"][..], &["OK"][..]),
        (&["--jev-task", "off"][..], &["OFF"][..]),
    ] {
        let (mut oracle, py) = server(root, false, endpoint, extra);
        let (mut program, rs) = server(root, true, endpoint, extra);
        for code in codes {
            let [expected, actual] = [py, rs].map(|port| run(port, root, &model, code));
            assert_eq!(actual, expected, "{code}");
        }
        let [expected, actual] = [py, rs].map(|port| {
            let stream = submit(port, &job());
            reply(incoming(&model, "GET /health"), r#"{"status":"ok"}"#);
            reply(incoming(&model, "GET /v1/models"), r#"{"data":[]}"#);
            let data = receipt(root, stream);
            assert_eq!(data.get("outcome"), Some(&Value::string("BLOCKED")));
            assert_eq!(
                data.get("failure"),
                Some(&Value::string("RefusedError: MODEL_NOT_VERIFIED"))
            );
            data
        });
        assert_eq!(actual, expected);
        terminate(&mut oracle);
        terminate(&mut program);
    }
}

// windows_worker.py: def _validate_repo_patch_job(self, job)
fn patch_job(root: &Path) -> Value {
    let mut init = Oracle::new(
        Command::new(python())
            .args(["-I", "-B", "-c", SCRIPT, "init-source"])
            .env_clear()
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(root),
    );
    let commit = init.read();
    init.finish();
    assert_eq!(commit.trim().len(), 40);
    let mut input = job();
    input.set("program", Value::string("repo-patch"));
    input.set(
        "payload",
        Value::object(vec![
            ("repo", Value::string("github.com/example/fixture")),
            ("commit", Value::string(commit.trim())),
            ("allowlist", Value::Array(vec![Value::string("a")])),
            ("task", Value::string("change a")),
            ("max_diff_bytes", Value::integer(4096)),
            ("timeout_seconds", Value::integer(8)),
        ]),
    );
    input
}

// windows_worker.py: def run_job(self, job)
fn patch_result(
    root: &Path,
    port: u16,
    model: &TcpListener,
    input: &Value,
    store: &str,
) -> Vec<Value> {
    let worker = submit(port, input);
    let (stream, body) = request(model, "POST /v1/chat/completions");
    let prompt = json::loads_with_message(std::str::from_utf8(&body).unwrap()).unwrap();
    let custom = input.contains_key("max_tokens");
    assert_eq!(prompt.get("model"), Some(&Value::string("fixture")));
    assert_eq!(
        prompt.get("max_tokens"),
        Some(&Value::integer(if custom { 321 } else { 72 }))
    );
    assert_eq!(prompt.contains_key("chat_template_kwargs"), !custom);
    assert!(!prompt.contains_key("response_format"));
    reply(
        stream,
        r#"{"choices":[{"message":{"content":"{\"files\":{\"a\":\"new\\n\"}}"},"finish_reason":"stop"}]}"#,
    );
    let mut data = receipt(root, worker);
    assert!(!root.join("pre-id").exists());
    assert_eq!(fs::read(root.join("source/a")).unwrap(), b"old\n");
    if store == "collision" {
        assert_eq!(data.get("outcome"), Some(&Value::string("BLOCKED")));
        assert_eq!(data.get("reportStored"), Some(&Value::Bool(false)));
        assert!(data
            .get("failure")
            .and_then(Value::as_str)
            .unwrap()
            .starts_with("FileExistsError:"));
        return vec![prompt, data];
    }
    assert_eq!(data.get("outcome"), Some(&Value::string("COMPLETED")));
    assert_eq!(data.get("reportStored"), Some(&Value::Bool(true)));
    let id = data.get("runId").unwrap().as_str().unwrap();
    let path = root.join(store).join(format!("repo-patch-{id}.json"));
    assert_eq!(
        data.get("reportPath").and_then(Value::as_str),
        path.to_str()
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let raw = fs::read_to_string(path).unwrap();
    assert_eq!(
        data.get("reportSha256"),
        Some(&Value::string(hexdigest(raw.as_bytes())))
    );
    let mut report = json::loads_with_message(&raw).unwrap();
    assert_eq!(report.get("runId"), data.get("runId"));
    assert_eq!(
        report.get("diff"),
        data.get("artifact").unwrap().get("content")
    );
    for (phase, key, value) in [
        ("jevPre", "plan", "replace old"),
        ("jevPost", "verdict", "READY"),
    ] {
        let record = report.get(phase).unwrap();
        if custom {
            assert_eq!(record.get("stage"), Some(&Value::string("no_analyzer")));
        } else {
            assert_eq!(record.get(key), Some(&Value::string(value)));
        }
    }
    report.set("runId", Value::Null);
    for key in ["runId", "reportPath", "reportSha256"] {
        data.set(key, Value::Null);
    }
    vec![prompt, data, report]
}

#[test]
// windows_worker.py: def run_job(self, job)
fn repo_patch_jobs() {
    let home = fixture();
    let root = &home.0;
    let (model, endpoint) = model();
    let job = patch_job(root);
    fs::write(root.join("collision"), "").unwrap();
    for (store, extra) in [
        ("preview-pilot/report-store", &[][..]),
        (
            "reports",
            &["--report-store", "reports", "--jev-task", "off"][..],
        ),
        ("collision", &["--report-store", "collision"][..]),
    ] {
        let mut input = job.clone();
        if store == "reports" {
            input.set("max_tokens", Value::integer(321));
            input.set("disable_thinking", Value::Bool(false));
        }
        let [expected, actual] = [false, true].map(|rust| {
            let (mut process, port) = server(root, rust, endpoint, extra);
            let mut refused = input.clone();
            let mut payload = input.get("payload").unwrap().clone();
            payload.set("repo", Value::string(root.join("source").to_str().unwrap()));
            refused.set("payload", payload);
            let error = response(submit(port, &refused), 400);
            assert_eq!(error.get("error"), Some(&Value::string("REPO_REFUSED")));
            let result = patch_result(root, port, &model, &input, store);
            terminate(&mut process);
            (error, result)
        });
        assert_eq!(actual, expected, "{store}");
    }
}

#[test]
// windows_worker.py: def run_job(self, job)
fn receipt_write_error() {
    let home = fixture();
    let (model, endpoint) = model();
    fs::write(home.0.join("blocked"), b"").unwrap();
    let extra = ["--receipt-dir", "blocked"];
    let (mut oracle, py) = server(&home.0, false, endpoint, &extra);
    let (mut program, rs) = server(&home.0, true, endpoint, &extra);
    let [expected, actual] = [py, rs].map(|port| {
        ["first", "second"].map(|id| {
            let mut input = job();
            input.set("job_id", Value::string(id));
            let stream = submit(port, &input);
            reply(incoming(&model, "GET /health"), r#"{"status":"ok"}"#);
            reply(incoming(&model, "GET /v1/models"), r#"{"data":[]}"#);
            let mut blocked = response(stream, 200);
            assert_eq!(blocked.get("job_id"), input.get("job_id"));
            assert_eq!(blocked.get("outcome"), Some(&Value::string("BLOCKED")));
            assert_eq!(
                blocked.get("reason"),
                Some(&Value::string("RECEIPT_WRITE_FAILED"))
            );
            assert!(!blocked.contains_key("receiptPath"));
            for key in ["started_unix", "finished_unix"] {
                assert!(matches!(blocked.get(key), Some(Value::Float(_))));
                blocked.set(key, Value::Null);
            }
            (blocked, ready(port, &model, false))
        })
    });
    assert_eq!(actual, expected);
    terminate(&mut oracle);
    terminate(&mut program);
}

#[test]
// windows_worker.py: def run_job(self, job)
fn setup_error_releases_slot() {
    let home = fixture();
    let (model, endpoint) = model();
    let (mut oracle, py) = server(&home.0, false, endpoint, &[]);
    let (mut program, rs) = server(&home.0, true, endpoint, &[]);
    let config = home.0.join(ROUTER_CONFIG);
    let saved = fs::read(&config).unwrap();
    let mut input = job();
    input.set("model_timeout_s", Value::Null);
    fs::remove_file(&config).unwrap();
    for port in [py, rs] {
        assert_eq!(submit(port, &input).read(&mut [0]).unwrap(), 0);
    }
    assert!(!home.0.join("preview-pilot/worker-receipts").exists());
    fs::write(config, saved).unwrap();
    let [expected, actual] = [py, rs].map(|port| run(port, &home.0, &model, "OK"));
    assert_eq!(actual, expected);
    terminate(&mut oracle);
    terminate(&mut program);
}

#[test]
// windows_worker.py: def ready(self)
fn model_timeout_and_fallback() {
    let home = fixture();
    let (model, endpoint) = model();
    let (mut oracle, py) = server(&home.0, false, endpoint, &[]);
    let (mut program, rs) = server(&home.0, true, endpoint, &[]);
    let [expected, actual] = [py, rs].map(|port| {
        let stream = send(port, "GET /v1/ready", AUTH, "0", b"");
        reply(incoming(&model, "GET /health"), r#"{"status":"ok"}"#);
        let stalled = incoming(&model, "GET /v1/models");
        let fallback = incoming(&model, "GET /api/v0/models");
        drop(stalled);
        reply(
            fallback,
            r#"{"data":[{"id":"fixture","state":"unloaded"}]}"#,
        );
        let mut data = response(stream, 200);
        assert_eq!(data.get("models"), Some(&Value::Array(vec![])));
        assert_eq!(data.get("model_ready"), Some(&Value::Bool(false)));
        data.set("observed_at", Value::Null);
        data
    });
    assert_eq!(actual, expected);
    terminate(&mut oracle);
    terminate(&mut program);
}
