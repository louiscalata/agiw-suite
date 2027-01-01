pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, peer_link as p};
use std::sync::Arc;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use suite_oracle::Oracle;

const NODE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const ADDRESS: &str = "127.0.0.1";

// peer_link.py: def __init__(self, state_dir, host, name, status_provider, ...)
fn fixture(state: &Path) -> Arc<p::PeerLink> {
    let options = p::Options::new(state.into(), "mac", "fixture", Arc::new(|| Ok(Value::Null)));
    Arc::new(p::PeerLink::offline(options).unwrap())
}

// peer_link.py: def handle_datagram(self, data, address)
fn hello(link: &p::PeerLink) -> Result<(), p::Error> {
    let data = p::make_hello(NODE, "mac", "Other", 49152, 1000.)?;
    link.try_handle_datagram(&data, ADDRESS)
}

const SCRIPT: &str = include_str!("peer_findings.pyfragment");

// peer_link.py: def _restrict_dir(directory)
fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).expect("fixture permissions");
}

struct Restore<'a>(&'a Path);

impl Drop for Restore<'_> {
    // peer_link.py: def _restrict_dir(directory)
    fn drop(&mut self) {
        mode(self.0, 0o700);
    }
}

#[test]
// peer_link.py: def _load(self)
fn storage_1() {
    let mut oracle = Oracle::new(SCRIPT);
    let state = oracle.home.join("state");
    let link = fixture(&state);
    assert_eq!(oracle.ask(&Value::string("prepare")), Value::Null);
    let store = &link.store;
    assert_eq!(
        outcome(store.load().map(|v| Value::integer(v.len() as i128))),
        oracle.ask(&Value::string("load"))
    );
    store.pin(NODE, "Other", "mac", &[0; 32]).unwrap();
    let restore = Restore(&state);
    mode(&state, 0o111);
    let want = oracle.ask(&Value::string("load"));
    assert_eq!(
        outcome(store.load().map(|pins| Value::integer(pins.len() as i128))),
        want
    );
    for (op, got) in [
        (
            "pin",
            store
                .pin(NODE, "Other", "mac", &[0; 32])
                .map(|_| Value::Null),
        ),
        (
            "trusted",
            link.try_trusted()
                .map(|v| Value::Bool(v.contains_key(NODE))),
        ),
        ("unpair", link.unpair(NODE)),
        ("snapshot", link.snapshot(false)),
        ("poll", link.poll_once().map(|_| Value::Null)),
        ("hello", hello(&link).map(|_| Value::Null)),
        ("missing", link.invite("missing")),
    ] {
        assert_eq!(outcome(got), oracle.ask(&Value::string(op)), "{op}");
    }
    drop(restore);
    assert_eq!(
        Value::Bool(link.try_trusted().unwrap().contains_key(NODE)),
        oracle.ask(&Value::string("trusted"))
    );
    assert_eq!(
        link.snapshot(false).unwrap().get("peers"),
        Some(&oracle.ask(&Value::string("snapshot")))
    );
    hello(&link).unwrap();
    assert_eq!(oracle.ask(&Value::string("hello")), Value::Null);
    link.invalidate();
    assert_eq!(oracle.ask(&Value::string("invalidate")), Value::Null);
    let restore = Restore(&state);
    mode(&state, 0o111);
    assert!(link.announce_targets().is_empty());
    let error = oracle.ask(&Value::string("announce"));
    drop(restore);
    assert_eq!(link.snapshot(false).unwrap().get("pollError"), Some(&error));
}

// peer_link.py: def load(self)
fn outcome(result: Result<Value, p::Error>) -> Value {
    result.unwrap_or_else(|e| Value::Array(vec![Value::string(e.code), Value::String(e.message)]))
}

#[test]
// peer_feed.py: def _observer_token(state_dir)
fn observer_1() {
    let mut oracle = Oracle::new(SCRIPT);
    let state = oracle.home.join("state");
    fs::create_dir(&state).unwrap();
    mode(&state, 0o700);
    let file = state.join("control-token");
    let mut check = |label: &str| {
        let want = oracle.ask(&Value::string("observer"));
        let got = match agiw_orchestrator_mcp::peer_feed::check_observer_token(&state) {
            Ok(()) => Value::Bool(true),
            Err(e) => Value::Array(vec![Value::string(e.class), Value::String(e.message)]),
        };
        assert_eq!(got, want, "{label}");
    };
    let (mut rng, count) = suite_oracle::corpus(32);
    let mut cases = vec![
        ("\n", 65536, 0xff),
        ("\n", 65535, 0xff),
        ("\n", 65536, b'x'),
        ("\n", 65535, b'x'),
        ("\r\n", 65536, 0xff),
        ("\r\n", 73727, 0xff),
        ("\r\n", 73728, 0xff),
        ("\u{3000}", 65536, 0xff),
        ("\u{3000}", 73728, 0xff),
        ("\n", 65535, 0xc2),
    ];
    for _ in 0..count {
        cases.push((
            *rng.choice(&["\n", "\r", "\r\n", "\u{a0}", "\u{3000}"]),
            *rng.choice(&[65536, 73728]) + rng.below(9) - 4,
            *rng.choice(&[0xff, 0x80, 0xed, b' ', b'0', b'\r']),
        ));
    }
    for (space, offset, tail) in cases {
        let mut data = b"ab".repeat(32);
        data.extend_from_slice(space.as_bytes());
        data.resize(offset, b' ');
        data.push(tail);
        fs::write(&file, data).unwrap();
        mode(&file, 0o600);
        check(&format!("{space:?} offset={offset} tail={tail}"));
    }
    fs::write(&file, b"AB".repeat(32)).unwrap();
    check("uppercase");
    fs::write(&file, b"ab".repeat(32)).unwrap();
    check("valid");
    mode(&file, 0o640);
    check("loose");
    mode(&file, 0o600);
    let restore = Restore(&state);
    mode(&state, 0o750);
    check("folder");
    drop(restore);
    fs::rename(&file, state.join("other")).unwrap();
    std::os::unix::fs::symlink("other", &file).unwrap();
    check("symlink");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    check("directory");
    fs::remove_dir(&file).unwrap();
    fs::rename(state.join("other"), state.join("Control-Token")).unwrap();
    check("case variant");
}

