mod checkout;
pub mod l18;

use agiw_orchestrator_mcp::fleet_state::FleetError;
use agiw_orchestrator_mcp::json::{self, Value as J};
use agiw_orchestrator_mcp::windows_worker::{
    self as worker, Analysis, Handler, JobFailure, JobResult, Services, Worker,
};
use agiw_orchestrator_mcp::{argparse::Parsed, fleet, fleet_jev, python_str, urandom};
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCRIPT: &str = include_str!("windows_worker.pyfragment");
const ENDPOINT: &str = "http://127.0.0.1:9/v1/chat/completions";
const ID: &str = fleet::WORKERS[1];

struct Fake {
    case: J,
    nested: OnceLock<Weak<Handler>>,
    patch_timeout: OnceLock<J>,
}

// windows_worker.py: def _validate_job(self, job)
fn text<'a>(c: &'a J, key: &str) -> &'a str {
    let Some(J::String(s)) = c.get(key) else {
        panic!("string field {key}")
    };
    s.as_str().expect("UTF-8 fixture")
}

// windows_worker.py: def validate_bind(bind, allow_lan=False)
fn flag(c: &J, key: &str) -> bool {
    c.get(key) == Some(&J::Bool(true))
}

// windows_worker.py: def load_token(path)
fn integer(c: &J, key: &str) -> usize {
    let Some(J::Integer(s)) = c.get(key) else {
        panic!("integer")
    };
    s.parse().expect("number")
}

// windows_worker.py: def _validate_job(self, job)
fn raised(e: FleetError) -> J {
    J::object(vec![
        ("code", J::string(e.code)),
        ("message", J::string(e.message)),
    ])
}

impl Fake {
    // windows_worker.py: def __init__(self, worker_id, model, model_endpoint, receipt_dir, ...)
    fn new(case: &J) -> Self {
        Self {
            case: case.clone(),
            nested: OnceLock::new(),
            patch_timeout: OnceLock::new(),
        }
    }
}

impl Services for Fake {
    // windows_worker.py: def _git_commit()
    fn git(
        &self,
        args: &[&str],
        environment: (&str, &str),
        timeout: u64,
    ) -> io::Result<Option<String>> {
        assert_eq!(&args[..2], ["git", "-C"]);
        assert_eq!(Path::new(args[2]), checkout::root());
        assert_eq!(&args[3..], ["rev-parse", "HEAD"]);
        assert_eq!(environment, ("GIT_OPTIONAL_LOCKS", "0"));
        assert_eq!(timeout, 5);
        if flag(&self.case, "lookup_error") {
            return Err(io::Error::other("fixture"));
        }
        Ok(match self.case.get("git").or(self.case.get("commit")) {
            Some(J::String(s)) => Some(s.as_str().unwrap().to_owned()),
            _ => None,
        })
    }
    // windows_worker.py: def ready(self)
    fn probe(&self, base_url: &str) -> Option<J> {
        assert_eq!(base_url, "http://127.0.0.1:9");
        self.case.get("models").cloned()
    }
    // windows_worker.py: def run_job(self, job)
    fn execute(&self, program: &str, kwargs: &J) -> JobResult {
        assert_eq!(text(kwargs, "model"), "m");
        assert_eq!(text(kwargs, "model_endpoint"), ENDPOINT);
        if program != "repo-patch" {
            assert_eq!(text(kwargs, "source"), "agent");
            assert_eq!(text(kwargs, "mode"), "live");
        }
        if let Some(inner) = self.nested.get() {
            let handler = inner.upgrade().unwrap();
            let ready = handler.do_get("/v1/ready", Some("Bearer z"));
            assert!(flag(&ready.payload, "busy"));
            let mut body = text(&self.case, "body").as_bytes();
            let result = handler
                .do_post(
                    "/v1/jobs",
                    Some("Bearer z"),
                    Some(text(&self.case, "length")),
                    &mut body,
                )
                .unwrap();
            assert_eq!(result.code, 409);
            assert_eq!(text(&result.payload, "error"), "BUSY");
        }
        let reply = self.case.get("reply").unwrap();
        if reply == &J::string("raise") {
            Err(JobFailure {
                class: "RuntimeError",
                message: "no files: /private/data.txt".into(),
            })
        } else {
            Ok(reply.clone())
        }
    }
    // windows_worker.py: def run_job(self, job)
    fn repo_patch(&self, payload: &J, kwargs: &J, analysis: Option<&Analysis>) -> JobResult {
        assert!(payload.contains_key("repo"));
        assert!(kwargs.contains_key("max_tokens"));
        self.patch_timeout
            .set(kwargs.get("model_timeout_s").unwrap().clone())
            .unwrap();
        assert_eq!(
            analysis.is_some(),
            self.case.get("options").unwrap().contains_key("jev_task")
        );
        self.execute("repo-patch", kwargs)
    }
    // windows_worker.py: def run_job(self, job)
    fn jev(
        &self,
        request: agiw_orchestrator_mcp::fleet_jev_task::Invocation<'_>,
    ) -> agiw_orchestrator_mcp::process::SurrogateOutcome {
        assert_eq!(request.argv[1], "post");
        assert!(request.cwd.join("input.txt").is_file());
        agiw_orchestrator_mcp::process::SurrogateOutcome::Exited {
            code: Some(0),
            stdout: r#"{"status":"ok","verdict":"OK"}"#.into(),
            stderr: Default::default(),
        }
    }
    // windows_worker.py: def write_receipt(directory, receipt)
    fn system_time(&self) -> SystemTime {
        if flag(&self.case, "before_epoch") {
            UNIX_EPOCH - Duration::from_secs(86_400)
        } else {
            UNIX_EPOCH + Duration::from_secs(1000)
        }
    }
}

