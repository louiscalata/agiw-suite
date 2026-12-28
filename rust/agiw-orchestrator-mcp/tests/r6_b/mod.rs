use super::*;
use crate::fleet_repo_patch_live::suite_oracle::{corpus, oracle_io, Oracle};
use crate::peer_link::{self as p, cli, client, storage, Error};
use crate::py_int::PyInt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use Value::{Array, Bool};

mod requests;
const SCRIPT: &str = include_str!("../r6_b.pyfragment");
const LOCAL: &str = "127.0.0.1";

// peer_link.py: def _read_private(path, secret=True)
fn result<T>(outcome: Result<T, Error>, ok: impl FnOnce(T) -> Value) -> Value {
    match outcome {
        Ok(v) => ok(v),
        Err(e) => Array(vec![Value::string(e.code), Value::String(e.message)]),
    }
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn number(n: usize) -> Value {
    Value::integer(n as i128)
}

// peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
fn fixture(oracle: &Oracle) -> PeerLink {
    let mut options = p::Options::new(
        oracle.home.join("rust"),
        "mac",
        "fixture",
        Arc::new(|| Ok(Value::Null)),
    );
    options.wall = Arc::new(|| 1.);
    let mut link = PeerLink::offline(options).unwrap();
    link.options.allow_loopback = false;
    link
}

#[cfg(target_os = "macos")]
thread_local! {
    pub(crate) static DENY_LIST: std::cell::Cell<&'static str> = const {std::cell::Cell::new("")};
}

#[cfg(target_os = "macos")]
#[test]
// peer_feed.py: def _observer_token(state_dir)
fn folder_before_variant() {
    let mut oracle = Oracle::new(SCRIPT);
    fs::set_permissions(&oracle.home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(oracle.home.join("Control-Token"), []).unwrap();
    let expected = oracle.ask(&Array(vec![Value::string("observer")]));
    DENY_LIST.set("-led");
    let error = crate::peer_feed::check_observer_token(&oracle.home).unwrap_err();
    DENY_LIST.set("");
    assert_eq!(
        Array(vec![
            Value::string(error.class.to_uppercase()),
            Value::String(error.message)
        ]),
        expected
    );
}

#[cfg(target_os = "macos")]
#[test]
// peer_feed.py: def _observer_token(state_dir)
fn file_access_failure() {
    let mut oracle = Oracle::new(SCRIPT);
    fs::set_permissions(&oracle.home, fs::Permissions::from_mode(0o700)).unwrap();
    let file = oracle.home.join("control-token");
    fs::write(&file, []).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let expected = oracle.ask(&Array(vec![Value::string("file")]));
    DENY_LIST.set("-le");
    let error = crate::peer_feed::check_observer_token(&oracle.home).unwrap_err();
    DENY_LIST.set("");
    assert_eq!(
        Array(vec![
            Value::string(error.class.to_uppercase()),
            Value::String(error.message)
        ]),
        expected
    );
}

struct Stream<'a>(&'a [u8], bool);

impl Read for Stream<'_> {
    // http/client.py: def read(self, amt=None)
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() && self.1 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        self.0.read(data)
    }
}

impl Write for Stream<'_> {
    // http/client.py: def send(self, data)
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Ok(data.len())
    }
    // http/client.py: def send(self, data)
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn body_cases(keep: bool) {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(16);
    let mut cases = vec![
        (1025, 2048, 1024, true),
        (1025, 0, 1024, true),
        (1025, 2048, 1024, false),
        (2048, 2048, 1024, true),
        (8192, 0, 1024, true),
        (8193, 0, 8192, true),
        (1024, 1024, 1024, true),
    ];
    for _ in 0..count {
        let limit = rng.below(16384);
        cases.push((
            limit + rng.below(12),
            *rng.choice(&[0, 2048, 16384]),
            limit,
            rng.below(2) == 1,
        ));
    }
    for (size, length, limit, timeout) in cases {
        let want = oracle.ask(&Array(vec![
            Value::string("body"),
            Bool(keep),
            number(size),
            number(length),
            number(limit),
            Bool(timeout),
        ]));
        let mut wire = "HTTP/1.1 200 OK\r\n".to_owned();
        if length != 0 {
            wire.push_str(&format!("Content-Length: {length}\r\n"));
        }
        wire.push_str("\r\n");
        wire.push_str(&"x".repeat(size));
        let mut stream = Stream(wire.as_bytes(), timeout);
        let actual = if keep {
            let req = Request::<String> {
                address: LOCAL.into(),
                port: 0,
                method: "GET".into(),
                path: "/control/hello".into(),
                headers: vec![],
                body: vec![],
                limit,
            };
            result(client::http_with(&req, &mut stream, true), |(r, _)| {
                number(r.body.len())
            })
        } else {
            match crate::peer_feed::control_response(stream, limit) {
                Ok((_, data)) => number(data.len()),
                Err(e) => Array(vec![
                    Value::string(e.class.to_uppercase()),
                    Value::String(e.message),
                ]),
            }
        };
        assert_eq!(
            actual, want,
            "size={size} length={length} limit={limit} timeout={timeout}"
        );
    }
}

