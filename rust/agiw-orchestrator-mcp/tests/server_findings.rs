pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    agiw_monitor::{finish, Program, Stop},
    eci_fast_check::values::{num, s},
    inference_collect::Outcome as Observation,
    json::Value::{self, Array, Bool, Null},
    mem_guard_probes::LevelFile,
    model_control::{ControlError, Outcome},
    peer_link as p,
    process::ChildGuard,
    server::{
        bring_up_link,
        cli::{native_capability_with_tail, read_native_capability},
        handler, write_endpoint, JobHost, Link, PeerFeed, Presence, Provider, Publisher,
        SampleContext, Services, SnapshotStore,
    },
    server_peer_live::link_error,
};
use std::{
    fs,
    io::{self, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex, OnceLock, Weak},
    thread,
    time::{Duration, Instant},
};
use suite_oracle::{corpus, Oracle};

const SCRIPT: &str = include_str!("server_findings.pyfragment");
const NODE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

#[derive(Default)]
struct Fixture {
    state: PathBuf,
    failure: Option<p::Error>,
    reports: Mutex<Vec<Value>>,
    guard_closed: Mutex<usize>,
    server: OnceLock<Weak<handler::MonitorServer>>,
}

impl Presence for Fixture {
    // server.py: def start_peer_link(store, report=None)
    fn link_failed(&self, error: &ControlError) -> Outcome<()> {
        self.reports.lock().expect("reports").push(s(error.class));
        Ok(())
    }

    // server.py: def main()
    fn close(&self) {}
}

impl PeerFeed for Fixture {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(&self, _: bool, _: bool, _: Option<&Path>) -> Outcome<Value> {
        Ok(Value::object(vec![("lanLink", Bool(false))]))
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, _: &Value, _: Option<u16>) -> Outcome<Publisher> {
        Err(ControlError::exception("RuntimeError", "disabled"))
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String> {
        Ok("fixture".into())
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        &self.state
    }

    // server.py: def provide()
    fn mac_presence(&self, _: Option<Value>, _: &str) -> Outcome<Value> {
        unreachable!()
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, _: &str, _: &str, _: Provider) -> Outcome<Link> {
        Err(link_error(self.failure.as_ref().unwrap()))
    }
}

#[test]
// server.py: def start_peer_link(store, report=None)
fn peer_live_6() {
    let mut oracle = Oracle::new(SCRIPT);
    let state = oracle.home.join("rust");
    p::storage::write_private(&state.join("identity.json"), "{").unwrap();
    let mut got = vec![];
    let mut want = vec![];
    for code in [
        "IDENTITYDAMAGED",
        "TIMEOUTEXPIRED",
        "SUBPROCESSERROR",
        "CALLEDPROCESSERROR",
        "LOOSESECRET",
        "PERMISSIONERROR",
        "VALUEERROR",
        "OSERROR",
        "FILENOTFOUNDERROR",
        "RUNTIMEERROR",
        "GAIERROR",
        "TIMEOUTERROR",
        "EOFERROR",
        "UNSUPPORTEDOPERATION",
        "LOOKUPERROR",
    ] {
        let error = if code == "IDENTITYDAMAGED" {
            p::storage::load_identity(&state).unwrap_err()
        } else {
            p::Error::new(code, "fixture")
        };
        assert_eq!(error.code, code);
        let fixture = Arc::new(Fixture {
            state: state.clone(),
            failure: Some(error),
            ..Fixture::default()
        });
        let mut stderr = Vec::new();
        let link = bring_up_link(
            fixture.clone(),
            Arc::new(SnapshotStore::new()),
            Some(fixture.as_ref()),
            &mut stderr,
        );
        let reports = fixture.reports.lock().expect("reports").clone();
        got.push(Array(vec![
            s(String::from_utf8(stderr).unwrap()),
            Array(reports),
            Bool(link.is_some()),
        ]));
        want.push(oracle.ask(&Array(vec![s("failure"), s(code)])));
    }
    assert_eq!(got, want);
}

impl Services for Fixture {
    // server.py: def main()
    fn options(&self, _: &Arc<SnapshotStore>, _: bool) -> handler::Options {
        let mut options = handler::Options::new(&self.state);
        options.jev = Some(Arc::new(|_| Null));
        options
    }

    // server.py: def open_check_jobs(path)
    fn open_host(&self, _: &Path) -> JobHost {
        unreachable!()
    }

    // server.py: def memory_guard(**options)
    fn guard(&self, _: LevelFile) -> Result<(), &'static str> {
        Ok(())
    }

    // server.py: def shutdown(*_)
    fn close_guard(&self) {
        *self.guard_closed.lock().expect("guard") += 1;
    }