// windows_worker.py: def authorized(header, token)
fn basic(case: &J) -> J {
    let raw = format!(" {}\n", "z".repeat(integer(case, "size")));
    let loaded = worker::load_token_bytes(
        flag(case, "regular"),
        Some(integer(case, "mode") as u32),
        raw.as_bytes(),
    )
    .map(|b| J::integer(b.len() as i128))
    .unwrap_or_else(raised);
    let headers = [
        None,
        None,
        Some("Bearer z"),
        Some("bearer z"),
        Some("Bearer é"),
        Some("Bearer z "),
    ];
    let commit = worker::git_commit(checkout::root(), &Fake::new(case)).expect("git fixture");
    J::Array(vec![
        worker::validate_bind(case.get("bind").unwrap(), flag(case, "lan"))
            .map(J::string)
            .unwrap_or_else(raised),
        loaded,
        J::Bool(worker::authorized(headers[integer(case, "header")], b"z")),
        J::string(worker::safe_name(
            case.get("name").unwrap().as_pystr().unwrap(),
        )),
        commit.clone().map_or(J::Null, J::string),
        worker::resolve_commit(|| Ok(commit)),
    ])
}

// windows_worker.py: def do_POST(self)
fn http(worker: Worker, case: &J, services: &Fake) -> J {
    let handler = Arc::new(
        worker::create_server(
            worker,
            vec![b'z'],
            &J::string("localhost"),
            0,
            false,
            |_, _, h| Ok(h),
        )
        .unwrap(),
    );
    if case.contains_key("raw") {
        let mut output = Vec::new();
        handler
            .handle(text(case, "raw").as_bytes(), &mut output)
            .unwrap();
        let mut raw = String::from_utf8(output).unwrap();
        if let Some((_, rest)) = raw.split_once("\r\nDate: ") {
            let (date, _) = rest.split_once("\r\n").unwrap();
            assert_eq!(date.len(), 29);
            assert!(date.ends_with(" GMT"));
            raw = raw.replacen(date, "<date>", 1);
        }
        return J::string(raw);
    }
    if let Some(J::Array(requests)) = case.get("requests") {
        return J::Array(requests.iter().map(|r| connection(&handler, r)).collect());
    }
    if flag(case, "wire") {
        return wire_request(&handler, case);
    }
    if flag(case, "busy") {
        services.nested.set(Arc::downgrade(&handler)).unwrap();
    }
    let mut input = Cursor::new(text(case, "body").as_bytes());
    let path = text(case, "path");
    let header = flag(case, "authorized").then_some("Bearer z");
    let response = if text(case, "method") == "POST" {
        handler
            .do_post(path, header, Some(text(case, "length")), &mut input)
            .unwrap()
    } else {
        handler.do_get(path, header)
    };
    let mut bytes = vec![];
    response.send(&mut bytes).expect("response");
    if flag(case, "busy") {
        assert!(!flag(&handler.do_get("/v1/ready", header).payload, "busy"));
    }
    let mut report = response_fields(&bytes, Some(response.code));
    report.push(J::integer(input.position().into()));
    J::Array(report)
}

// CPython 3.13, Lib/socketserver.py: def process_request_thread(self, request, client_address)
fn connection(handler: &Handler, request: &J) -> J {
    let J::String(raw) = request else {
        panic!("HTTP request")
    };
    let (mut client, stream) = UnixStream::pair().unwrap();
    client.write_all(raw.as_str().unwrap().as_bytes()).unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    let socket = TcpStream::from(OwnedFd::from(stream.try_clone().unwrap()));
    let result = worker::Server::serve_request(socket, handler);
    let timeout = stream.read_timeout().unwrap();
    assert_eq!(stream.write_timeout().unwrap(), timeout);
    drop(stream);
    let mut bytes = vec![];
    client.read_to_end(&mut bytes).unwrap();
    J::Array(vec![
        J::Array(
            result
                .err()
                .into_iter()
                .map(|e| J::string(e.to_string()))
                .collect(),
        ),
        timeout.map_or(J::Null, |d| J::Float(d.as_secs_f64())),
        if bytes.is_empty() {
            J::Null
        } else {
            J::Array(response_fields(&bytes, None))
        },
    ])
}

// windows_worker.py: def _send(self, code, payload)
fn response_fields(bytes: &[u8], expected: Option<u16>) -> Vec<J> {
    let raw = std::str::from_utf8(bytes).unwrap();
    let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
    let code = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    if let Some(expected) = expected {
        assert_eq!(code, expected);
    }
    let mut report = vec![J::integer(code.into())];
    for line in headers.lines().skip(1) {
        let (key, value) = line.split_once(": ").unwrap();
        if !matches!(key, "Server" | "Date") {
            report.push(J::Array(vec![J::string(key), J::string(value)]));
        }
    }
    vec![J::Array(report), J::string(body)]
}

