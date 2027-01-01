use super::*;
use agiw_orchestrator_mcp::eci_fast_check::values::s;
use Value::Array;

#[test]
// peer_feed.py: def _failure(exc)
fn reasons_and_fixed_diagnostics() {
    let home = temp();
    let mut inputs = Vec::new();
    let mut actual = Vec::new();
    let mut random = rng();
    for reason in REASON_CODES.into_iter().chain(["", "not-a-reason"]) {
        inputs.push(Array(vec![s("reason"), Value::Null, s(reason)]));
        actual.push(outcome(Ok(Value::String(
            FeedError::unavailable(reason).message,
        ))));
    }
    let mut add = |name: &str, arg: Value, exc: FeedError| {
        inputs.push(Array(vec![s("exception"), s(name), arg]));
        let (state, detail) = failure(&exc);
        actual.push(outcome(Ok(Array(vec![
            s(failure_reason(&exc)),
            Array(vec![s(state), Value::String(detail)]),
            link_failure_source(&exc),
        ]))));
    };
    for no in [
        1, 2, 5, 13, 16, 17, 20, 21, 22, 24, 28, 30, 32, 40, 60, 61, 62, 63, 64, 65, 99, 100, 101,
        110, 111, 999,
    ] {
        add(
            "errno",
            Value::integer(no.into()),
            FeedError::io(std::io::Error::from_raw_os_error(no), None),
        );
    }
    for cause in [
        "Mac model inventory unknown (LM Studio inventory and activity both unavailable)",
        "Mac model inventory incomplete",
        "Mac model instance inventory incomplete",
        "Mac model loaded state unknown",
        "Mac model inventory contains an unpublishable identifier",
        "fixture",
    ] {
        add(
            "InventoryUnknown",
            s(cause),
            FeedError::new("InventoryUnknown", cause),
        );
    }
    let message = PyStr::from("x".repeat(119)) + &surrogate(0xd800) + "y";
    add(
        "ValueError",
        Value::string(&message),
        FeedError::new("ValueError", message),
    );
    let classes = [
        "InventoryUnknown",
        "LinkUnavailable",
        "FeedUnavailable",
        "FileNotFoundError",
        "PermissionError",
        "TimeoutError",
        "UnicodeError",
        "OSError",
        "ConnectionRefusedError",
        "ValueError",
        "TypeError",
        "KeyError",
        "OverflowError",
        "RuntimeError",
        "ShareRefused",
    ];
    for i in 0..cases() + classes.len() {
        let class = if i < classes.len() {
            classes[i]
        } else {
            *random.choice(&classes)
        };
        let message = match random.below(4) {
            0 => "record too large".into(),
            1 => random.choice(&REASON_CODES).to_string(),
            2 => "💻".repeat(129),
            _ => fuzz_support::soup(&mut random, 12),
        };
        add(class, s(&message), FeedError::new(class, message));
    }
    let expected = oracle(include_str!("publisher.pyfragment"), home.path(), &inputs);
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(*got, want, "case {index} {:?}", inputs[index]);
    }
}

