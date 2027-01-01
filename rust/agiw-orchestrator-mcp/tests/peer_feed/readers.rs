use super::*;
use std::cell::RefCell;
use std::os::unix::fs::symlink;
use std::sync::mpsc;
use Value::{Array, Bool, Float, Null};

const SCRIPT: &str = include_str!("readers.pyfragment");
const WAIT: Duration = Duration::from_secs(5);
const WINDOWS: &str = r#"{"schemaVersion":1,"host":"windows","health":"ok","models":[],"observedAt":"1970-01-01T00:00:00.001Z"}"#;

// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
fn write_report(directory: &Path, name: &str, platform: &str, host: &str, stamp: &str) {
    let data = format!(
        r#"{{"schemaVersion":1,"kind":"agiw-peer","platform":"{platform}","host":"{host}","health":"ok","models":[],"modelsTotal":0,"observedAt":"1970-01-01T00:00:{stamp}Z"}}"#
    );
    fs::write(directory.join(format!("{name}.json")), data).unwrap();
}

// peer_feed.py: def from_share_hosts(now, root=None, anchor=None)
fn folders(home: &Path) {
    let peers = |name: &str| {
        let dir = home.join(name).join("agiw-peers");
        fs::create_dir_all(&dir).unwrap();
        dir
    };
    let legacy = |name: &str| home.join(name).join("windows-status.json");
    fs::create_dir(home.join("empty")).unwrap();
    fs::create_dir(home.join("legacy")).unwrap();
    fs::write(legacy("legacy"), WINDOWS).unwrap();
    fs::write(home.join("file"), b"x").unwrap();
    symlink("legacy", home.join("link")).unwrap();
    fs::create_dir(home.join("linked")).unwrap();
    symlink("../legacy", home.join("linked/agiw-peers")).unwrap();
    fs::create_dir(home.join("plain")).unwrap();
    fs::write(home.join("plain/agiw-peers"), b"x").unwrap();
    let filtered = peers("filtered");
    symlink(legacy("legacy"), filtered.join("alias.json")).unwrap();
    fs::create_dir(filtered.join("dir.json")).unwrap();
    fs::write(filtered.join(".hidden.json"), WINDOWS).unwrap();
    fs::write(filtered.join("bad+name.json"), WINDOWS).unwrap();
    symlink(legacy("legacy"), legacy("filtered")).unwrap();
    let fallback = peers("fallback");
    fs::write(fallback.join("broken.json"), b"not json").unwrap();
    fs::write(fallback.join("large.json"), vec![b' '; MAX_FILE + 1]).unwrap();
    write_report(&fallback, "pc", "windows", "different", "00");
    fs::write(legacy("fallback"), WINDOWS).unwrap();
    let mixed = peers("mixed");
    write_report(&mixed, "pc", "windows", "pc", "00.002");
    write_report(&mixed, "laptop", "macos", "laptop", "00.004");
    write_report(&mixed, "other", "linux", "other", "00.003");
    write_report(&mixed, "secondary", "windows", "secondary", "00.008");
    fs::write(legacy("mixed"), WINDOWS).unwrap();
    let stale = peers("stale");
    write_report(&stale, "old", "windows", "old", "00");
    write_report(&stale, "new", "windows", "new", "35");
    fs::create_dir(legacy("stale")).unwrap();
    let flood = peers("flood");
    for i in 0..=PEER_SCAN_LIMIT {
        fs::write(flood.join(format!("junk-{i}")), b"").unwrap();
    }
    fs::write(legacy("flood"), WINDOWS).unwrap();
    let capped = peers("capped");
    for i in 0..=PEER_MAX_FILES {
        let name = format!("pc-{i:02}");
        write_report(&capped, &name, "windows", &name, "01");
        fs::File::open(capped.join(format!("{name}.json")))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
    }
    let bad = peers("broken");
    fs::write(bad.join("sample.json"), b"{").unwrap();
    fs::write(legacy("broken"), [0xff, 0xfb]).unwrap();
}

