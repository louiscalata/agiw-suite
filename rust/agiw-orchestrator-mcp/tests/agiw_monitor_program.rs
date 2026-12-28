#[path = "agiw_monitor_program/app_layout.rs"]
mod app_layout;
mod checkout_bin;
#[path = "agiw_monitor_program/deleted.rs"]
mod deleted;
mod program_file;
pub mod suite_oracle;

use agiw_orchestrator_mcp::agiw_monitor::{finish, Program, Stop};
use agiw_orchestrator_mcp::eci_fast_check::values::{get, num, s};
use agiw_orchestrator_mcp::inference_collect::Outcome as Observation;
use agiw_orchestrator_mcp::json::{self, PyStr, Value};
use agiw_orchestrator_mcp::mem_guard_probes::LevelFile;
use agiw_orchestrator_mcp::model_control::{ControlError, Outcome};
use agiw_orchestrator_mcp::server::{
    handler, JobHost, Link, PeerFeed, Presence, Provider, Publisher, SampleContext, Services,
    SnapshotStore,
};
use agiw_orchestrator_mcp::{eci_job_host, http_client, peer_feed, process, server_peer_live};
use std::fs;
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, Oracle};
use Value::{Array, Bool, Null};

const ORACLE: &str = include_str!("agiw_monitor_program.pyfragment");
const WAIT: Duration = Duration::from_secs(6);

// server.py: def main()
fn run_monitor(binary: &Path, home: &Path, columns: usize, args: &[&str]) -> process::Outcome {
    let mut command = vec![binary.to_str().unwrap().to_owned()];
    command.extend(args.iter().map(|arg| (*arg).to_owned()));
    process::run(
        &command,
        Some(home),
        &[
            ("HOME".into(), home.to_str().unwrap().into()),
            ("TMPDIR".into(), home.to_str().unwrap().into()),
            ("COLUMNS".into(), columns.to_string()),
        ],
        WAIT,
    )
}

// server.py: def main()
fn compare_exit(binary: &Path, oracle: &mut Oracle, columns: usize, args: &[&str], code: usize) {
    let expected = oracle.ask(&Array(vec![
        s("early"),
        num(columns),
        Array(args.iter().copied().map(s).collect()),
    ]));
    let result = run_monitor(binary, &oracle.home, columns, args);
    let process::Output::Exited {
        code: Some(actual),
        stdout,
        stderr,
    } = result
    else {
        panic!("monitor failed for {args:?}: {result:?}");
    };
    assert_eq!(actual as usize, code, "{args:?}");
    assert_eq!(
        Array(vec![num(code), s(stdout), s(stderr)]),
        expected,
        "{args:?}"
    );
    assert!(!oracle
        .home
        .join(".local/state/inference-monitor/endpoint.json")
        .exists());
}

#[test]
// server.py: def main()
fn program_exits_before_observation() {
    let mut oracle = Oracle::new(ORACLE);
    let binary = checkout_bin::binary("agiw-monitor");
    let mut check = |columns, args: &[&str], code| {
        compare_exit(binary.path(), &mut oracle, columns, args, code)
    };
    check(48, &["--help"], 0);
    check(112, &["--help"], 0);
    check(80, &["-h"], 0);
    for args in [
        &["--port"][..],
        &["--parent-pid"],
        &["--config"],
        &["--check-jobs-config"],
        &["--parent-pid", "bad"],
        &["--port", "--l2-open"],
        &["--unknown"],
        &["--p"],
        &["--c"],
        &["--peer-link=no"],
        &["--publish-status=false"],
        &["--l2-open=1"],
        &["--durable-model-control=no"],
        &["--help=bad"],
        &["-x"],
        &["-h=bad"],
        &["extra"],
        &["--", "extra"],
        &["--config", "absent.json"],
    ] {
        check(80, args, 2);
    }
    for bad in [
        "",
        "-1",
        "65536",
        "bad",
        "1.5",
        "0__1",
        "0xff",
        "999999999999999999999",
    ] {
        check(80, &["--port", bad], 2);
    }
    let (mut rng, cases) = corpus(12);
    for _ in 0..cases {
        let width = 46 + rng.below(80);
        let value = 65536 + rng.below(1_000_000);
        let arg = match rng.below(3) {
            0 => format!("--port={value}"),
            1 => format!("--port=-{value}"),
            _ => format!("--unknown-{value}"),
        };
        check(width, &[&arg], 2);
    }
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    check(80, &["--port", &port], 1);
}