    // server.py: def main()
    fn sampler(
        &self,
        context: SampleContext,
    ) -> impl FnOnce(&SnapshotStore) -> Observation<()> + Send + 'static {
        self.server.set(context.server).unwrap();
        |_| Ok(())
    }

    // server.py: def fresh_route()
    fn route_read(&self) -> Observation<Value> {
        unreachable!()
    }

    // server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
    fn install_read(&self, _: &Path) -> Value {
        unreachable!()
    }

    // server.py: def shutdown(*_)
    fn cancel_probe(&self) {}

    // server.py: def main()
    fn stop_probe(&self, _: Duration) {}
}

// server.py: def main()
fn closed_pipe() -> io::PipeWriter {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    writer
}

// server.py: def main()
fn python_exit(home: &Path) -> (u8, String) {
    let err = home.join("stderr");
    let mut child = ChildGuard(
        Command::new(suite_oracle::oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                SCRIPT,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .arg(home)
            .arg("closed")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(closed_pipe())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(10);
    let code = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status.code().unwrap() as u8;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    };
    let stderr = fs::read_to_string(err).unwrap();
    assert_eq!(
        fs::read_to_string(home.join("cleanup.json")).unwrap(),
        "[0, 0, 0, 0]",
        "{stderr}"
    );
    let (_, diagnostic) = stderr
        .split_once("\nBrokenPipeError:")
        .expect("startup traceback");
    (code, format!("BrokenPipeError:{diagnostic}"))
}

#[test]
// server.py: def main()
fn launch_3_closed_stdout() {
    let oracle = Oracle::new(SCRIPT);
    let expected = python_exit(&oracle.home);
    for output in [
        &mut closed_pipe() as &mut dyn Write,
        &mut io::BufWriter::new(closed_pipe()),
    ] {
        let result = agiw_orchestrator_mcp::server::announce_port(output, 0).unwrap();
        let Some(agiw_orchestrator_mcp::argparse::Parsed::Exit {
            code,
            stdout,
            stderr,
        }) = result
        else {
            panic!("expected a startup exit")
        };
        assert!(stdout.is_empty());
        assert_eq!((code, stderr), expected);
    }
}

#[test]
// server.py: def main()
fn launch_3_loopback_cleanup() {
    let oracle = Oracle::new(SCRIPT);
    let expected = python_exit(&oracle.home);
    let services = Arc::new(Fixture {
        state: oracle.home.clone(),
        ..Fixture::default()
    });
    let stop = Stop::default();
    let deadline = stop.clone();
    let (done, waiting) = mpsc::channel();
    thread::spawn(move || {
        if waiting.recv_timeout(Duration::from_secs(5)).is_err() {
            deadline.stop();
        }
    });
    let mut stderr = Vec::new();
    let result = Program {
        home: &oracle.home,
        columns: None,
        stdin: &mut io::empty(),
        stdout: &mut closed_pipe(),
        stderr: &mut stderr,
        stop: Some(stop),
    }
    .run(&[], || Ok(services.clone()));
    done.send(()).expect("startup deadline");
    let code = finish(result, &mut stderr);
    let actual = (code, String::from_utf8(stderr).unwrap());
    assert_eq!(
        *services.guard_closed.lock().expect("guard"),
        1,
        "{actual:?}"
    );
    assert!(services.server.get().unwrap().upgrade().is_none());
    assert!(!oracle
        .home
        .join(".local/state/inference-monitor/endpoint.json")
        .exists());
    assert_eq!(actual, expected);
}

struct Restore<'a>(&'a Path);