// peer_link.py: def do_POST(self)
fn control_invite(link: &p::PeerLink) -> Result<Value, p::Error> {
    let body = Value::object(vec![("peer", Value::string(NODE))]);
    let (code, doc) = p::client::control_request_with(
        &link.control_token()?,
        0,
        "POST",
        "/control/invite",
        Some(&body),
        1024,
        |request, keep| {
            let mut request = request.clone();
            if !request.body.is_empty() {
                request
                    .headers
                    .push(("Content-Length".into(), request.body.len().to_string()));
            }
            Ok((
                link.handle_request(&request, ([127, 0, 0, 1], 0).into())?,
                keep,
            ))
        },
    )?;
    Ok(Value::Array(vec![Value::integer(code.into()), doc]))
}

#[test]
// peer_link.py: def invite(self, peer)
fn link_1() {
    let mut oracle = Oracle::new(SCRIPT);
    let link = fixture(&oracle.home.join("rust"));
    link.store.pin(NODE, "Other", "mac", &[0; 32]).unwrap();
    link.invalidate();
    hello(&link).unwrap();
    let paired = outcome(link.invite(NODE));
    link.unpair(NODE).unwrap();
    let actual = Value::Array(vec![
        paired,
        outcome(link.invite(NODE)),
        outcome(control_invite(&link)),
        outcome(link.invite("Other")),
    ]);
    assert_eq!(actual, oracle.ask(&Value::string("invite")));
}

// peer_link.py: def _cmd_run(args, parser)
fn files(folder: &Path) -> Value {
    if !folder.exists() {
        return Value::Array(vec![]);
    }
    let mut names = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    Value::Array(names.into_iter().map(Value::string).collect())
}

#[derive(Default)]
struct MockRuntime(Vec<Value>);

impl p::cli::Runtime for MockRuntime {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &p::cli::RunArgs,
        _: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> Result<(), p::Error> {
        let mut options = p::Options::new(
            args.state_dir.clone(),
            &args.host,
            &args.name,
            Arc::new(|| Ok(Value::Null)),
        );
        options.bind = ADDRESS.into();
        options.broadcast.clear();
        args.prepare_with(options, |address, port| {
            assert_eq!(address, ADDRESS);
            self.0.push(Value::Array(vec![
                Value::string("tcp"),
                Value::integer(port.into()),
                files(&args.state_dir),
            ]));
            Ok(())
        })
        .map(drop)
    }

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        _: &Path,
        _: &agiw_orchestrator_mcp::py_int::PyInt,
        _: &str,
        _: &str,
        _: Option<&Value>,
    ) -> Result<(u16, Value), p::Error> {
        panic!("unexpected control request")
    }

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, _: &str) -> Result<String, p::Error> {
        panic!("unexpected prompt")
    }
}

#[test]
// peer_link.py: def main(argv=None)
fn peer_cli_2() {
    use agiw_orchestrator_mcp::{cli_live::serve_with, json::PyStr};
    use p::cli::Defaults;
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = suite_oracle::corpus(8);
    let mut ports = vec![99999, 65536, -1];
    ports.extend((0..count).map(|_| 65536 + rng.below(1000000) as i32));
    for (i, port) in ports.into_iter().enumerate() {
        let state = oracle.home.join(format!("rs-{i}"));
        let defaults = Defaults {
            state_dir: state.clone(),
            host: "mac".into(),
            hostname: "fixture".into(),
        };
        let mut runtime = MockRuntime::default();
        let argv = [
            "--state-dir",
            state.to_str().unwrap(),
            "--status-port",
            "0",
            "run",
            "--host",
            "mac",
            "--name",
            "fixture",
            "--beacon-port",
            &port.to_string(),
        ]
        .map(PyStr::from);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let failure = serve_with(
            &argv,
            &defaults,
            Some("80"),
            &mut runtime,
            &mut out,
            &mut err,
            &std::cell::Cell::new(false),
        )
        .unwrap_err();
        assert!(err.is_empty());
        let got = Value::Array(vec![
            Value::integer(failure.exit.into()),
            Value::string(String::from_utf8(out).unwrap()),
            Value::String(PyStr::from(failure.code) + ": " + &failure.message + "\n"),
            files(&state),
            Value::Array(runtime.0),
        ]);
        let want = oracle.ask(&Value::Array(vec![
            Value::integer(i as i128),
            Value::integer(port.into()),
        ]));
        assert_eq!(got, want, "port {port}");
    }
}