#[test]
// server.py: def main()
fn detached_monitor_reports_missing_checkout_before_binding() {
    let mut oracle = Oracle::new(ORACLE);
    let directory = oracle.home.canonicalize().unwrap();
    assert!(agiw_orchestrator_mcp::checkout::find_checkout(&directory).is_none());
    let detached = directory.join("agiw-monitor");
    program_file::copy_program(env!("CARGO_BIN_EXE_agiw-monitor"), &detached).unwrap();
    compare_exit(&detached, &mut oracle, 80, &["--help"], 0);
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    assert_eq!(
        run_monitor(&detached, &directory, 80, &["--port", &port]),
        process::Output::Exited {
            code: Some(1),
            stdout: String::new(),
            stderr: format!("AGIW checkout not found: no matching pyproject.toml and bundle_nisi.py in {} or its ancestors\n", directory.display()),
        }
    );
    assert!(!directory
        .join(".local/state/inference-monitor/endpoint.json")
        .try_exists()
        .unwrap());
}

#[test]
// server.py: def main()
fn startup_io_errors_match_python() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, cases) = corpus(16);
    let errors = [1, 2, 3, 4, 5, 9, 10, 13, 17, 20, 21, 22, 32];
    for errno in errors
        .into_iter()
        .chain((0..cases).map(|_| 1 + rng.below(100)))
    {
        let expected = oracle.ask(&Array(vec![s("error"), num(80), Array(vec![num(errno)])]));
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let result = Program {
            home: &oracle.home,
            columns: Some("80"),
            stdin: &mut io::empty(),
            stdout: &mut stdout,
            stderr: &mut stderr,
            stop: Some(Stop::default()),
        }
        .run::<Fixture>(&[], || Err(io::Error::from_raw_os_error(errno as i32)));
        let code = finish(result, &mut stderr);
        assert_eq!(
            Array(vec![
                num(code.into()),
                s(String::from_utf8(stdout).unwrap()),
                s(String::from_utf8(stderr).unwrap())
            ]),
            expected,
            "errno {errno}"
        );
    }
    let mut unwritable = io::Cursor::new(&mut [][..]);
    assert_eq!(
        finish(Err(io::Error::from_raw_os_error(32)), &mut unwritable),
        1
    );
}

#[derive(Clone)]
struct Fixture {
    home: PathBuf,
    gone: bool,
    trace: Arc<Mutex<Vec<Value>>>,
    port: Arc<AtomicU16>,
    sampled: mpsc::Sender<()>,
    stop: Arc<OnceLock<Arc<AtomicBool>>>,
}

impl Fixture {
    // server.py: def main()
    fn event(&self, value: Value) {
        self.trace.lock().expect("events").push(value);
    }

    // server.py: def write_endpoint(port, path=None)
    fn endpoint(&self) -> PathBuf {
        self.home
            .join(".local/state/inference-monitor/endpoint.json")
    }
}

impl Presence for Fixture {
    // server.py: def start_peer_link(store, report=None)
    fn link_failed(&self, _: &ControlError) -> Outcome<()> {
        Err(ControlError::exception(
            "RuntimeError",
            "unexpected peer link",
        ))
    }

    // server.py: def main()
    fn close(&self) {
        self.event(s("publisher.close"));
    }
}

impl PeerFeed for Fixture {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(&self, publish: bool, lan: bool, config: Option<&Path>) -> Outcome<Value> {
        assert_eq!(config, Some(self.home.join("config.json").as_path()));
        let options =
            peer_feed::link_options(publish, lan, config).map_err(server_peer_live::feed_error)?;
        assert_eq!(get(&options, "lanLink"), &Bool(false));
        self.event(Array(vec![s("peers"), options.clone()]));
        Ok(options)
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, _: &Value, port: Option<u16>) -> Outcome<Publisher> {
        self.port.store(port.unwrap(), Ordering::Release);
        Ok(Arc::new(self.clone()))
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String> {
        Err(ControlError::exception(
            "RuntimeError",
            "unexpected peer link",
        ))
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        &self.home
    }

    // server.py: def provide()
    fn mac_presence(&self, _: Option<Value>, _: &str) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, _: &str, _: &str, _: Provider) -> Outcome<Link> {
        Err(ControlError::exception(
            "RuntimeError",
            "unexpected peer link",
        ))
    }
}

impl handler::Repair for Fixture {
    // server.py: def do_GET(self)
    fn read(&self) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def do_POST(self)
    fn request_fix(&self, _: &str) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def do_POST(self)
    fn request_headless(&self, _: &str) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def shutdown(*_)
    fn cancel(&self) {
        self.event(s("repair.cancel"));
    }

    // server.py: def main()
    fn join(&self, timeout: Duration) {
        self.event(Array(vec![
            s("repair.join"),
            num(timeout.as_millis() as usize),
        ]));
    }
}

impl Services for Fixture {
    // server.py: def main()
    fn options(&self, _: &Arc<SnapshotStore>, l2_open: bool) -> handler::Options {
        self.event(Array(vec![s("server"), Bool(l2_open)]));
        let mut options = handler::Options::new(&self.home);
        options.repair = Some(Arc::new(self.clone()));
        options.jev = Some(Arc::new(|_| Null));
        options
    }

