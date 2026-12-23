use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};

#[test]
// auto_unload.py: def _ensure_owner(self, reseed=True)
fn concurrent_takeover_has_one_owner_and_callback() {
    let home = Temp(urandom::mkdtemp("auto-owners-").expect("mkdtemp"));
    if std::env::var_os("AGIW_TEST_TAKEOVER").is_none() {
        let root = home.0.to_str().unwrap().to_owned();
        let result = process::run(
            &[
                std::env::current_exe().unwrap().to_str().unwrap().into(),
                "--exact".into(),
                "safety::concurrent_takeover_has_one_owner_and_callback".into(),
            ],
            Some(&home.0),
            &[
                ("AGIW_TEST_TAKEOVER".into(), "1".into()),
                ("HOME".into(), root.clone()),
                ("TMPDIR".into(), root),
            ],
            Duration::from_secs(10),
        );
        let process::Outcome::Exited {
            code: Some(0),
            stdout,
            stderr,
        } = &result
        else {
            panic!("concurrent takeover failed: {result:?}");
        };
        assert!(stdout.contains("test result: ok. 1 passed;"));
        assert!(stderr.is_empty());
        return;
    }
    let clock = Arc::new(AtomicU64::new(100));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let make = || {
        let calls = calls.clone();
        let clock = clock.clone();
        let mut options = Options::new(&home.0, move |id| {
            calls.lock().unwrap().push(id.to_owned());
            Ok(Value::Null)
        });
        options.config_path = home.0.join("config");
        options.journal_path = home.0.join("journal");
        options.clock = Box::new(move || Ok(clock.load(Ordering::SeqCst) as f64));
        options.now = Box::new(|| Ok(1000.0));
        AutoUnloader::new(options)
    };
    fs::write(
        home.0.join("config"),
        r#"{"enabled":true,"idleMinutes":5,"tightIdleMinutes":1}"#,
    )
    .unwrap();
    let owner = make();
    let contenders = [make(), make()];
    let mut sample = scenarios::snapshot(vec![scenarios::row("x")]);
    sample.set("sampledAt", Value::Float(1000.0));
    let busy = Value::string("another Monitor owns auto-unload");
    for time in (100..160).step_by(10) {
        clock.store(time, Ordering::SeqCst);
        for contender in &contenders {
            assert_eq!(contender.tick(&sample).get("blocked"), Some(&busy));
        }
    }
    clock.store(160, Ordering::SeqCst);
    let ready = Barrier::new(3);
    let go = Barrier::new(3);
    std::thread::scope(|scope| {
        for contender in &contenders {
            scope.spawn(|| {
                ready.wait();
                go.wait();
                contender.tick(&sample);
            });
        }
        ready.wait();
        owner.close();
        go.wait();
    });
    let states = contenders.each_ref().map(AutoUnloader::state);
    for reason in [busy, Value::Null] {
        assert_eq!(
            states
                .iter()
                .filter(|s| s.get("blocked") == Some(&reason))
                .count(),
            1
        );
    }
    assert_eq!(*calls.lock().unwrap(), ["x"]);
    let journal = fs::read_to_string(home.0.join("journal")).unwrap();
    assert_eq!(journal.lines().count(), 1);
    assert_eq!(json(&journal).get("instanceId"), Some(&Value::string("x")));
}

// test_auto_unload.py: def test_module_has_no_load_or_process_path(self)
fn check_source(path: &Path) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            check_source(&entry.unwrap().path());
        }
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        let source = fs::read_to_string(path).unwrap();
        let compact = source
            .split_whitespace()
            .collect::<String>()
            .replace("std::process::id()", "");
        for needle in [
            "Command",
            "std::process",
            "crate::process",
            "process::",
            "std::net",
            "::net::",
            "TcpStream",
            "UdpSocket",
            "UnixStream",
            "UnixListener",
            "UnixDatagram",
            "SocketAddr",
            "http_client",
            "telemetry_live",
            "mem_guard_cli",
            "pc_tunnel",
            "http://",
            "https://",
            "kill",
            "signal",
            "SIGSTOP",
            "SIGCONT",
            "model_control",
            "\"load\"",
            "\"unload\"",
        ] {
            assert!(
                !compact.contains(needle),
                "{} contains {needle}",
                path.display()
            );
        }
    }
}

#[test]
// test_auto_unload.py: def test_module_has_no_load_or_process_path(self)
fn module_has_no_load_or_process_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/auto_unload");
    check_source(&root.with_extension("rs"));
    check_source(&root);
}