#[test]
// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
fn monitor_timeout() {
    body_cases(false)
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline, *, connection, keep_alive)
fn client_timeout() {
    body_cases(true)
}

// peer_link.py: def _cmd_run(args, parser)
fn damaged_identity(fail: bool) {
    let mut oracle = Oracle::new(SCRIPT);
    fs::write(oracle.home.join("identity.json"), b"{}").unwrap();
    let want = oracle.ask(&Array(vec![Value::string("cli"), Bool(fail)]));
    let mut runtime = cli::LocalRuntime {
        get: Arc::new(|_, _, _| unreachable!()),
        prompt: &mut |_| unreachable!(),
        wait_for_interrupt: &mut || unreachable!(),
        resolve: &mut |_| Ok(vec![]),
    };
    let args = cli::RunArgs {
        state_dir: oracle.home.clone(),
        host: "mac".into(),
        name: "fixture".into(),
        provider: cli::Provider::File(oracle.home.join("unused")),
        status_port: PyInt::from_i128(if fail { 0 } else { 65536 }),
        beacon_port: PyInt::from_i128(0),
    };
    let got = runtime.prepare(&args, || {
        if fail {
            Err(Error::new("OSERROR", "unavailable"))
        } else {
            Ok("fixture".into())
        }
    });
    assert_eq!(result(got, |_| Value::Null), want);
}

#[test]
// peer_link.py: def _cmd_run(args, parser)
fn identity_before_port() {
    damaged_identity(false)
}

#[test]
// peer_link.py: def directed_broadcasts()
fn identity_after_hostname_failure() {
    damaged_identity(true)
}

#[test]
// peer_link.py: def _announce(self), def _poll(self)
fn stopped_workers() {
    let mut oracle = Oracle::new(SCRIPT);
    let want = oracle.ask(&Array(vec![Value::string("stop")]));
    let mut link = fixture(&oracle);
    let polls = Arc::new(AtomicUsize::new(0));
    let changes = Arc::new(AtomicUsize::new(0));
    let observed = changes.clone();
    link.options.on_change = Some(Arc::new(move |_| {
        observed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }));
    let count = polls.clone();
    link.options.clock = Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
        1.
    });
    link.options.broadcast = vec![LOCAL.into()];
    let stop = Stop {
        flag: Mutex::new(true),
        changed: Condvar::new(),
    };
    let mut sends = 0;
    announce(&link, &stop, |_, _| sends += 1);
    polls.store(0, Ordering::Relaxed);
    poll(&Arc::new(link), &stop);
    assert_eq!(changes.load(Ordering::Relaxed), 0);
    assert_eq!(
        Array(vec![
            number(sends),
            number(usize::from(polls.load(Ordering::Relaxed) > 0))
        ]),
        want
    );
}