#[test]
// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
fn bounded_share_reads() {
    let home = temp();
    folders(home.path());
    let mut random = rng();
    let mut trials = vec![
        ("missing", "", 0.0),
        ("empty", "", 0.0),
        ("legacy", "empty", 0.0),
        ("legacy", "", 0.0),
        ("file", "", 0.0),
        ("link", "", 0.0),
        ("link/child", "", 0.0),
        ("linked", "", 0.0),
        ("plain", "", 0.0),
        ("filtered", "", 0.0),
        ("fallback", "", 0.0),
        ("mixed", "", 0.0),
        ("mixed", "", 30.005),
        ("stale", "", 31.0),
        ("stale", "", 35.0),
        ("flood", "", 0.0),
        ("capped", "", 1.0),
        ("broken", "", 0.0),
    ];
    for _ in 0..cases() {
        let root = *random.choice(&["legacy", "fallback", "mixed", "stale", "broken", "filtered"]);
        let now = random.below(75_000) as f64 / 1000.0 - 5.0;
        trials.push((root, if random.below(2) == 0 { root } else { "" }, now));
    }
    assert_eq!(trials.len(), 18 + cases());
    let mut inputs = Vec::new();
    let mut answers = Vec::new();
    for (root, anchor, now) in trials {
        let path = home.path().join(root);
        let base = home.path().join(anchor);
        for (name, row) in [
            (
                "from_share",
                from_share(now, Some(&path), Some(&base)).map(|v| v.unwrap_or(Null)),
            ),
            (
                "from_share_hosts",
                from_share_hosts(now, Some(&path), Some(&base)).map(Array),
            ),
        ] {
            inputs.push(Array(vec![
                Value::string(name),
                Value::string(root),
                Value::string(anchor),
                Float(now),
            ]));
            answers.push(outcome(row));
        }
    }
    let expected = oracle(SCRIPT, home.path(), &inputs);
    for ((input, actual), wanted) in inputs.iter().zip(answers).zip(expected) {
        assert_eq!(actual, wanted, "{input:?}");
    }
}

// peer_feed.py: def read(self, now)
fn share_value((state, value, note): ShareRead) -> Value {
    Array(vec![
        Value::string(state),
        value.unwrap_or(Null),
        note.map_or(Null, Value::String),
    ])
}

// peer_feed.py: def read(self, now)
fn reply(action: &str, now: f64) -> FeedResult<Option<Value>> {
    match action {
        "refused" => Err(FeedError::new("ShareRefused", "fixture refusal")),
        "error" => Err(FeedError::new("OSError", "fixture error")),
        "empty" => Ok(None),
        "ok" => Ok(Some(Value::object(vec![("ageSeconds", Float(now))]))),
        _ => unreachable!(),
    }
}

// peer_feed.py: def read(self, now)
fn blocked(multiple: bool) -> Value {
    let (entered, trace) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let (done, finish) = mpsc::channel();
    let block = move |now: f64| {
        entered.send(now).unwrap();
        wait.recv_timeout(WAIT).unwrap();
        done.send(()).unwrap();
    };
    let (first, second, now) = if multiple {
        let reader = HostShareReader::new();
        let first = reader.read_with(1.0, Duration::ZERO, move |now| {
            block(now);
            Ok(Vec::new())
        });
        let now = trace.recv_timeout(WAIT).unwrap();
        let second = reader.read_with(2.0, WAIT, |_| Ok(Vec::new()));
        (outcome(first.map(Array)), outcome(second.map(Array)), now)
    } else {
        let reader = ShareReader::new();
        let first = reader.read_with(1.0, Duration::ZERO, move |now| {
            block(now);
            Ok(None)
        });
        let now = trace.recv_timeout(WAIT).unwrap();
        let second = reader.read_with(2.0, WAIT, |_| Ok(None));
        (
            outcome(first.map(share_value)),
            outcome(second.map(share_value)),
            now,
        )
    };
    release.send(()).unwrap();
    finish.recv_timeout(WAIT).unwrap();
    Array(vec![first, second, Array(vec![Float(now)])])
}