impl Drop for Restore<'_> {
    // peer_link.py: def _restrict_dir(directory)
    fn drop(&mut self) {
        fs::set_permissions(self.0, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
// peer_link.py: def _status(self)
fn storage_1_status() {
    let mut oracle = Oracle::new(SCRIPT);
    let state = oracle.home.join("state");
    let status = Value::object(vec![
        ("schemaVersion", num(1)),
        ("host", s("mac")),
        ("observedAt", s("2023-11-14T22:13:20Z")),
        ("models", Array(vec![])),
    ]);
    let doc = status.clone();
    let mut opts = p::Options::new(
        state.clone(),
        "mac",
        "fixture",
        Arc::new(move || Ok(doc.clone())),
    );
    opts.wall = Arc::new(|| 1_700_000_000.);
    let link = p::PeerLink::offline(opts).unwrap();
    link.store.pin(NODE, "fixture", "mac", &[0; 32]).unwrap();
    assert_eq!(
        oracle.ask(&Array(vec![s("prepare"), status])),
        s(&link.node)
    );
    let _restore = Restore(&state);
    let mut got = vec![];
    let mut want = vec![];
    for (index, (mode, code)) in [
        (0o111, 0),
        (0o700, 200),
        (0o111, 200),
        (0o111, 0),
        (0o700, 200),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 3 {
            thread::sleep(Duration::from_millis(1050));
        }
        fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
        let nonce = format!("{index:032x}");
        let path = format!("{}/status", p::PREFIX);
        let signed = format!(
            "GET\n{path}\n{NODE}\n{}\n1700000000\n{nonce}\n127.0.0.1:0",
            link.node
        );
        let sig = p::crypto::hmac_hex(
            &p::crypto::Subkeys::new(&[0; 32]).request,
            signed.as_bytes(),
        );
        let raw = format!("GET {path} HTTP/1.0\r\nX-Agiw-Node: {NODE}\r\nX-Agiw-Ts: 1700000000\r\nX-Agiw-Nonce: {nonce}\r\nX-Agiw-Sig: {sig}\r\n\r\n");
        let expected = oracle.ask(&Array(vec![s("status"), s(&raw)]));
        let mut reply = Vec::new();
        let result = p::process_request_thread(
            &link,
            raw.as_bytes(),
            &mut reply,
            "127.0.0.1",
            ([127, 0, 0, 1], 0).into(),
        );
        let response = String::from_utf8(reply).unwrap();
        let row = Array(vec![
            s(response),
            result.err().map_or(Null, |e| s(e.to_string())),
        ]);
        let Array(parts) = &expected else {
            unreachable!()
        };
        if code == 0 {
            assert_eq!(parts[0], s(""));
        } else {
            assert!(parts[0].as_str().unwrap().starts_with("HTTP/1.0 200 "));
        }
        got.push(row);
        want.push(expected);
    }
    assert_eq!(got, want);
    let expected = oracle.ask(&Array(vec![s("poll_error")]));
    assert_eq!(expected, Null);
    assert_eq!(
        link.snapshot(false).unwrap().get("pollError"),
        Some(&expected)
    );
}

#[test]
// server.py: def read_native_capability(parent_pid, stream=None)
fn stdin_1_open_writer() {
    let mut oracle = Oracle::new(SCRIPT);
    for lead in [0xff, 0xc2, 0xe0, 0xf0, 0x80] {
        let (read, mut write) = io::pipe().unwrap();
        write.write_all(&[lead, b'\n']).unwrap();
        let expected = oracle.ask(&Array(vec![s("open"), num(lead.into())]));
        let (send, recv) = mpsc::channel();
        thread::spawn(move || {
            let result = read_native_capability(agiw_posix_sys::getppid(), BufReader::new(read));
            drop(send.send(Bool(result.is_some())));
        });
        let result = recv.recv_timeout(Duration::from_secs(1));
        drop(write);
        assert_eq!(
            result.unwrap_or_else(|_| s("timeout before EOF")),
            expected,
            "{lead:#x}"
        );
    }
}

#[test]
// server.py: def read_native_capability(parent_pid, stream=None)
fn stdin_4_remaining_bytes() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut check = |mut raw: Vec<u8>| {
        raw.extend_from_slice(b"\n");
        raw.extend_from_slice(&b"ab".repeat(32));
        raw.extend_from_slice(b"\nREST");
        let expected = oracle.ask(&Array(vec![s("tail"), s(p::crypto::hex(&raw))]));
        let mut bytes = raw.as_slice();
        let direct = read_native_capability(agiw_posix_sys::getppid(), &mut bytes);
        assert_eq!(
            Array(vec![
                Bool(direct.is_some()),
                num(bytes.len()),
                s(p::crypto::hex(bytes))
            ]),
            expected
        );
        for capacity in [1, 2, 8192] {
            let stream = BufReader::with_capacity(capacity, &raw[..]);
            let (result, mut stream) =
                native_capability_with_tail(agiw_posix_sys::getppid(), stream).unwrap();
            let mut rest = Vec::new();
            io::Read::read_to_end(&mut stream, &mut rest).unwrap();
            assert_eq!(
                Array(vec![
                    Bool(result.is_some()),
                    num(rest.len()),
                    s(p::crypto::hex(&rest))
                ]),
                expected,
                "{raw:?}, capacity {capacity}"
            );
        }
    };
    for bytes in [
        b"\xe0".as_slice(),
        b"\xff",
        b"\xc2",
        b"\xe1\x80",
        b"\xf0\x9f\x92",
        b"\xed\xa0\x80",
    ] {
        check(bytes.to_vec());
    }
    check(vec![b'a'; 64]);
    check([&[b'a'; 65][..], b"\xef\x8e\x11"].concat());
    check([&[b'a'; 64][..], b"\xf0\x9f\x92"].concat());
    check("🦀".repeat(67).into_bytes());
    let (mut rng, n) = corpus(96);
    for _ in 0..n {
        check((0..rng.below(85)).map(|_| rng.next_u64() as u8).collect());
    }
}

#[test]
// server.py: def write_endpoint(port, path=None)
fn launch_4_private_ancestors() {
    let mut oracle = Oracle::new(SCRIPT);
    let dir = oracle.home.join("rust/a/b");
    let file = dir.join("endpoint.json");
    write_endpoint(0, &file, 1.);
    assert!(file.is_file());
    for ancestor in dir.ancestors().take(3) {
        assert_eq!(
            ancestor.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        oracle.ask(&Array(vec![s("endpoint")])),
        Array(vec![num(0o700), num(0o777), num(0o777)])
    );
}