// windows_worker.py: def do_POST(self)
fn wire_request(handler: &Handler, case: &J) -> J {
    let auth = if flag(case, "authorized") {
        "Authorization: Bearer z\r\n"
    } else {
        ""
    };
    let headers = format!("POST {} HTTP/1.1\r\n{auth}Connection: close\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n", text(case, "path"), text(case, "length"));
    let interim = b"HTTP/1.1 100 Continue\r\n\r\n";
    if flag(case, "buffered") {
        let request = headers + text(case, "body");
        let mut output = vec![];
        handler.handle(request.as_bytes(), &mut output).unwrap();
        return J::Array(response_fields(output.strip_prefix(interim).unwrap(), None));
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback listener");
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).expect("loopback client");
    let (stream, _) = listener.accept().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    thread::scope(move |scope| {
        let server = scope.spawn(move || worker::Server::serve_request(stream, handler));
        client.write_all(headers.as_bytes()).unwrap();
        let mut response = vec![0; interim.len()];
        client.read_exact(&mut response).unwrap();
        assert_eq!(response, interim);
        if flag(case, "slow") {
            thread::sleep(Duration::from_secs(3));
        }
        client.write_all(text(case, "body").as_bytes()).unwrap();
        response.clear();
        client.read_to_end(&mut response).unwrap();
        server.join().expect("server thread").expect("request");
        J::Array(response_fields(&response, None))
    })
}

// windows_worker.py: def run_job(self, job)
fn job(case: &J) -> Result<J, FleetError> {
    let services = Arc::new(Fake::new(case));
    let worker = Worker::new(
        case.get("id").unwrap(),
        "m",
        text(case, "endpoint"),
        worker::WorkerPaths {
            root: checkout::root(),
            receipt_dir: Path::new(text(case, "dir")),
        },
        case.get("options").unwrap(),
        &J::Null,
        services.clone(),
    )?;
    if text(case, "op") == "http" {
        return Ok(http(worker, case, &services));
    }
    let request = case.get("job").unwrap();
    if flag(case, "publication_error") {
        let first = worker.run_job(request)?;
        assert_eq!(text(&first, "outcome"), "BLOCKED");
        assert_eq!(text(&first, "reason"), "RECEIPT_WRITE_FAILED");
        assert!(!first.contains_key("receiptPath"));
        let verdict = agiw_orchestrator_mcp::windows_worker_receipt_check::validate_job_receipt(
            checkout::root(),
            &first,
            ID,
            Some("m"),
            Some(text(request, "job_id")),
            first.get("finished_unix"),
        );
        assert!(flag(&verdict, "valid"), "{verdict:?}");
        let ready = worker.ready();
        assert_eq!(ready.get("busy"), Some(&J::Bool(false)));
        let second = worker.run_job(request)?;
        assert_eq!(second, first);
        return Ok(J::Array(vec![first, ready, second]));
    }
    let mut results = vec![
        worker.ready(),
        worker::validated_route(
            checkout::root(),
            request.get("route").unwrap_or(&J::Null),
            text(case, "id"),
            request.get("program"),
        )
        .unwrap_or_else(raised),
        worker
            .validate_repo_patch_job(request)
            .map(|_| J::Null)
            .unwrap_or_else(raised),
        worker
            .validate_job(request)
            .map(J::string)
            .unwrap_or_else(raised),
        worker
            .validate_job_route(request)
            .map(|(id, route)| J::Array(vec![J::string(id), route]))
            .unwrap_or_else(raised),
        worker.run_job(request).unwrap_or_else(raised),
    ];
    if let Some(timeout) = services.patch_timeout.get() {
        assert_eq!(results.last().unwrap().get("modelTimeoutS"), Some(timeout));
    }
    if let Some(J::String(path)) = results.last().unwrap().get("receiptPath") {
        let path = path.as_str().expect("UTF-8 fixture path");
        let bytes = fs::read_to_string(path).expect("published");
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        fs::remove_file(path).unwrap();
        results.push(J::Array(vec![J::string(bytes), J::integer(mode.into())]));
    }
    Ok(J::Array(results))
}

struct FakeServer;

impl worker::Serve for FakeServer {
    // windows_worker.py: def main(argv=None)
    fn port(&self) -> u16 {
        0
    }
    // windows_worker.py: def main(argv=None)
    fn serve_forever(self) {}
}

// windows_worker.py: def main(argv=None)
fn cli_args(case: &J) -> Vec<String> {
    let Some(J::Array(args)) = case.get("args") else {
        panic!("args")
    };
    args.iter()
        .map(|a| match a {
            J::String(s) => s.as_str().unwrap().to_owned(),
            _ => panic!("string"),
        })
        .collect()
}

// windows_worker.py: def main(argv=None)
fn cli(case: &J) -> J {
    let (mut out, mut err) = (vec![], vec![]);
    let code = worker::main(
        &cli_args(case),
        worker::Context {
            root: checkout::root(),
            prog: "worker",
            columns: Some("80"),
            env: &J::Null,
            services: Arc::new(Fake::new(case)),
            stdout: &mut out,
            stderr: &mut err,
        },
        |_| match case.get("load_error").and_then(J::as_str) {
            Some(kind) => Err(FleetError {
                code: match kind {
                    "exit" => "CALLEDPROCESSERROR",
                    "timeout" => "TIMEOUTEXPIRED",
                    _ => panic!("unknown load failure"),
                },
                message: "fixture subprocess details".into(),
            }),
            None => Ok(vec![b'z']),
        },
        |host, port, handler| {
            if host == "127.x" || (flag(case, "resolve") && host == "::1") {
                worker::Server::listen(host, port, handler)?;
            }
            Ok(FakeServer)
        },
    );
    J::Array(vec![
        J::integer(code.into()),
        J::string(String::from_utf8(out).unwrap()),
        J::string(String::from_utf8(err).unwrap()),
    ])
}

// windows_worker.py: def run_job(self, job)
fn compare(cases: &[J]) {
    for (index, (case, expected)) in cases.iter().zip(l18::oracle(SCRIPT, cases)).enumerate() {
        let actual = match text(case, "op") {
            "basic" => basic(case),
            "cli" => cli(case),
            _ => job(case).unwrap_or_else(raised),
        };
        assert_eq!(actual, expected, "case {index}");
    }
}