#[test]
// peer_feed.py: def read(self, now)
fn thread_start_failure_and_retry() {
    let mut oracle = suite_oracle::Oracle::new(include_str!("thread_start.pyfragment"));
    let fail: ThreadStart = |_, _| Err(std::io::Error::other("fixture"));
    let host = HostShareReader::new();
    let single = ShareReader::new();
    let hosts = |now| host.read_with_start(now, WAIT, |_| Ok(vec![]), fail);
    let share = |now| single.read_with_start(now, WAIT, |_| Ok(None), fail);
    let mut actual = Vec::new();
    for _ in 0..2 {
        actual.push(outcome(hosts(0.0).map(Array)));
        actual.push(outcome(share(0.0).map(share_value)));
    }
    actual.push(outcome(
        peer_feeds_with(0.0, "", |_| Ok(vec![]), hosts).map(Array),
    ));
    actual
        .push(outcome(windows_feed_with(0.0, |_| Ok(None), share).map(
            |(row, source)| Array(vec![row.unwrap_or(Null), source]),
        )));
    let mut options = PublisherOptions::new("example");
    options.share_root = oracle.home.clone();
    options.interval = 0.0;
    let publisher = PresencePublisher::with_callbacks(options, || 0.0, |_, _| Ok(()));
    for _ in 0..2 {
        actual.push(outcome(
            publisher
                .offer_with_start(|| Ok(Some(Bool(true))), fail)
                .map(Bool),
        ));
    }
    actual.push(Bool(publisher.wait_idle(0.0)));
    actual.push(Array(publisher.sources()));
    assert_eq!(Array(actual), oracle.ask(&Null));
}

#[test]
// peer_feed.py: def read(self, now)
fn disconnected_share_reader_can_retry() {
    let reader = ShareReader::new();
    let result = reader.read_with_start(0.0, WAIT, |_| Ok(None), |_, _| Ok(()));
    assert_eq!(
        result,
        Err(FeedError::new("RuntimeError", "share reader failed"))
    );
    let retry = reader.read_with_start(
        0.0,
        WAIT,
        |_| Ok(None),
        |_, run| {
            run();
            Ok(())
        },
    );
    assert_eq!(retry, Ok(("ok", None, None)));
}

#[test]
// peer_feed.py: def read(self, now)
fn reader_results_and_single_inflight_read() {
    let home = temp();
    let mut inputs = Vec::new();
    let mut answers = Vec::new();
    for multiple in [false, true] {
        for action in ["ok", "empty", "refused", "error", "timeout"] {
            inputs.push(Array(vec![
                Value::string("reader"),
                Bool(multiple),
                Value::string(action),
            ]));
            let result = if action == "timeout" {
                Ok(blocked(multiple))
            } else if multiple {
                HostShareReader::new()
                    .read_with(2.5, WAIT, move |now| {
                        reply(action, now).map(|v| v.into_iter().collect())
                    })
                    .map(Array)
            } else {
                ShareReader::new()
                    .read_with(2.5, WAIT, move |now| reply(action, now))
                    .map(share_value)
            };
            answers.push(outcome(result));
        }
    }
    assert_eq!(answers, oracle(SCRIPT, home.path(), &inputs));
}