// peer_feed.py: def _run(self)
fn lifecycle(root: &Path, enabled: bool, interval: f64) -> Value {
    use std::sync::{mpsc, Arc, Mutex};
    use Value::{Bool, Float};
    let mut options = PublisherOptions::new("example");
    options.enabled = enabled;
    options.share_root = root.to_owned();
    options.version = Some("1.0".into());
    options.enabled_by = "config.json publishStatus".into();
    options.interval = interval;
    options.config_source = Some(Value::object(vec![("id", s("config"))]));
    let clock = Arc::new(Mutex::new(0.0));
    let current = clock.clone();
    let (started, entered) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let publisher = PresencePublisher::with_callbacks(
        options,
        move || *current.lock().unwrap(),
        move |o, snapshot| {
            if snapshot.contains_key("wait") {
                started.send(()).unwrap();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
            let doc = share_presence_at(
                snapshot,
                &o.host,
                o.version.as_deref(),
                o.dashboard_port,
                1000.0,
            )?;
            write_presence(&doc, &o.share_root, o.require_mount)
        },
    );
    let mut trace = vec![Array(publisher.sources())];
    publisher.link_failed(&FeedError::io(std::io::Error::from_raw_os_error(13), None));
    trace.push(Array(publisher.sources()));
    let mut snapshot = Value::object(vec![
        ("activityKnown", Bool(true)),
        ("sampledAt", Float(1000.0)),
        ("models", Array(vec![])),
    ]);
    let fail = || Err(FeedError::new("RuntimeError", "fixture"));
    trace.push(Bool(publisher.offer(|| Ok(None)).expect("offer")));
    trace.push(Array(publisher.sources()));
    if enabled {
        *clock.lock().unwrap() = interval;
        trace.push(Bool(publisher.offer(fail).expect("offer")));
        trace.push(Array(publisher.sources()));
        *clock.lock().unwrap() = 3.0 * interval;
        trace.push(Bool(
            publisher
                .offer(|| Ok(Some(snapshot.clone())))
                .expect("offer"),
        ));
        trace.push(Bool(publisher.wait_idle(10.0)));
        trace.push(Bool(publisher.offer(fail).expect("offer")));
        *clock.lock().unwrap() += interval / 2.0;
        trace.push(Array(publisher.sources()));
        trace.push(Value::string(
            fs::read_to_string(root.join("llm-lab/status/agiw-peers/example.json")).unwrap(),
        ));
        *clock.lock().unwrap() = 5.0 * interval;
        trace.push(Bool(
            publisher
                .offer(|| Ok(Some(Value::object(vec![("sampledAt", Float(1000.0))]))))
                .expect("offer"),
        ));
        trace.push(Bool(publisher.wait_idle(10.0)));
        trace.push(Array(publisher.sources()));
        *clock.lock().unwrap() = 7.0 * interval;
        snapshot.set("wait", Bool(true));
        trace.push(Bool(publisher.offer(|| Ok(Some(snapshot))).expect("offer")));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        *clock.lock().unwrap() += interval + 6.5;
        trace.push(Bool(publisher.wait_idle(0.0)));
        trace.push(Bool(publisher.offer(fail).expect("offer")));
        trace.push(Array(publisher.sources()));
        release.send(()).unwrap();
        trace.push(Bool(publisher.wait_idle(10.0)));
        trace.push(Array(publisher.sources()));
    }
    publisher.close();
    *clock.lock().unwrap() += interval;
    trace.push(Bool(publisher.offer(fail).expect("offer")));
    Array(trace)
}

#[test]
// peer_feed.py: def offer(self, read_snapshot)
fn one_writer_until_idle() {
    let home = temp();
    let root = home.path().join("tree");
    fs::create_dir_all(root.join("llm-lab/status")).unwrap();
    let mut inputs = Vec::new();
    let mut answers = Vec::new();
    for interval in [
        0.00001, 0.0001, 0.5, 0.125, 1.0, 1.234567, 10.0, 120.5, 999999.0, 1e6, 1e8, 12.0,
    ] {
        let enabled = interval != 12.0;
        inputs.push(Array(vec![Value::Bool(enabled), Value::Float(interval)]));
        answers.push(outcome(Ok(lifecycle(&root, enabled, interval))));
    }
    let expected = oracle(include_str!("lifecycle.pyfragment"), home.path(), &inputs);
    for (index, (got, want)) in answers.iter().zip(expected).enumerate() {
        assert_eq!(*got, want, "case {index}");
    }
}

#[test]
fn panic_in_write_releases_publisher_for_next_offer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut options = PublisherOptions::new("fixture");
    options.interval = 0.;
    let first = AtomicBool::new(true);
    let publisher = PresencePublisher::with_callbacks(
        options,
        || 0.,
        move |_, _| {
            assert!(!first.swap(false, Ordering::Relaxed));
            Ok(())
        },
    );
    for live in [false, true] {
        assert!(publisher.offer(|| Ok(Some(s("sample")))).unwrap());
        assert!(publisher.wait_idle(2.));
        let row = publisher.sources().pop().unwrap();
        assert_eq!(row.get("state") == Some(&s("live")), live);
    }
    publisher.close();
}

#[test]
fn publisher_clock_panics_release_busy_and_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut options = PublisherOptions::new("fixture");
    options.interval = 0.;
    let calls = AtomicUsize::new(0);
    let publisher = PresencePublisher::with_callbacks(
        options,
        move || {
            if std::thread::current().name() == Some("agiw-presence") {
                assert!(!matches!(calls.fetch_add(1, Ordering::Relaxed), 0 | 2));
            }
            0.
        },
        |_, _| Ok(()),
    );
    for live in [false, false, true] {
        assert!(publisher.offer(|| Ok(Some(s("sample")))).unwrap());
        assert!(publisher.wait_idle(2.));
        assert_eq!(
            publisher.sources().pop().unwrap().get("state") == Some(&s("live")),
            live
        );
    }
}