#[test]
// windows_worker.py: def validate_bind(bind, allow_lan=False)
fn startup() {
    let (mut seed, count) = l18::fuzz();
    let mut cases = vec![];
    let binds = [
        J::Null,
        J::Bool(true),
        J::string(""),
        J::string("0.0.0.0"),
        J::string("127."),
        J::string("::1"),
        J::string("localhost"),
        J::string("127.0.0.1"),
    ];
    for i in 0..count + 16 {
        let mut choose = |n: usize| {
            if i < 16 {
                i % n
            } else {
                l18::next(&mut seed) as usize % n
            }
        };
        let name = match choose(4) {
            0 => String::new(),
            1 => "a/😀.b\t".into(),
            2 => "abc_+3.-".repeat(30),
            _ => format!("{}.", choose(123456)),
        };
        let size = if i < 16 {
            [0, 31, 32, 33, 4094, 4095, 4096, 4097][i % 8]
        } else {
            choose(4100)
        };
        cases.push(J::object(vec![
            ("op", J::string("basic")),
            ("name", J::string(name)),
            ("size", J::integer(size as i128)),
            (
                "mode",
                J::integer(if i < 8 || choose(3) > 0 { 0o600 } else { 0o644 }),
            ),
            ("regular", J::Bool(i < 8 || choose(5) > 0)),
            (
                "git",
                J::string(format!("{}\n", "a".repeat(39 + choose(3)))),
            ),
            ("header", J::integer(choose(6) as i128)),
            ("bind", binds[choose(binds.len())].clone()),
            ("lan", J::Bool(i >= 8 && choose(2) == 1)),
        ]));
    }
    let mut named = cases[0].clone();
    named.set(
        "name",
        json::loads_with_message(r#""a\ud800b\udfff""#).unwrap(),
    );
    cases.push(named);
    for (name, lan) in [
        (r#""127.\ud800""#, false),
        (r#""host\ud800""#, true),
        (r#""host\ud800""#, false),
    ] {
        let mut bind = cases[0].clone();
        bind.set("bind", json::loads_with_message(name).unwrap());
        bind.set("lan", J::Bool(lan));
        cases.push(bind);
    }
    compare(&cases);
}

// windows_worker.py: def _validate_job(self, job)
fn sample_job() -> J {
    let route = J::object(vec![
        ("preanalysis", J::string("local")),
        ("worker", J::string(ID)),
        ("reason", J::string("strict-local")),
    ]);
    J::object(vec![
        ("job_id", J::string("unit /😀")),
        ("program", J::string(worker::PROGRAMS[0])),
        ("route", route),
    ])
}

// windows_worker.py: def run_job(self, job)
fn sample_reply() -> J {
    J::object(vec![
        (
            "report",
            J::object(vec![
                ("runId", J::string("a".repeat(36))),
                ("reportStored", J::Bool(true)),
                ("outcome", J::string("COMPLETED")),
                ("storedReportSha256", J::string("b".repeat(64))),
                ("code", J::string(" ok\n")),
            ]),
        ),
        ("reportPath", J::string("saved.json")),
        ("authorEvidence", J::Array(vec![])),
        ("childExitCode", J::integer(0)),
    ])
}

// windows_worker.py: def __init__(self, worker_id, model, model_endpoint, receipt_dir, ...)
fn fixture(dir: &Path) -> J {
    J::object(vec![
        ("op", J::string("job")),
        ("id", J::string(ID)),
        ("endpoint", J::string(ENDPOINT)),
        ("dir", J::string(dir.to_str().unwrap())),
        ("commit", J::string("a".repeat(40))),
        ("models", J::Array(vec![J::string("m")])),
        ("options", J::object(vec![])),
        ("job", sample_job()),
        ("reply", sample_reply()),
    ])
}

// windows_worker.py: def _validate_repo_patch_job(self, job)
fn repo_payload() -> J {
    J::object(vec![
        ("repo", J::string("github.com/example/sample")),
        ("commit", J::string("a".repeat(40))),
        ("allowlist", J::Array(vec![J::string("file.txt")])),
        ("task", J::string("Update file")),
        ("max_diff_bytes", J::integer(4096)),
    ])
}

// windows_worker.py: def _validate_repo_patch_job(self, job)
fn bracketed_repo_job() -> J {
    let mut job = sample_job();
    job.set("program", J::string("repo-patch"));
    job.set(
        "payload",
        J::object(vec![("repo", J::string("https://[github.com]/o/n"))]),
    );
    job
}

// windows_worker.py: def _validated_route(route, worker_id, program)
fn jev_route() -> J {
    let program = J::string(worker::PROGRAMS[0]);
    let response = J::object(vec![
        ("model", J::string(fleet_jev::JEV_MODEL)),
        (
            "answers",
            J::object(vec![
                ("plan", J::object(vec![("choice", J::string("direct"))])),
                ("underspecified", J::object(vec![("noul", J::Float(0.1))])),
            ]),
        ),
    ]);
    let mut jev = fleet_jev::summary(&response).unwrap();
    jev.set("response", response);
    jev.set(
        "request",
        J::object(vec![
            (
                "state",
                fleet_jev::task_state(checkout::root(), &program).unwrap(),
            ),
            ("questions", fleet_jev::plan_questions()),
        ]),
    );
    J::object(vec![
        ("worker", J::string(ID)),
        ("preanalysis", J::string("jev")),
        ("reason", J::string("jev-preanalyzed")),
        ("jev", jev),
    ])
}

#[test]
fn every_worker_accepts_a_chat_job_over_its_startup_mode() {
    let temp = l18::Temp(urandom::mkdtemp("worker-mode-").unwrap());
    for id in fleet::WORKERS {
        let worker = Worker::new(
            &J::string(id),
            "m",
            ENDPOINT,
            worker::WorkerPaths {
                root: checkout::root(),
                receipt_dir: &temp.0,
            },
            &J::object(vec![("request_mode", J::string("completion-grammar"))]),
            &J::Null,
            Arc::new(Fake::new(&fixture(&temp.0))),
        )
        .unwrap();
        let mut request = sample_job();
        let mut route = request.get("route").unwrap().clone();
        route.set("worker", J::string(id));
        request.set("route", route);
        request.set("program", J::string("tiny-arithmetic.mjs"));
        request.set("request_mode", J::string("chat"));
        let receipt = worker.run_job(&request).unwrap();
        assert_eq!(text(&receipt, "outcome"), "COMPLETED", "{id}");
        assert_eq!(text(&receipt, "requestMode"), "chat", "{id}");
    }
}

#[test]
fn repo_patch_timeout_precedence() {
    let temp = l18::Temp(urandom::mkdtemp("worker-timeout-").unwrap());
    let lane = "monterey-mac-pro";
    for (id, configured, job_timeout, payload_timeout, expected) in [
        ("m5-macbook-pro", None, None, None, 600),
        ("dual-gpu-pc", None, None, Some(120), 120),
        ("dual-gpu-pc", Some(300), None, Some(1), 300),
        (lane, None, None, Some(120), 840),
        (lane, Some(30), None, Some(120), 30),
        (lane, Some(20), Some(10), Some(120), 10),
    ] {
        let mut case = fixture(&temp.0);
        case.set("id", J::string(id));
        let mut request = sample_job();
        let mut route = request.get("route").unwrap().clone();
        route.set("worker", J::string(id));
        request.set("route", route);
        request.set("program", J::string("repo-patch"));
        let mut payload = repo_payload();
        if let Some(t) = payload_timeout {
            payload.set("timeout_seconds", J::integer(t));
        }
        request.set("payload", payload);
        if let Some(t) = configured {
            case.set(
                "options",
                J::object(vec![("model_timeout_s", J::integer(t))]),
            );
        }
        if let Some(t) = job_timeout {
            request.set("model_timeout_s", J::integer(t));
        }
        case.set("job", request);
        let J::Array(ref results) = job(&case).unwrap() else {
            panic!()
        };
        let advertised = configured.or((id == lane).then_some(840)).map(J::integer);
        assert_eq!(results[0].get("model_timeout_s"), advertised.as_ref());
        assert_eq!(
            results[5].get("modelTimeoutS"),
            Some(&J::integer(expected)),
            "{id}"
        );
    }
}

#[test]
// windows_worker.py: def run_job(self, job)
fn execution() {
    let temp = l18::Temp(urandom::mkdtemp("worker-job-").expect("mkdtemp"));
    let dir = temp.0.join("receipts");
    let analyzer = temp.0.join("fixture");
    fs::write(&analyzer, b"").unwrap();
    let (mut seed, count) = l18::fuzz();
    let mut cases = vec![];
    for i in 0..count + 32 {
        let mut c = fixture(&dir);
        let mut job = sample_job();
        let mut reply = sample_reply();
        let mut opts = J::object(vec![]);
        let which = if i < 32 {
            i
        } else {
            l18::next(&mut seed) as usize % 32
        };
        let mut pick = |n: u64| l18::next(&mut seed) % n;
        if matches!(which, 0 | 2 | 3 | 4 | 6 | 8 | 19 | 29) {
            opts.set("jev_task", J::string(analyzer.to_str().unwrap()));
        }
        match which {
            0 => {}
            1 => job.set("route", jev_route()),
            2 => reply = J::string("raise"),
            3 => reply.set("reportStored", J::Bool(false)),
            4 => reply = J::Null,
            5 => job.set("job_id", J::string("x".repeat(201))),
            6..=8 => {
                job.set("program", J::string("repo-patch"));
                if which != 7 {
                    job.set("payload", repo_payload());
                }
                if which == 8 {
                    job.set("model_timeout_s", J::integer(10));
                }
                reply.set("artifact", J::string("diff"));
                reply.set("git_stderr", J::string("fixture"));
                reply.set("patch", J::object(vec![("maxTokens", J::integer(333))]));
            }
            9 => job.set("program", J::string("unknown")),
            10 => job.set("route", J::Null),
            11 => job.set("model_timeout_s", J::Float(0.25)),
            12 => job.set("max_tokens", J::integer(5000)),
            13 => job.set("response_format", J::string("text")),
            14 => job.set("request_mode", J::string("batch")),
            15 => job.set("disable_thinking", J::integer(2)),
            16 => job.set("disable_thinking", J::integer(1)),
            17 => job.set("model_timeout_s", J::Float(20.3)),
            18 => job.set("max_tokens", J::integer(16 + pick(4081) as i128)),
            19 => job.set("request_mode", J::string("completion-grammar")),
            20 => {
                opts.set("model_timeout_s", J::integer(12));
                job.set("model_timeout_s", J::Null);
            }
            21 => c.set("commit", J::Null),
            22 => c.set("models", J::Null),
            23 => c.set("models", J::string("m")),
            24 => {
                let mut r = job.get("route").unwrap().clone();
                r.set("extra", J::Bool(false));
                job.set("route", r);
            }
            25 => {
                let mut r = reply.get("report").unwrap().clone();
                r.set("outcome", J::string("FAILED"));
                reply.set("report", r);
            }
            26 => {
                let mut r = reply.get("report").unwrap().clone();
                r.set("outcome", J::string("invalid"));
                reply.set("report", r);
            }
            27 => job.set("job_id", J::string("é".repeat(80 + pick(120) as usize))),
            28 => {
                job.set("program", J::string("repo-patch"));
                job.set("payload", J::object(vec![]));
            }
            29 => {
                job.set("program", J::string(worker::PROGRAMS[pick(3) as usize]));
                job.set("response_format", J::string("json-schema"));
            }
            30 => {
                opts.set("disable_thinking", J::Bool(true));
                opts.set("max_tokens", J::integer(512));
            }
            _ => reply = J::string("raise"),
        }
        if i >= 32 {
            let key = [
                "model_timeout_s",
                "disable_thinking",
                "max_tokens",
                "request_mode",
                "response_format",
            ][pick(5) as usize];
            let v = match pick(5) {
                0 => J::Null,
                1 => J::Bool(pick(2) == 0),
                2 => J::Float(pick(900) as f64 + 0.5),
                3 => J::string("chat"),
                _ => J::integer(pick(5000) as i128),
            };
            job.set(key, v);
        }
        c.set("job", job);
        c.set("reply", reply);
        c.set("options", opts);
        cases.push(c);
    }
    for model in ["m", "other"] {
        let mut case = fixture(&dir);
        let mut job = sample_job();
        job.set("expected_model", J::string(model));
        case.set("job", job);
        cases.push(case);
    }
    let mut boundary = fixture(&dir);
    let mut job = sample_job();
    job.set(
        "job_id",
        json::loads_with_message(&format!(r#""{}\ud800""#, "a".repeat(199))).unwrap(),
    );
    boundary.set("job", job);
    cases.push(boundary);
    let mut bracketed = fixture(&dir);
    bracketed.set("job", bracketed_repo_job());
    cases.push(bracketed);
    let mut lookup = fixture(&dir);
    lookup.set("lookup_error", J::Bool(true));
    cases.push(lookup);
    let blocked = temp.0.join("not-a-directory");
    fs::write(&blocked, b"").unwrap();
    let mut publication = fixture(&blocked);
    publication.set("publication_error", J::Bool(true));
    cases.push(publication);
    let mut unknown = fixture(&temp.0);
    unknown.set("id", json::loads_with_message(r#""worker\ud800""#).unwrap());
    cases.push(unknown);
    compare(&cases);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
// windows_worker.py: def write_receipt(directory, receipt)
fn failed_rename_clears_unpublished_path_and_temporary_file() {
    let temp = l18::Temp(urandom::mkdtemp("worker-rename-").unwrap());
    let mut case = fixture(&temp.0);
    let job = case.get("job").unwrap();
    let name = worker::safe_name(text(job, "job_id"));
    let time = Fake::new(&case).time_ns();
    let collision = temp.0.join(format!("{name}-{time}.json"));
    fs::create_dir(&collision).unwrap();
    case.set("publication_error", J::Bool(true));
    compare(&[case]);
    assert!(collision.is_dir());
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
}

// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn raw_request(request: &str) {
    let temp = l18::Temp(urandom::mkdtemp("worker-raw-").unwrap());
    let mut case = fixture(&temp.0);
    case.set("op", J::string("http"));
    case.set("raw", J::string(request));
    compare(&[case]);
}

#[test]
// CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
fn raw_unsupported_method() {
    raw_request("PUT /v1/ready HTTP/1.1\r\n\r\n");
}

#[test]
// CPython 3.13, Lib/http/server.py: def parse_request(self)
fn raw_malformed_line() {
    raw_request("HELLO\r\n\r\n");
}

#[test]
// CPython 3.13, Lib/http/server.py: def handle_one_request(self)
fn raw_error_responses() {
    let temp = l18::Temp(urandom::mkdtemp("worker-errors-").unwrap());
    let cases = [
        "HEAD /v1/ready HTTP/1.1\r\n\r\n".to_owned(),
        "POST /v1/jobs\r\n".to_owned(),
        "GET / BAD\r\n".to_owned(),
        "GET / HTTP/2.0\r\n".to_owned(),
        format!("GET /{} HTTP/1.1\r\n", "x".repeat(65536)),
        format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "x".repeat(65536)),
        format!("GET / HTTP/1.1\r\n{}\r\n", "A: b\r\n".repeat(100)),
        "GET /v1/ready HTTP/1.1\r\n\r\n".to_owned(),
    ]
    .map(|request| {
        let mut case = fixture(&temp.0);
        case.set("op", J::string("http"));
        case.set("raw", J::string(request));
        case
    });
    compare(&cases);
}

#[test]
// windows_worker.py: def do_GET(self)
fn raw_explicit_http09() {
    raw_request("GET /v1/ready HTTP/0.9\r\n\r\n");
    raw_request("GET /v1/ready HTTP/0.9\r\nAuthorization: Bearer z\r\n\r\n");
}

#[test]
// windows_worker.py: def main(argv=None)
fn raw_bad_bind() {
    let mut args = REQUIRED.to_vec();
    args.extend(["--bind", "127.x"]);
    compare(&[J::object(vec![
        ("op", J::string("cli")),
        ("args", J::Array(args.into_iter().map(J::string).collect())),
    ])]);
}

#[test]
// windows_worker.py: def do_POST(self)
fn requests() {
    let temp = l18::Temp(urandom::mkdtemp("worker-http-").expect("mkdtemp"));
    let mut cases = vec![];
    let (mut seed, count) = l18::fuzz();
    for i in 0..count + 16 {
        let mut c = fixture(&temp.0);
        let which = if i < 16 {
            i
        } else {
            l18::next(&mut seed) as usize % 16
        };
        let get = which < 3;
        let path = if matches!(which, 2 | 4) {
            "/other"
        } else if get {
            "/v1/ready"
        } else {
            "/v1/jobs"
        };
        let body = match which {
            8 => "{".into(),
            9 => r#"{"a":1,"a":2}"#.into(),
            10 => "NaN".into(),
            11 => "[]".into(),
            12 => "{}".into(),
            13 => "x".repeat(worker::BODY_LIMIT + 3),
            _ => json::dumps(&sample_job(), json::DUMPS_COMPACT),
        };
        let length = match which {
            5 => "invalid".into(),
            6 => "0".into(),
            7 => "-1".into(),
            _ if i >= 16 => (l18::next(&mut seed) % 200).to_string(),
            _ => body.len().to_string(),
        };
        c.set("op", J::string("http"));
        c.set("method", J::string(if get { "GET" } else { "POST" }));
        c.set("authorized", J::Bool(!matches!(which, 1 | 3)));
        c.set("path", J::string(path));
        c.set("body", J::string(body));
        c.set("length", J::string(length));
        c.set("busy", J::Bool(i == 15));
        cases.push(c);
    }
    compare(&cases);
}

// windows_worker.py: def do_POST(self)
fn post_cases(dir: &Path, buffered: bool) -> [J; 2] {
    let mut slow = fixture(dir);
    let body = json::dumps(&sample_job(), json::DUMPS_COMPACT);
    slow.set("op", J::string("http"));
    slow.set("method", J::string("POST"));
    slow.set("path", J::string("/v1/jobs"));
    slow.set("authorized", J::Bool(true));
    slow.set("wire", J::Bool(true));
    slow.set("buffered", J::Bool(buffered));
    slow.set("slow", J::Bool(!buffered));
    slow.set("length", J::string(body.len().to_string()));
    slow.set("body", J::string(body));
    let mut reject = slow.clone();
    reject.set("authorized", J::Bool(false));
    reject.set("slow", J::Bool(false));
    reject.set("body", J::string(""));
    [slow, reject]
}

#[test]
// windows_worker.py: def do_POST(self)
fn buffered_post_and_reject() {
    let temp = l18::Temp(urandom::mkdtemp("worker-request-").expect("mkdtemp"));
    compare(&post_cases(&temp.0, true));
}

#[test]
// windows_worker.py: def do_POST(self)
fn receipt_failure_returns_blocked_and_keeps_serving() {
    let temp = l18::Temp(urandom::mkdtemp("worker-failure-").expect("mkdtemp"));
    let blocked = temp.0.join("not-a-directory");
    fs::write(&blocked, b"").unwrap();
    let (mut seed, count) = l18::fuzz();
    let mut cases = vec![];
    for i in 0..=count + 1 {
        let mut case = fixture(&blocked);
        let mut job = sample_job();
        if i == count + 1 {
            job = bracketed_repo_job();
        } else if i != 0 {
            let value = l18::next(&mut seed);
            job.set("job_id", J::string(format!("job-{value}")));
            job.set("program", J::string(worker::PROGRAMS[value as usize % 3]));
            if value & 1 != 0 {
                case.set("reply", J::string("raise"));
            }
            if value & 2 != 0 {
                case.set("dir", J::string(blocked.join("nested").to_str().unwrap()));
            }
        }
        let body = json::dumps(&job, json::DUMPS_COMPACT);
        let post = J::string(format!(
            "POST /v1/jobs HTTP/1.1\r\nAuthorization: Bearer z\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let ready = J::string("GET /v1/ready HTTP/1.1\r\nAuthorization: Bearer z\r\n\r\n");
        case.set("op", J::string("http"));
        case.set("requests", J::Array(vec![post.clone(), ready, post]));
        cases.push(case);
    }
    compare(&cases);
}

#[test]
// windows_worker.py: def _reject(self, code, payload)
fn rejection_times_out_reads_and_writes() {
    let temp = l18::Temp(urandom::mkdtemp("worker-timeout-").expect("mkdtemp"));
    let mut case = fixture(&temp.0);
    case.set("op", J::string("http"));
    let mut requests = vec![
        J::string("POST /v1/jobs HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc"),
        J::string("POST /other HTTP/1.1\r\nAuthorization: Bearer z\r\n\r\n"),
        J::string("POST /v1/jobs HTTP/1.1\r\nAuthorization: Bearer z\r\nContent-Length: x\r\n\r\n"),
        J::string("POST /v1/jobs HTTP/1.1\r\nAuthorization: Bearer z\r\nContent-Length: 0\r\n\r\n"),
    ];
    let (mut seed, count) = l18::fuzz();
    for _ in 0..count {
        let length = l18::next(&mut seed) as usize % (worker::BODY_LIMIT * 2);
        let body = "x".repeat(length.min(64));
        requests.push(J::string(format!(
            "POST /v1/jobs HTTP/1.1\r\nContent-Length: {length}\r\n\r\n{body}"
        )));
    }
    case.set("requests", J::Array(requests));
    compare(&[case]);
}

#[test]
// windows_worker.py: def do_POST(self)
fn slow_body_and_rejected_drain() {
    let temp = l18::Temp(urandom::mkdtemp("worker-loopback-").expect("mkdtemp"));
    compare(&post_cases(&temp.0, false));
}

const REQUIRED: [&str; 8] = [
    "--worker-id",
    ID,
    "--model",
    "m",
    "--model-endpoint",
    ENDPOINT,
    "--token-file",
    "fixture",
];

#[test]
// windows_worker.py: def main(argv=None)
fn receipt_default_preserves_checkout_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let temp = l18::Temp(urandom::mkdtemp("worker-default-").expect("mkdtemp"));
    let (mut seed, count) = l18::fuzz();
    let mut cases = Vec::new();
    for i in 0..count + 3 {
        let byte = if i < 3 {
            0xff
        } else {
            0x80 | l18::next(&mut seed) as u8
        };
        let root = temp.0.join(OsStr::from_bytes(&[b'x', byte]));
        let args: &[&str] = match i {
            1 => &["--help"],
            2 => &[],
            _ => &REQUIRED,
        };
        cases.push(J::object(vec![
            ("op", J::string("receipt_default")),
            ("root", J::String(python_str::fsdecode(root.as_os_str()))),
            ("args", J::Array(args.iter().map(J::string).collect())),
        ]));
    }
    for (case, expected) in cases.iter().zip(l18::oracle(SCRIPT, &cases)) {
        let root = python_str::fsencode(case.get("root").unwrap().as_pystr().unwrap()).unwrap();
        let parsed =
            worker::parser(Path::new(&root), "worker").parse_args(&cli_args(case), Some("80"));
        let (path, code, out, err) = match parsed {
            Parsed::Namespace(args) => (
                J::string(args["receipt_dir"].as_pystr().unwrap()),
                0,
                String::new(),
                String::new(),
            ),
            Parsed::Exit {
                code,
                stdout,
                stderr,
            } => (J::Null, code, stdout, stderr),
        };
        assert_eq!(
            J::Array(vec![
                path,
                J::integer(code.into()),
                J::string(out),
                J::string(err)
            ]),
            expected
        );
    }
}

#[test]
// windows_worker.py: def main(argv=None)
fn keychain_exit_and_timeout_emit_blocked_json() {
    let cases = ["exit", "timeout"].map(|kind| {
        J::object(vec![
            ("op", J::string("cli")),
            (
                "args",
                J::Array(REQUIRED.into_iter().map(J::string).collect()),
            ),
            ("load_error", J::string(kind)),
        ])
    });
    for (case, expected) in cases.iter().zip(l18::oracle(SCRIPT, &cases)) {
        assert_eq!(cli(case), expected);
        assert_eq!(
            expected,
            J::Array(vec![
                J::integer(2),
                J::string("{\"outcome\": \"BLOCKED\", \"reason\": \"KEYCHAIN_READ_FAILED\"}\n"),
                J::string(""),
            ])
        );
    }
}

#[test]
// windows_worker.py: def main(argv=None)
fn command() {
    let temp = l18::Temp(urandom::mkdtemp("worker-cli-").expect("mkdtemp"));
    let mut regular = REQUIRED.to_vec();
    regular.extend(["--receipt-dir", temp.0.to_str().unwrap()]);
    let mut cases = vec![];
    for args in [
        vec![],
        vec!["--help"],
        vec!["--bad"],
        vec!["--max-tokens", "bad"],
        regular.clone(),
        [regular.clone(), vec!["--bind", "0.0.0.0"]].concat(),
        [regular.clone(), vec!["--worker-id", ""]].concat(),
        [regular.clone(), vec!["--worker-id", "other"]].concat(),
        [
            regular.clone(),
            vec!["--disable-thinking", "--max-tokens", "3"],
        ]
        .concat(),
        [regular.clone(), vec!["--model-timeout-s", "0"]].concat(),
        [regular.clone(), vec!["--response-format", "x"]].concat(),
        [regular.clone(), vec!["--request-mode", "x"]].concat(),
        [
            regular,
            vec![
                "--jev-task",
                "off",
                "--response-format",
                "json-object",
                "--request-mode",
                "chat",
            ],
        ]
        .concat(),
    ] {
        cases.push(J::object(vec![
            ("op", J::string("cli")),
            ("args", J::Array(args.into_iter().map(J::string).collect())),
        ]));
    }
    compare(&cases);
}

#[test]
// windows_worker.py: def ready(self)
fn ready_before_epoch() {
    let temp = l18::Temp(urandom::mkdtemp("worker-clock-").unwrap());
    let mut cases = vec![];
    for before in [true, false] {
        let mut case = fixture(&temp.0);
        case.set("before_epoch", J::Bool(before));
        case.set("commit", J::Null);
        case.set("models", J::Array(vec![]));
        let mut ready = case.clone();
        ready.set("op", J::string("http"));
        ready.set(
            "requests",
            J::Array(vec![J::string(
                "GET /v1/ready HTTP/1.1\r\nAuthorization: Bearer z\r\n\r\n",
            )]),
        );
        cases.extend([ready, case]);
    }
    compare(&cases);
}

#[test]
// windows_worker.py: def create_server(worker, token, bind="127.0.0.1", port=0, allow_lan=False)
fn ipv4_listener_address_family() {
    let cases = ["127.0.0.1", "::1"].map(|bind| {
        let args = [REQUIRED.as_slice(), &["--bind", bind]].concat();
        J::object(vec![
            ("op", J::string("cli")),
            ("args", J::Array(args.into_iter().map(J::string).collect())),
            ("resolve", J::Bool(true)),
        ])
    });
    compare(&cases);
}
