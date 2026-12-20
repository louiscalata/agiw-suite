mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::{
    eci_fast_check::values::{num, s},
    json::{self, Value},
    pair_status::{self as pair, Pattern},
    process::{self, Outcome},
    urandom,
};
use fuzz_support::{soup, XorShift64Star};
use std::fs::{self, File};
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use Value::{Array, Bool, Float, Null};

const SCRIPT: &str = include_str!("pair_status.pyfragment");
const NOW: f64 = 1_704_067_200.0;
const UUID: &str = "12345678-1234-1234-1234-123456789abc";

struct Suite {
    home: PathBuf,
    requests: String,
    expected: Vec<(&'static str, String)>,
}

impl Drop for Suite {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

impl Suite {
    // pair_status.py: def read_pair_files(root=None)
    fn new() -> Self {
        Self {
            home: urandom::mkdtemp("pair-status-").expect("mkdtemp"),
            requests: String::new(),
            expected: Vec::new(),
        }
    }

    // pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
    fn case(&mut self, name: &'static str, args: Vec<Value>, result: Result<Value, pair::Error>) {
        self.requests.push_str(&json::dumps(
            &Array(vec![s(name), Array(args)]),
            json::DUMPS_COMPACT,
        ));
        self.requests.push('\n');
        let expected = match result {
            Ok(value) => Value::object(vec![("value", value)]),
            Err(e) => Value::object(vec![
                ("code", s(e.code)),
                ("message", Value::string(e.message)),
            ]),
        };
        self.expected.push((
            name,
            json::dumps(
                &Array(vec![expected, s(""), s("")]),
                json::DUMPS_COMPACT_SORTED,
            ),
        ));
    }

    // pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
    fn check(&self) {
        python_version::require_python();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        fs::write(self.home.join("requests"), &self.requests).unwrap();
        let home = self.home.to_str().unwrap();
        let outcome = process::run(
            &[
                python_version::python()
                    .to_str()
                    .expect("python3 path")
                    .into(),
                "-I".into(),
                "-B".into(),
                "-c".into(),
                SCRIPT.into(),
                root.to_str().unwrap().into(),
            ],
            Some(&self.home),
            &[
                ("HOME".into(), home.into()),
                ("TMPDIR".into(), home.into()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
            ],
            Duration::from_secs(60),
        );
        let Outcome::Exited {
            code,
            stdout,
            stderr,
        } = outcome
        else {
            panic!("oracle did not exit")
        };
        assert_eq!(code, Some(0), "{stderr}");
        assert_eq!(stderr, "", "exit {code:?}: {stderr}");
        assert_eq!(stdout.lines().count(), self.expected.len());
        for (i, ((name, want), got)) in self.expected.iter().zip(stdout.lines()).enumerate() {
            assert_eq!(want, got, "{name} case {i}");
        }
    }
}

// pair_status.py: def _text(value, pattern=_TEXT)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_baad, |s| s.parse().unwrap());
    let n = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().unwrap());
    (XorShift64Star::new(seed), n)
}

// pair_status.py: def _json(data)
fn wire(bytes: Option<&[u8]>) -> Value {
    bytes.map_or(Null, |v| {
        Value::String(v.iter().copied().map(char::from).collect())
    })
}

#[test]
// pair_status.py: def _epoch_seconds(value)
fn scalar_parity() {
    let (mut rng, n) = corpus();
    let mut suite = Suite::new();
    let mut values = vec![
        Null,
        Bool(false),
        Bool(true),
        Array(vec![]),
        Value::object(vec![]),
        num(0),
        num(65535),
        Float(NOW),
        num(1577836799),
        num(1577836800),
        num(4102444800),
        num(4102444801),
        num(4102444800000),
        num(4102444800001),
        num(1704067200123),
        Value::Integer("9".repeat(400)),
        s(""),
        s(" "),
        s("a._:-"),
        s("a/b@c+-"),
        s("x".repeat(32)),
        s("x".repeat(33)),
        s("x".repeat(80)),
        s("x".repeat(81)),
        s("x".repeat(160)),
        s("x".repeat(161)),
        s("2024-02-29T01:02:03.123456789Z"),
        s("2023-02-29T00:00:00Z"),
        s("2024-01-01T00:00:00Z"),
        s("2024-01-01T00:00:60Z"),
        s("2024-01-01T00:00:00.1234567890Z"),
        s("２０２４-01-01T00:00:00.１Z"),
        s("2024-01-01T00:00:00+00:00"),
        s("2024-01-01T00:00:00.Z"),
    ];
    assert_eq!(values.len(), 34);
    for _ in 0..n {
        let y = 1999 + rng.below(40);
        let day = rng.below(35);
        let sec = rng.below(65);
        let raw = soup(&mut rng, 10);
        values.push(
            rng.choice(&[
                s(&raw),
                s(format!("{y}-02-{day:02}T00:00:{sec:02}.{day}Z")),
                num(1704067200999 - day),
                num(3000 * day),
            ])
            .clone(),
        );
    }
    let ages = [
        None,
        Some(NOW + 5.0),
        Some(NOW + 5.001),
        Some(NOW - 30.0),
        Some(NOW - 30.001),
        Some(NOW - 2.25),
        Some(NOW - 1.75),
    ];
    for (i, value) in values.iter().enumerate() {
        for (j, p) in [Pattern::Text, Pattern::Word, Pattern::Model]
            .into_iter()
            .enumerate()
        {
            suite.case(
                "_text",
                vec![value.clone(), num(j)],
                Ok(pair::text(Some(value), p).map_or(Null, Value::string)),
            );
        }
        suite.case(
            "_int",
            vec![value.clone(), num(0), num(65535)],
            Ok(pair::integer(Some(value), 0, 65535).map_or(Null, Value::integer)),
        );
        suite.case("_bool", vec![value.clone()], Ok(pair::boolean(Some(value))));
        suite.case(
            "_epoch_seconds",
            vec![value.clone()],
            pair::epoch_seconds(Some(value)).map(|v| v.map_or(Null, Float)),
        );
        suite.case(
            "_iso_seconds",
            vec![value.clone()],
            Ok(pair::iso_seconds(Some(value)).map_or(Null, Float)),
        );
        let at = if i < ages.len() {
            ages[i]
        } else {
            Some(NOW + 10.0 - rng.below(50000) as f64 / 1000.0)
        };
        let args = vec![at.map_or(Null, Float), Float(NOW)];
        suite.case(
            "_raw_age",
            args.clone(),
            Ok(pair::raw_age(at, NOW).map_or(Null, Float)),
        );
        suite.case("_age", args, Ok(pair::age(at, NOW)));
        let body = if i % 2 == 0 {
            json::dumps(value, json::DUMPS_COMPACT)
        } else {
            soup(&mut rng, 8)
        };
        let bytes = match i {
            0 => None,
            1 => Some(&b"\xff"[..]),
            _ => Some(body.as_bytes()),
        };
        suite.case("_json", vec![wire(bytes)], Ok(pair::parse_json(bytes)));
    }
    suite.check();
}

// pair_status.py: def _members(value)
fn member() -> Value {
    Value::object(vec![
        ("nodeUuid", s(UUID)),
        ("admissionEpoch", num(2)),
        ("name", s("alpha")),
        ("state", s("member")),
    ])
}

// pair_status.py: def _node(row, now)
fn discovery(last: Value, loaded: Value) -> Value {
    Value::object(vec![
        ("name", s("alpha")),
        ("hostUuid", s(UUID)),
        ("lastSeen", last),
        ("trusted", Bool(true)),
        ("clustered", num(0)),
        (
            "modelsByEngine",
            Value::object(vec![
                ("Z", Array(vec![num(1)])),
                ("a", Array(vec![])),
                ("not valid", Array(vec![])),
            ]),
        ),
        ("loadedByEngine", Value::object(vec![("m", loaded)])),
    ])
}

// pair_status.py: def _engine_rows(value)
fn engine(port: Value) -> Value {
    Value::object(vec![
        ("engine", s("runtime")),
        ("installed", Bool(true)),
        ("healthy", num(1)),
        ("running", Bool(false)),
        ("port", port),
    ])
}

// pair_status.py: def _tail(data, truncated, now)
fn event(message: &str, payload: Value) -> String {
    json::dumps(
        &Value::object(vec![
            ("time", s("2024-01-01T00:00:00.001Z")),
            ("message", s(message)),
            ("data", payload),
        ]),
        json::DUMPS_COMPACT,
    )
}

// pair_status.py: def _tail(data, truncated, now)
fn as_value(tail: pair::Tail) -> Value {
    Value::object(vec![
        ("lines", num(tail.lines)),
        ("skipped", num(tail.skipped)),
        ("newest", tail.newest.map_or(Null, Float)),
        ("discovery", tail.discovery),
        ("discoveryAt", tail.discovery_at.map_or(Null, Float)),
        ("polls", tail.polls),
    ])
}

// pair_status.py: def _workloads(value, names, now)
fn workload(state: Value) -> Value {
    Value::object(vec![
        ("engine", s("run")),
        ("state", state),
        ("scheduledOn", s(UUID)),
        ("createdAt", num(1704067170000)),
        ("startedAt", num(1704067199)),
        ("completedAt", num(1704067210)),
    ])
}

#[test]
// pair_status.py: def _node(row, now)
fn projection_parity() {
    let (mut rng, n) = corpus();
    let mut suite = Suite::new();
    for i in 0..n + 16 {
        let noise = s(soup(&mut rng, 6));
        let broken = rng
            .choice(&[
                Null,
                Bool(true),
                noise.clone(),
                Float(2.0),
                num(70000),
                Array(vec![]),
            ])
            .clone();
        let mut item = member();
        if i >= 6 {
            item.set(
                rng.choice(&["state", "name", "admissionEpoch", "nodeUuid"]),
                broken.clone(),
            )
        }
        let members = match i {
            0 => Null,
            1 => Array(vec![]),
            2 => Array(vec![member(); 16]),
            3 => Array(vec![member(); 17]),
            _ => Array(vec![member(), item]),
        };
        let (items, names, status) = pair::members(&members);
        suite.case(
            "_members",
            vec![members],
            Ok(Array(vec![items, names.clone(), s(status)])),
        );
        let engines = match i {
            0 => Null,
            1 => Array(vec![engine(num(65535)); 9]),
            _ => Array(vec![
                broken.clone(),
                engine(broken.clone()),
                engine(num(rng.below(70000))),
            ]),
        };
        suite.case(
            "_engine_rows",
            vec![engines.clone()],
            Ok(pair::engine_rows(&engines)),
        );
        let last_ms = 1704067200000 - rng.below(60000);
        let last = match i {
            0..=4 => num(1704067170),
            5 => num(1704067205),
            6 => num(1704067206),
            7 => Value::Integer("9".repeat(400)),
            _ => rng.choice(&[broken.clone(), num(last_ms)]).clone(),
        };
        let loaded = match i {
            0..=1 => Array(vec![s("m/q@2+4")]),
            2 => Array(vec![s("bad name")]),
            3 => Array(vec![s("m"); 17]),
            _ => rng
                .choice(&[broken.clone(), Array(vec![noise.clone()]), Array(vec![])])
                .clone(),
        };
        let row = discovery(last, loaded);
        let now = NOW + if i == 1 { 0.001 } else { 0.0 };
        suite.case(
            "_node",
            vec![row.clone(), Float(now)],
            pair::node(&row, now),
        );
        let mut log = format!(
            "bad\n{}\n{}\n{}\n{}\n",
            event("discovery:nodes-changed", Array(vec![row])),
            event(
                &format!("remote engine status polled for {UUID}"),
                Value::object(vec![("engines", engines)])
            ),
            event(" \t", Null),
            soup(&mut rng, 5)
        )
        .into_bytes();
        log.push(255);
        let data = (i != 0).then_some(log.as_slice());
        let truncated = i % 2 == 1;
        suite.case(
            "_tail",
            vec![wire(data), Bool(truncated), Float(now)],
            Ok(as_value(pair::tail(data, truncated, now))),
        );
        let history = match i {
            0 => Array(vec![]),
            1 => Array(vec![Null; 10001]),
            2 => Array(vec![workload(s("ok"))]),
            _ => Array(vec![
                workload(s("ok")),
                workload(rng.choice(&[s("failed"), broken.clone(), noise]).clone()),
            ]),
        };
        let result = pair::workloads(&history, &names, now);
        suite.case("_workloads", vec![history, names, Float(now)], result);
        let status = Value::object(vec![
            ("state", s(if i % 2 == 0 { "up" } else { "unknown" })),
            ("detail", broken.clone()),
            (
                "evidence",
                if i % 4 == 0 {
                    broken.clone()
                } else {
                    Value::object(vec![("a", broken), ("b", Float(1.5))])
                },
            ),
        ]);
        suite.case(
            "source_row",
            vec![status.clone()],
            pair::source_row(&status),
        );
    }
    suite.check();
}

#[test]
// pair_status.py: def source_row(status)
fn mixed_evidence_minimum() {
    let (mut rng, n) = corpus();
    let mut suite = Suite::new();
    let mut compare = |a: Value, b: Value| {
        for (first, second) in [(&a, &b), (&b, &a)] {
            let status = Value::object(vec![(
                "evidence",
                Value::object(vec![("a", first.clone()), ("b", second.clone())]),
            )]);
            let result = pair::source_row(&status);
            suite.case("source_row", vec![status], result);
        }
    };
    let boundary = 1_i128 << 53;
    for sign in [-1, 1] {
        for offset in [0, 1, 3] {
            let i = sign * (boundary + offset);
            compare(Value::integer(i), Float(i as f64));
        }
    }
    compare(Value::integer(boundary + 1), Value::integer(boundary));
    compare(Value::Integer("9".repeat(400)), Float(f64::MAX));
    compare(Value::integer(-1), Float(-1.25));
    compare(Bool(true), Float(1.0));
    for _ in 0..n {
        let sign = if rng.below(2) == 0 { 1 } else { -1 };
        let i = sign * (boundary + rng.below(257) as i128 - 128);
        let f = (i + rng.below(3) as i128 - 1) as f64;
        compare(Value::integer(i), Float(f));
    }
    suite.check();
}

// pair_status.py: def _read(directory_fd, rel, limit, *, tail=False)
fn file_result(file: &pair::Reading) -> Value {
    Array(vec![
        wire(file.data.as_deref()),
        s(file.status),
        file.mtime.map_or(Null, Float),
        Bool(file.truncated),
    ])
}

// pair_status.py: def read_pair_files(root=None)
fn document(data: &pair::Readings) -> Value {
    Array(vec![
        s(data.status),
        Value::object(
            pair::ALLOWED
                .into_iter()
                .filter_map(|name| data.files.get(name).map(|r| (name, file_result(r))))
                .collect(),
        ),
    ])
}

// pair_status.py: def _open_directory(path, *, dir_fd=None)
fn directory_result((file, status): (Option<File>, &str)) -> Value {
    let inode = file.map_or(Null, |f| {
        Value::Integer(f.metadata().unwrap().ino().to_string())
    });
    Array(vec![inode, s(status)])
}

#[test]
// pair_status.py: def _open_directory(path, *, dir_fd=None)
fn directory_paths_at_parent_parity() {
    let mut suite = Suite::new();
    let (mut rng, n) = corpus();
    let root = suite.home.join("parent");
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/file"), []).unwrap();
    symlink("b", root.join("a/link")).unwrap();
    symlink("a", root.join("alias")).unwrap();
    let parent = File::open(&root).unwrap();
    let absolute = root.join("a/b");
    let paths = [
        "..",
        "a/b",
        "./a//b",
        "../parent/a",
        "a/b/..",
        "alias/b",
        "a/link",
        "a/file",
        "a/missing",
        "a/file/b",
        "a/\0",
        "",
        absolute.to_str().unwrap(),
    ];
    let generated = (0..n).map(|_| {
        let prefix = rng.choice(&["a", "alias", "a/b/..", "../parent/a", "./a/"]);
        let child = rng.choice(&["b", "file", "link", "..", ".", "missing"]);
        format!("{prefix}/{child}")
    });
    for path in paths.map(str::to_owned).into_iter().chain(generated) {
        let result = pair::open_directory(Path::new(&path), Some(&parent)).map(directory_result);
        suite.case(
            "_open_directory",
            vec![s(root.to_str().unwrap()), s(&path), Bool(false)],
            result,
        );
    }
    suite.check();
}

#[test]
// pair_status.py: def _open_directory(path, *, dir_fd=None)
fn replaced_parent_parity() {
    let mut suite = Suite::new();
    let (mut rng, n) = corpus();
    for i in 0..2 + n {
        let root = suite.home.join(format!("parent-{i}"));
        let old = root.with_extension("old");
        let new = root.with_extension("new");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&new).unwrap();
        let link_first = i == 0 || (i >= 2 && rng.below(2) == 0);
        let (link, plain) = if link_first {
            (&root, &new)
        } else {
            (&new, &root)
        };
        let name = match i {
            0 => "cluster".to_owned(),
            1 => "logs".to_owned(),
            _ => format!("entry-{:x}", rng.next_u64()),
        };
        symlink(".", link.join(&name)).unwrap();
        fs::write(plain.join(&name), []).unwrap();
        let parent = File::open(&root).unwrap();
        let result = pair::open_directory_with(Path::new(&name), Some(&parent), || {
            fs::rename(&root, &old).unwrap();
            fs::rename(&new, &root).unwrap();
        })
        .map(directory_result);
        fs::rename(&root, &new).unwrap();
        fs::rename(&old, &root).unwrap();
        suite.case(
            "_open_directory",
            vec![s(root.to_str().unwrap()), s(&name), Bool(true)],
            result,
        );
    }
    suite.check();
}

