pub mod suite_oracle;

use agiw_orchestrator_mcp::cli::{self, Inputs};
use agiw_orchestrator_mcp::cli_live::{
    read_models, serve_with, LiveInputs, CONTROL_DEADLINE, CONTROL_LIMIT,
};
use agiw_orchestrator_mcp::doctor::BindOption;
use agiw_orchestrator_mcp::json::{PyStr, Value as V};
use agiw_orchestrator_mcp::peer_link::{
    self,
    cli::{Defaults, RunArgs, Runtime},
    storage, Error,
};
use agiw_orchestrator_mcp::py_int::PyInt;
use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::rc::Rc;
use suite_oracle::{corpus, soup, Oracle};

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn oracle() -> Oracle {
    Oracle::new(include_str!("cli_live.pyfragment"))
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn inputs() -> LiveInputs {
    LiveInputs::new(
        Box::new(|_| Ok(String::new())),
        Box::new(|| {}),
        Box::new(|_| Err(io::ErrorKind::PermissionDenied.into())),
        Box::new(|_| {
            Err(Error::new(
                "GAIERROR",
                "[Errno 8] fixture resolution failed",
            ))
        }),
    )
    .with_address(Ipv4Addr::LOCALHOST)
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn compare(oracle: &mut Oracle, case: Vec<V>, result: cli::Result<V>, trace: Vec<V>) {
    let expected = oracle.ask(&V::Array(case));
    let result = match result {
        Ok(value) => vec![V::string("ok"), value],
        Err(error) => vec![V::string(error.code), V::String(error.message)],
    };
    assert_eq!(V::Array(vec![V::Array(result), V::Array(trace)]), expected);
}

// peer_link.py: def _read_private(path, secret=True)
fn write(path: &Path, contents: impl AsRef<[u8]>, mode: u32) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
// agiw/cli.py: def _purge_token(state_dir)
fn private_text_and_failures() {
    let mut oracle = oracle();
    let input = inputs();
    let path = oracle.home.join("sample");
    let check = |oracle: &mut Oracle, name: &str| {
        let result = input
            .unseal_private(&oracle.home.join(name), "fixture")
            .map(V::string);
        compare(
            oracle,
            vec![V::string("private"), V::string(name)],
            result,
            vec![],
        );
    };
    check(&mut oracle, "sample");
    check(&mut oracle, ".");
    write(&path, [0xff], 0o600);
    check(&mut oracle, "sample");
    write(&path, "fixture", 0o644);
    check(&mut oracle, "sample");
    symlink(&path, oracle.home.join("link")).unwrap();
    check(&mut oracle, "link");
    let (mut rng, count) = corpus(16);
    for _ in 0..=count {
        write(&path, format!(" \u{1c}{}\r\n ", soup(&mut rng, 10)), 0o600);
        check(&mut oracle, "sample");
    }
    let path = oracle.home.join("control-token");
    for text in [format!("\t{}\r\n", "a".repeat(64)), "malformed".to_owned()] {
        write(&path, text, 0o600);
        let result = cli::purge_token(&oracle.home, &input).map(V::string);
        compare(&mut oracle, vec![V::string("purge")], result, vec![]);
    }
    write(&path, "fixture", 0o644);
    let error = cli::peer_link_answers(&oracle.home, &PyInt::from_i128(0), &input).unwrap_err();
    assert!(error.message.contains("(LooseSecret)"));
}

#[test]
// peer_link.py: def restore_identity(state_dir)
fn identity_damage_mismatch_and_repair() {
    let mut oracle = oracle();
    let mut input = inputs();
    let primary = oracle.home.join(storage::IDENTITY_FILE);
    let backup = oracle.home.join(storage::IDENTITY_BACKUP);
    let text = r#"{"nodeUuid":"00000000-0000-4000-8000-000000000000"}"#;
    let other = text.replace("8000-", "8001-");
    for (a, b) in [
        (None, None),
        (Some("[]"), Some("{")),
        (Some(text), Some(&other)),
        (Some(text), None),
        (Some("bad"), Some(text)),
        (Some(text), Some(text)),
    ] {
        let setup = || {
            for (path, value) in [(&primary, a), (&backup, b)] {
                if path.exists() {
                    fs::remove_file(path).unwrap();
                }
                if let Some(value) = value {
                    write(path, value, 0o600);
                }
            }
        };
        setup();
        let result = input.restore_identity(&oracle.home).map(V::string);
        let after = || [&primary, &backup].map(|p| fs::read(p).ok());
        let actual = after();
        setup();
        compare(&mut oracle, vec![V::string("restore")], result, vec![]);
        assert_eq!(actual, after());
    }
}

#[test]
// agiw/cli.py: def cmd_restore_identity(args, out)
fn damaged_identity_returns_diagnostic() {
    let mut oracle = oracle();
    let expected = oracle.ask(&V::Array(vec![V::string("restore_command")]));
    let V::Array(reply) = &expected else {
        panic!("oracle result")
    };
    let V::Array(failure) = &reply[0] else {
        panic!("expected exception")
    };
    assert_eq!(failure[0], V::string("IDENTITYDAMAGED"));
    let ctx = cli::Context {
        kind: "mac",
        detected: "mac",
        hostname: "fixture",
        platform: "darwin",
        version: &[3, 13, 18],
        home: &oracle.home,
        python: "python3",
        env: Default::default(),
        now: V::Float(0.0),
        columns: Some("80"),
    };
    let args = [
        "--state-dir".into(),
        oracle.home.join("state").display().to_string(),
        "restore-identity".into(),
    ];
    let output = cli::main(&args, &ctx, &mut inputs());
    assert_eq!(output.code, cli::EXIT_FAILED);
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        PyStr::from(format!(
            "agiw: IdentityDamaged: {}\n",
            failure[1].as_str().unwrap()
        ))
    );
}

#[test]
// peer_link.py: def _only_me(path, is_dir)
fn acl_results() {
    let mut oracle = oracle();
    let input = inputs();
    write(&oracle.home.join("sample"), "fixture", 0o600);
    for (name, directory) in [(".", true), ("sample", false), ("missing", false)] {
        let result = input.acl(&oracle.home.join(name), directory);
        let expected = oracle.ask(&V::Array(vec![
            V::string("acl"),
            V::string(name),
            V::Bool(directory),
        ]));
        let V::Array(parts) = &expected else {
            panic!("oracle result")
        };
        let V::Array(answer) = &parts[0] else {
            panic!("oracle result")
        };
        assert_eq!(
            V::string(result.err().map_or("ok".into(), str::to_uppercase)),
            answer[0]
        );
    }
}

#[test]
// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
fn control_repairs_before_resolution() {
    let mut oracle = oracle();
    let mut input = inputs();
    compare(
        &mut oracle,
        vec![V::string("limits")],
        Ok(V::Array(vec![
            V::integer(CONTROL_LIMIT as i128),
            V::Float(CONTROL_DEADLINE.as_secs_f64()),
        ])),
        vec![],
    );
    for port in [-1, 65536, i64::MAX] {
        let path = oracle.home.join("control-token");
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        let result = input
            .control_request(
                &oracle.home,
                &PyInt::from_i128(port.into()),
                "GET",
                "/control/peers",
                None,
            )
            .map(|(_, doc)| doc);
        assert!(path.is_file());
        fs::remove_file(path).unwrap();
        compare(
            &mut oracle,
            vec![V::string("control"), V::integer(port.into())],
            result,
            vec![],
        );
    }
}

struct Probe(Rc<RefCell<Vec<V>>>);

impl Drop for Probe {
    // agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
    fn drop(&mut self) {
        self.0.borrow_mut().push(V::string("closed"));
    }
}

#[test]
// agiw/doctor.py: def probe_port(port, proto, *, address="0.0.0.0")
fn probe_socket_options() {
    let mut oracle = oracle();
    for proto in ["tcp", "udp", "other"] {
        for failure in 0..3 {
            let trace = Rc::new(RefCell::new(vec![]));
            let observed = trace.clone();
            let input = LiveInputs::new(
                Box::new(|_| Ok(String::new())),
                Box::new(|| {}),
                Box::new(move |tcp| {
                    let probe = Probe(observed.clone());
                    Ok(Box::new(move |address, port, option| {
                        assert!(matches!(option, BindOption::Reuse | BindOption::Default));
                        probe.0.borrow_mut().extend([
                            V::Bool(tcp),
                            V::Bool(option == BindOption::Reuse),
                            V::string(address),
                            V::integer(port.into()),
                        ]);
                        match failure {
                            0 => Ok(()),
                            1 => Err(io::ErrorKind::AddrInUse.into()),
                            _ => Err(io::ErrorKind::PermissionDenied.into()),
                        }
                    }))
                }),
                Box::new(|_| Err(Error::value("unused"))),
            )
            .with_address(Ipv4Addr::LOCALHOST);
            compare(
                &mut oracle,
                vec![V::string("probe"), V::string(proto), V::integer(failure)],
                input.probe(&PyInt::from_i128(0), proto).map(V::string),
                trace.take(),
            );
            assert_eq!(
                input.probe(&PyInt::from_i128(-1), proto).unwrap_err().code,
                "OVERFLOWERROR"
            );
            assert_eq!(trace.take(), vec![V::string("closed")]);
        }
    }
    assert_eq!(
        inputs()
            .probe(&PyInt::from_i128(-1), "tcp")
            .unwrap_err()
            .code,
        "PERMISSIONERROR"
    );
}

#[test]
// peer_link.py: def lmstudio_status(base, host)
fn http_status_fallback_and_size() {
    let mut oracle = oracle();
    let (mut rng, count) = corpus(24);
    let good = r#"{"data":[{"id":"fixture"}]}"#;
    let mut cases = vec![
        (200, good.to_owned()),
        (201, good.into()),
        (204, good.into()),
        (299, good.into()),
        (404, good.into()),
        (500, good.into()),
        (200, "{".into()),
        (200, "{}".into()),
    ];
    for extra in [0, 1] {
        let body = format!(
            "{good}{}",
            " ".repeat(peer_link::MAX_STATUS_BYTES + extra - good.len())
        );
        cases.push((200, body.clone()));
        cases.push((503, body));
    }
    for _ in 0..count {
        cases.push((200 + rng.below(400), good.into()));
    }
    for (status, body) in cases {
        for chunked in [false, true] {
            let raw = if chunked {
                format!("HTTP/1.1 {status} Fixture\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len())
            } else {
                format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            };
            let mut trace = vec![];
            let result = peer_link::lmstudio_status(
                "mac",
                "fixture",
                || 0.0,
                |path| {
                    trace.push(V::string(path));
                    read_models(raw.as_bytes(), path, peer_link::MAX_STATUS_BYTES + 1)
                },
            )
            .map(|doc| doc.get("models").unwrap().clone())
            .map_err(|e| cli::CliError::raised(e.code, e.message));
            compare(
                &mut oracle,
                vec![V::string("models"), V::string(&raw)],
                result,
                trace,
            );
        }
    }
}

struct Stub(Rc<Cell<bool>>, Vec<V>);

impl Runtime for Stub {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &RunArgs,
        started: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> Result<(), Error> {
        started("fixture", "node", 0, 0, 0);
        assert!(self.0.get());
        self.1
            .push(V::string(agiw_orchestrator_mcp::python_str::fsdecode(
                args.state_dir.as_os_str(),
            )));
        Ok(())
    }

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        _: &Path,
        _: &PyInt,
        _: &str,
        _: &str,
        _: Option<&V>,
    ) -> Result<(u16, V), Error> {
        Err(Error::value("unexpected control"))
    }

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, _: &str) -> Result<String, Error> {
        Err(Error::value("unexpected prompt"))
    }
}