#[test]
// peer_link.py: def _load(self)
fn trust_depth() {
    let mut oracle = Oracle::new(SCRIPT);
    let store = storage::TrustStore::new(&oracle.home);
    fs::create_dir(&store.dir).unwrap();
    let file = store.dir.join("notes.json");
    let (mut rng, count) = corpus(5);
    for depth in [12000, 8, 10000, 9997, 9998, 9999]
        .into_iter()
        .chain((0..count).map(|_| 9996 + rng.below(7)))
    {
        fs::write(&file, "[".repeat(depth) + &"]".repeat(depth)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let want = oracle.ask(&Array(vec![Value::string("depth")]));
        assert_eq!(
            result(store.load(), |pins| number(pins.len())),
            want,
            "depth={depth}"
        );
    }
}

#[test]
// peer_link.py: def _load(self)
fn trust_object_hook() {
    let mut oracle = Oracle::new(SCRIPT);
    let store = storage::TrustStore::new(&oracle.home);
    fs::create_dir(&store.dir).unwrap();
    let file = store.dir.join("notes.json");
    for depth in 9995..=10000 {
        fs::write(&file, "{\"x\":".repeat(depth) + "0" + &"}".repeat(depth)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let want = oracle.ask(&Array(vec![Value::string("depth")]));
        assert_eq!(
            result(store.load(), |pins| number(pins.len())),
            want,
            "depth={depth}"
        );
    }
}

#[test]
// peer_link.py: def _read_identity(path)
fn identity_object_hook() {
    let mut oracle = Oracle::new(SCRIPT);
    let file = oracle.home.join(storage::IDENTITY_FILE);
    for depth in 9996..=9999 {
        fs::write(&file, "{\"x\":".repeat(depth) + "0" + &"}".repeat(depth)).unwrap();
        let want = oracle.ask(&Array(vec![Value::string("identity_depth")]));
        assert_eq!(
            result(storage::load_identity(&oracle.home), Value::string),
            want,
            "depth={depth}"
        );
    }
}

#[test]
// peer_link.py: def restore_identity(state_dir)
fn descriptors() {
    if std::env::var_os("AGIW_R6_FD_CHILD").is_some() {
        let home = std::env::temp_dir();
        let mut held = Vec::new();
        for _ in 0..65 {
            match fs::File::open("/dev/null") {
                Ok(file) => held.push(file),
                Err(e) => {
                    assert_eq!(e.raw_os_error(), Some(24));
                    break;
                }
            }
        }
        assert!(held.len() < 65);
        held.pop().unwrap();
        let read = storage::read_private(&home.join("identity.json"), false);
        let restore = storage::restore_identity(&home);
        drop(held);
        let values = Array(vec![
            result(read, |_| Value::string("ok")),
            result(restore, |_| Value::string("ok")),
        ]);
        fs::write(
            home.join("observed"),
            crate::json::dumps(&values, crate::json::DUMPS_COMPACT),
        )
        .unwrap();
        return;
    }
    let mut oracle = Oracle::new(SCRIPT);
    for name in ["identity.json", "identity.backup.json"] {
        let file = oracle.home.join(name);
        fs::write(
            &file,
            br#"{"nodeUuid":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"}"#,
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let expected = Array(
        ["read", "restore"]
            .map(|op| oracle.ask(&Array(vec![Value::string(op)])))
            .to_vec(),
    );
    let mut child = oracle_io::child::Process::spawn(
        Command::new(oracle_io::python())
            .args(["-I", "-B", "-c", SCRIPT, "child"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "peer_link::server::r6_b::descriptors"])
            .env_clear()
            .env("HOME", &oracle.home)
            .env("TMPDIR", &oracle.home)
            .env("AGIW_R6_FD_CHILD", "1")
            .current_dir(&oracle.home),
    );
    let end = Instant::now() + Duration::from_secs(8);
    while child.child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    child.check();
    let data = fs::read_to_string(oracle.home.join("observed")).unwrap();
    assert_eq!(crate::json::loads_with_message(&data).unwrap(), expected);
}

#[test]
fn peer_loops_retry_after_wait() {
    let oracle = Oracle::new(SCRIPT);
    let link = Arc::new(fixture(&oracle));
    for name in ["serve_forever", "_listen", "_announce", "_poll"] {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let delay = Duration::from_millis(10);
        let start = Instant::now();
        run_worker(
            &link,
            &Stop::default(),
            name,
            delay,
            Box::new(move |_, _| {
                assert_ne!(calls.fetch_add(1, Ordering::Relaxed), 0);
            }),
        );
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert!(start.elapsed() >= delay);
        assert_eq!(
            link.snapshot(false).unwrap().get("pollError"),
            Some(&Value::string(format!("{name}: worker failed")))
        );
    }
}