#[test]
// pair_status.py: def read_pair_status(root=None, now=None, *, readings=None)
fn descriptor_and_freshness_parity() {
    let mut suite = Suite::new();
    let home = &suite.home.clone();
    let full = home.join("full");
    let empty = home.join("empty");
    let unreadable = home.join("nonregular");
    let large = home.join("large");
    let stale = home.join("history");
    let invalid = home.join("invalid");
    let login = home.join("log");
    let alternate = home.join("alternate");
    let missing = home.join("missing");
    let linked = home.join("linked");
    let plain = home.join("plain");
    let file = home.join("fixture");
    for root in [
        &full,
        &empty,
        &unreadable,
        &large,
        &stale,
        &invalid,
        &login,
        &alternate,
    ] {
        fs::create_dir(root).unwrap()
    }
    fs::write(&plain, "not a folder").unwrap();
    fs::write(&file, b"[1,2,3]").unwrap();
    symlink(&full, &linked).unwrap();
    fs::create_dir(unreadable.join(pair::SETTINGS)).unwrap();
    symlink(&file, unreadable.join(pair::WORKLOADS)).unwrap();
    symlink(full.join("cluster"), unreadable.join("cluster")).unwrap();
    fs::write(unreadable.join("logs"), "not a folder").unwrap();
    fs::write(large.join(pair::SETTINGS), vec![b' '; pair::MAX_SMALL + 1]).unwrap();
    fs::write(
        large.join(pair::WORKLOADS),
        vec![b' '; pair::MAX_WORKLOADS + 1],
    )
    .unwrap();
    fs::create_dir(large.join("logs")).unwrap();
    let mut oversized = vec![b'!'; pair::TAIL_BYTES + 200];
    oversized.push(b'\n');
    oversized.extend(event("recent", Null).bytes());
    fs::write(large.join(pair::LOG), oversized).unwrap();
    fs::write(stale.join(pair::WORKLOADS), "[]").unwrap();
    fs::create_dir(invalid.join("cluster")).unwrap();
    fs::write(
        invalid.join(pair::MEMBERS),
        json::dumps(&Array(vec![member(); 17]), json::DUMPS_COMPACT),
    )
    .unwrap();
    fs::write(invalid.join(pair::WORKLOADS), "[{}]").unwrap();
    fs::write(invalid.join(pair::SETTINGS), [255]).unwrap();
    fs::write(invalid.join(pair::ADMISSION), "null").unwrap();
    fs::create_dir(full.join("cluster")).unwrap();
    fs::write(
        full.join(pair::SETTINGS),
        r#"{"cluster_friendly_name":"A"}"#,
    )
    .unwrap();
    fs::write(
        full.join(pair::MEMBERS),
        json::dumps(&Array(vec![member()]), json::DUMPS_COMPACT),
    )
    .unwrap();
    fs::write(full.join(pair::ADMISSION), r#"{"epoch":2147483648}"#).unwrap();
    fs::write(
        full.join(pair::WORKLOADS),
        json::dumps(&Array(vec![workload(s("done"))]), json::DUMPS_COMPACT),
    )
    .unwrap();
    for root in [&full, &stale] {
        File::options()
            .write(true)
            .open(root.join(pair::WORKLOADS))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(NOW as u64))
            .unwrap();
    }
    let node = discovery(num(1704067170), Array(vec![s("m/q@2")]));
    let mut lines = vec![
        "{} ".to_string(),
        event("discovery:nodes-changed", Array(vec![node; 17])),
    ];
    for id in ["1".repeat(36), UUID.into(), "2".repeat(36)] {
        lines.push(event(
            &format!("remote engine status polled for {id}"),
            Value::object(vec![("engines", Array(vec![engine(num(42))]))]),
        ));
    }
    for root in [&full, &login] {
        fs::create_dir(root.join("logs")).unwrap();
        fs::write(root.join(pair::LOG), lines.join("\n")).unwrap();
    }
    fs::create_dir(alternate.join("cluster")).unwrap();
    fs::create_dir(alternate.join("logs")).unwrap();
    fs::write(alternate.join(pair::LOG), b"{\xff}\n").unwrap();
    fs::write(alternate.join(pair::MEMBERS), "[{}]").unwrap();
    fs::write(alternate.join(pair::ADMISSION), "[]").unwrap();
    fs::write(alternate.join(pair::WORKLOADS), "null").unwrap();
    let fd = File::open(&full).unwrap();
    for (rel, limit, tail) in [
        (pair::SETTINGS, 64, false),
        (pair::SETTINGS, 4, false),
        (pair::SETTINGS, 4, true),
        (pair::SETTINGS, 0, true),
        ("../fixture", 20, false),
        ("cluster/ignored", 1, false),
        ("cluster", 1, false),
        ("settings.json/", 32, false),
        (pair::LOG, 10, true),
        (pair::WORKLOADS, 1000, false),
    ] {
        let result = pair::read(&fd, rel, limit, tail).map(|r| file_result(&r));
        suite.case(
            "_read",
            vec![s(full.to_str().unwrap()), s(rel), num(limit), Bool(tail)],
            result,
        );
    }
    for path in [
        &full,
        &empty,
        &unreadable,
        &large,
        &stale,
        &invalid,
        &login,
        &alternate,
        &missing,
        &linked,
        &plain,
    ] {
        let root = s(path.to_str().unwrap());
        let state = pair::open_directory(path, None).map(directory_result);
        suite.case("_open_directory", vec![root.clone()], state);
        let files = pair::read_pair_files(Some(path)).unwrap();
        suite.case("read_pair_files", vec![root.clone()], Ok(document(&files)));
        for (i, offset) in [
            0.0, 0.001, -5.0, -5.01, 120.001, 120.04, 330.0, 330.04, 1000.0,
        ]
        .iter()
        .enumerate()
        {
            let now = NOW + offset;
            let cached = i != 0;
            let status = pair::read_pair_status(Some(path), Some(now), cached.then_some(&files));
            suite.case(
                "read_pair_status",
                vec![root.clone(), Float(now), Bool(cached)],
                status,
            );
        }
    }
    for status in ["unreadable", "reader-failed", "ok"] {
        let files = pair::Readings {
            status,
            files: Default::default(),
        };
        suite.case(
            "read_pair_status",
            vec![Null, Float(NOW), s(status)],
            pair::read_pair_status(None, Some(NOW), Some(&files)),
        );
    }
    suite.check();
}