struct Output(Vec<u8>, Rc<Cell<bool>>);

impl Write for Output {
    // peer_link.py: def _cmd_run(args, parser)
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    // peer_link.py: def _cmd_run(args, parser)
    fn flush(&mut self) -> io::Result<()> {
        self.1.set(!self.0.is_empty());
        Ok(())
    }
}

#[test]
// agiw/cli.py: def cmd_serve(args, out)
fn serve_order_output_and_exit() {
    check_serve(
        &["run", "--help", "run --host windows", "run --host invalid"]
            .map(|args| args.split_whitespace().map(PyStr::from).collect()),
    );
}

#[test]
// agiw/cli.py: def cmd_serve(args, out)
fn serve_byte_state_dir() {
    use std::os::unix::ffi::OsStrExt;
    check_serve(&[b"/tmp/cafe".as_slice(), b"/tmp/caf\xff"].map(|path| {
        vec![
            "--state-dir".into(),
            agiw_orchestrator_mcp::python_str::fsdecode(std::ffi::OsStr::from_bytes(path)),
            "run".into(),
            "--host".into(),
            "mac".into(),
        ]
    }));
}

// agiw/cli.py: def cmd_serve(args, out)
fn check_serve(cases: &[Vec<PyStr>]) {
    let mut oracle = oracle();
    let defaults = Defaults {
        state_dir: oracle.home.clone(),
        host: "mac".into(),
        hostname: "fixture".into(),
    };
    for argv in cases {
        let mut runtime = Stub(Rc::default(), vec![]);
        let mut out = Output(vec![], runtime.0.clone());
        let mut err = vec![];
        let result = serve_with(
            argv,
            &defaults,
            Some("80"),
            &mut runtime,
            &mut out,
            &mut err,
            &Cell::new(false),
        )
        .map(|code| {
            V::Array(vec![
                V::integer(code.into()),
                V::string(String::from_utf8(out.0).unwrap()),
                V::string(String::from_utf8(err).unwrap()),
            ])
        });
        let mut case = vec![V::string("serve")];
        case.extend(argv.iter().cloned().map(V::String));
        compare(&mut oracle, case, result, runtime.1);
    }
    let failed = Cell::new(false);
    let mut runtime = Stub(Rc::new(Cell::new(true)), vec![]);
    let mut full = &mut [][..];
    let error = serve_with(
        &["run".into()],
        &defaults,
        None,
        &mut runtime,
        &mut full,
        &mut vec![],
        &failed,
    )
    .unwrap_err();
    assert!(failed.get());
    assert_eq!(error.code, "OSERROR");
}