    // server.py: def open_check_jobs(path)
    fn open_host(&self, path: &Path) -> JobHost {
        self.event(s("jobs.open"));
        assert_eq!(path, self.home.join("jobs.json"));
        let host = (!self.gone).then(|| {
            eci_job_host::open_host(path, Some(Arc::new(|| Value::object(vec![])))).unwrap()
        });
        let routes = self.clone();
        let closing = self.clone();
        JobHost {
            available: host.as_ref().is_none_or(|h| h.engine().is_some()),
            routes: Arc::new(move |path, query| {
                let file = fs::read_to_string(routes.endpoint()).ok()?;
                let json::Parsed::Value(data) = json::loads(&file, json::LOADS) else {
                    return None;
                };
                if get(&data, "port") != &num(routes.port.load(Ordering::Acquire).into())
                    || get(&data, "pid") != &num(std::process::id() as usize)
                {
                    return None;
                }
                routes.event(s("get"));
                Some(match &host {
                    Some(h) => h.routes(&s(path), &s(query)).ok()?,
                    None => (200, Value::object(vec![("gate", s("closed"))])),
                })
            }),
            close: Box::new(move || closing.event(s("jobs.close"))),
        }
    }

    // server.py: def memory_guard(**options)
    fn guard(&self, _: LevelFile) -> Result<(), &'static str> {
        self.event(s("guard"));
        Ok(())
    }

    // server.py: def shutdown(*_)
    fn close_guard(&self) {
        self.event(s("guard.close"));
    }

    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn sampler(
        &self,
        context: SampleContext,
    ) -> impl FnOnce(&SnapshotStore) -> Observation<()> + Send + 'static {
        let fixture = self.clone();
        move |_| {
            assert!(context.auto.is_none() && context.publisher.is_some());
            assert!(context.server.upgrade().is_some());
            fixture.stop.set(context.stop).unwrap();
            fixture.event(s("sample"));
            let _ = fixture.sampled.send(());
            Ok(())
        }
    }

    // server.py: def fresh_route()
    fn route_read(&self) -> Observation<Value> {
        Ok(Null)
    }

    // server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
    fn install_read(&self, _: &Path) -> Value {
        Null
    }

    // server.py: def shutdown(*_)
    fn cancel_probe(&self) {
        assert!(self.stop.get().unwrap().load(Ordering::Acquire));
        self.event(s("probe.cancel"));
    }

    // server.py: def main()
    fn stop_probe(&self, timeout: Duration) {
        self.event(Array(vec![
            s("probe.stop"),
            num(timeout.as_millis() as usize),
        ]));
    }
}

struct Capture {
    bytes: Vec<u8>,
    fixture: Fixture,
    startup: Option<(mpsc::Receiver<()>, mpsc::Sender<u16>)>,
}

impl Write for Capture {
    // server.py: def main()
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    // server.py: def main()
    fn flush(&mut self) -> io::Result<()> {
        if let Some((sampled, ready)) = &self.startup {
            sampled.recv_timeout(WAIT).unwrap();
            let port = self.fixture.port.load(Ordering::Acquire);
            assert_ne!(port, 0);
            assert_eq!(
                self.bytes,
                format!("{{\"port\": {port}, \"pid\": {}}}\n", std::process::id()).as_bytes()
            );
            assert!(!self.fixture.endpoint().exists());
            self.fixture.event(s("port"));
            ready.send(port).unwrap();
        } else {
            self.fixture.event(s("status"));
        }
        Ok(())
    }
}

struct StopOnDrop(Stop);

impl Drop for StopOnDrop {
    // server.py: def shutdown(*_)
    fn drop(&mut self) {
        self.0.stop();
    }
}

// server.py: def main()
fn arguments(home: &Path, gone: bool) -> Vec<PyStr> {
    let mut args = vec![
        PyStr::from("--config"),
        PyStr::from(home.join("config.json").to_str().unwrap()),
        PyStr::from("--check-jobs-config"),
        PyStr::from(home.join("jobs.json").to_str().unwrap()),
    ];
    if gone {
        args.extend(["--parent-pid", "-1", "--publish-status", "--l2-open"].map(PyStr::from));
    }
    args
}

// server.py: def main()
fn expected(oracle: &mut Oracle, kind: &str) -> Value {
    let home = &oracle.home;
    fs::write(home.join("config.json"), "{").unwrap();
    fs::write(home.join("jobs.json"), "[]").unwrap();
    let answer = oracle.ask(&Array(vec![
        s(kind),
        num(80),
        Array(arguments(home, kind == "gone").into_iter().map(s).collect()),
    ]));
    fs::remove_file(
        oracle
            .home
            .join(".local/state/inference-monitor/endpoint.json"),
    )
    .unwrap();
    answer
}