#[test]
// peer_feed.py: def windows_feed(now)
fn windows_lan_priority_and_share_fallbacks() {
    let home = temp();
    let mut random = rng();
    let mut inputs = Vec::new();
    let mut answers = Vec::new();
    let report = |host: &str, age: f64| {
        Value::object(vec![
            ("host", Value::string(host)),
            ("ageSeconds", Float(age)),
        ])
    };
    let mut check = |lan: usize, share: usize, age: f64| {
        let (action, value) = match lan {
            0 => ("ok", Some(report("pc", age))),
            1 => ("ok", Some(report("", age))),
            2 => ("empty", None),
            3 => ("unverified", None),
            _ => ("error", None),
        };
        let shared: ShareRead = match share {
            0 => ("ok", Some(report("pc", age)), None),
            1 => ("ok", Some(report("", age)), None),
            2 => ("ok", None, None),
            3 => ("stuck", None, None),
            4 => ("error", None, None),
            _ => ("error", None, Some("folder refused".into())),
        };
        inputs.push(Array(vec![
            Value::string("windows_feed"),
            Value::string(action),
            value.clone().unwrap_or(Null),
            share_value(shared.clone()),
        ]));
        let trace = RefCell::new(Vec::new());
        let (feed, source) = windows_feed_with(
            14.5,
            |now| {
                trace
                    .borrow_mut()
                    .push(Array(vec![Value::string("lan"), Float(now)]));
                match action {
                    "unverified" => Err(FeedError::new("LinkUnavailable", "fixture refusal")),
                    "error" => Err(FeedError::new("TimeoutError", "fixture error")),
                    _ => Ok(value),
                }
            },
            |now| {
                trace
                    .borrow_mut()
                    .push(Array(vec![Value::string("share"), Float(now)]));
                Ok(shared)
            },
        )
        .expect("share reader");
        answers.push(outcome(Ok(Array(vec![
            Array(vec![feed.unwrap_or(Null), source]),
            Array(trace.into_inner()),
        ]))));
    };
    for lan in 0..5 {
        for share in 0..6 {
            check(lan, share, 0.0);
        }
    }
    for _ in 0..cases() {
        check(
            random.below(5),
            random.below(6),
            random.below(300) as f64 / 10.0,
        );
    }
    assert_eq!(inputs.len(), 30 + cases());
    assert_eq!(answers, oracle(SCRIPT, home.path(), &inputs));
}

#[test]
// peer_feed.py: def from_share(now, root=None, anchor=None, *, _all_hosts=False)
fn bounded_share_reads_permission_fallback_and_repeat_scans() {
    use std::os::unix::fs::PermissionsExt;

    let home = temp();
    let mut inputs = Vec::new();
    let mut answers = Vec::new();
    let mut peers = Vec::new();

    for mode in [0o400, 0o600] {
        let name = format!("mode_{mode:o}");
        let path = home.path().join(&name);
        let peer_dir = path.join("agiw-peers");
        fs::create_dir_all(&peer_dir).unwrap();
        write_report(&peer_dir, "pc", "windows", "pc", "00.002");
        fs::write(path.join("windows-status.json"), WINDOWS).unwrap();
        fs::set_permissions(&peer_dir, fs::Permissions::from_mode(mode)).unwrap();
        peers.push(peer_dir);

        let root = home.path().join(&name);
        let base = home.path().join("");
        for (label, row) in [
            (
                "from_share",
                from_share(0.0, Some(&root), Some(&base)).map(|v| v.unwrap_or(Null)),
            ),
            (
                "from_share_hosts",
                from_share_hosts(0.0, Some(&root), Some(&base)).map(Array),
            ),
        ] {
            inputs.push(Array(vec![
                Value::string(label),
                Value::string(&name),
                Value::string(""),
                Float(0.0),
            ]));
            answers.push(outcome(row));
        }
    }

    let expected = oracle(SCRIPT, home.path(), &inputs);

    for peer_dir in peers {
        fs::set_permissions(&peer_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    for ((input, actual), wanted) in inputs.iter().zip(answers).zip(expected) {
        assert_eq!(actual, wanted, "{input:?}");
    }

    let folder_name = "repeat_scan";
    let folder_path = home.path().join(folder_name);
    fs::create_dir_all(&folder_path).unwrap();
    write_report(&folder_path, "pc", "windows", "pc", "00.002");
    let folder = fs::File::open(&folder_path).unwrap();
    let first = agiw_posix_sys::peer_feed::entries(&folder, 10).unwrap();
    let second = agiw_posix_sys::peer_feed::entries(&folder, 10).unwrap();
    assert_eq!(first, second);
}

#[test]
fn panic_after_reader_timeout_releases_flight() {
    let reader = HostShareReader::new();
    let (release, wait) = mpsc::channel();
    let err = reader
        .read_with(0., Duration::ZERO, move |_| {
            wait.recv_timeout(WAIT).unwrap();
            panic!("late reader");
        })
        .unwrap_err();
    assert_eq!(err, FeedError::unavailable("timeout"));
    release.send(()).unwrap();
    let deadline = std::time::Instant::now() + WAIT;
    while reader.read_with(0., WAIT, |_| Ok(vec![])).is_err() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}