// server.py: def main()
fn lifecycle(home: &Path, gone: bool, signals: bool) -> Value {
    let args = arguments(home, gone);
    let (sampled, started) = mpsc::channel();
    let (ready, bound) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let fixture = Arc::new(Fixture {
        home: home.to_owned(),
        gone,
        trace: Arc::default(),
        port: Arc::default(),
        sampled,
        stop: Arc::default(),
    });
    let stop = StopOnDrop(Stop::default());
    let manual = (!signals).then(|| stop.0.clone());
    let trace = fixture.trace.clone();
    let start = Instant::now();
    std::thread::Builder::new()
        .spawn(move || {
            let mut stdout = Capture {
                bytes: vec![],
                fixture: (*fixture).clone(),
                startup: Some((started, ready)),
            };
            let mut stderr = Capture {
                bytes: vec![],
                fixture: (*fixture).clone(),
                startup: None,
            };
            let code = Program {
                home: &fixture.home,
                columns: Some("80"),
                stdin: &mut io::empty(),
                stdout: &mut stdout,
                stderr: &mut stderr,
                stop: manual,
            }
            .run(&args, || Ok(fixture.clone()))
            .unwrap();
            drop(done.send((code, stderr.bytes)));
        })
        .unwrap();
    let port = bound.recv_timeout(WAIT).unwrap_or_else(|error| {
        let status = result
            .try_recv()
            .map(|(code, bytes)| (code, String::from_utf8_lossy(&bytes).into_owned()));
        panic!("monitor startup {error}: {status:?}")
    });
    let response = http_client::get(
        "127.0.0.1",
        &format!("127.0.0.1:{port}"),
        port,
        "/api/eci-jobs",
        &[],
        Duration::from_secs(3),
        4096,
    )
    .unwrap();
    if signals {
        fs::write(home.join("ready"), []).unwrap();
    } else if !gone {
        stop.0.stop();
    }
    let (code, stderr) = result.recv_timeout(WAIT).unwrap();
    if gone {
        assert!(start.elapsed() >= Duration::from_secs(2));
    }
    let events = trace.lock().expect("events").clone();
    Array(vec![
        num(code.into()),
        s(String::from_utf8(stderr).unwrap()),
        Array(events),
        Array(vec![
            num(response.status.into()),
            s(String::from_utf8(response.body).unwrap()),
        ]),
    ])
}

#[test]
// server.py: def shutdown(*_)
fn stop_after_loopback_get() {
    let mut oracle = Oracle::new(ORACLE);
    let answer = expected(&mut oracle, "stop");
    assert_eq!(lifecycle(&oracle.home, false, false), answer);
}

#[test]
// server.py: def watch_parent()
fn disappeared_parent_after_loopback_get() {
    let mut oracle = Oracle::new(ORACLE);
    let answer = expected(&mut oracle, "gone");
    assert_eq!(lifecycle(&oracle.home, true, false), answer);
}

#[test]
// server.py: def shutdown(*_)
fn signal_after_loopback_get() {
    if std::env::var_os("AGIW_MONITOR_SIGNAL_CHILD").is_some()
        && std::env::args_os().any(|arg| arg == "--exact")
    {
        let home = std::env::temp_dir();
        assert_eq!(
            home.canonicalize().unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        assert!(home
            .file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b"agiw-suite-"));
        let answer = lifecycle(&home, false, true);
        fs::write(
            home.join("result"),
            json::dumps(&answer, json::DUMPS_COMPACT),
        )
        .unwrap();
        return;
    }
    for (signal, kind) in [
        (agiw_posix_sys::SIGTERM, "term"),
        (agiw_posix_sys::SIGINT, "int"),
    ] {
        let mut oracle = Oracle::new(ORACLE);
        let answer = expected(&mut oracle, kind);
        let home = &oracle.home;
        let mut child = process::ChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "signal_after_loopback_get"])
                .env_clear()
                .env("HOME", home)
                .env("TMPDIR", home)
                .env("AGIW_MONITOR_SIGNAL_CHILD", "1")
                .current_dir(home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        let mut sent = false;
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(sent && status.success(), "{kind}: {status}");
                break;
            }
            assert!(start.elapsed() < WAIT + WAIT);
            if !sent && home.join("ready").exists() {
                agiw_posix_sys::kill(i32::try_from(child.0.id()).unwrap(), signal).unwrap();
                sent = true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let file = fs::read_to_string(home.join("result")).unwrap();
        let json::Parsed::Value(actual) = json::loads(&file, json::LOADS) else {
            panic!("missing result")
        };
        assert_eq!(actual, answer);
    }
}
