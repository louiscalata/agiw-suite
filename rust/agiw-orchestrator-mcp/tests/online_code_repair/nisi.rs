use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

const SOURCE: &str = include_str!("../online_code_repair_nisi.pyfragment");

// online_code_repair.py: def _parse_nisi_marker(raw)
fn marker(start: &str, digest: &str, extra: &str) -> String {
    format!(
        r#"{{"kind":"codemode.nisi.pending.v1","started_unix":{start},"input_sha256":"{digest}"{extra}}}"#
    )
}

#[test]
// online_code_repair.py: def _parse_nisi_marker(raw)
fn markers() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let digest = "e0".repeat(32);
    let mut raw = vec![
        "".to_owned(),
        "[]".into(),
        "{}".into(),
        "{".into(),
        marker("1", &"E".repeat(64), ""),
        marker("1", &"0".repeat(65), ""),
        marker("1", &"0".repeat(63), ""),
        marker(
            "1",
            &digest,
            &format!(r#","runId":"{}","operation":"answer""#, "a".repeat(128)),
        ),
        marker(
            "1",
            &digest,
            &format!(r#","runId":"{}","operation":"answer""#, "a".repeat(129)),
        ),
    ];
    for start in [
        "1",
        "1.25",
        "-2.25",
        "null",
        "false",
        "9007199254740992",
        "1e500",
        "NaN",
    ] {
        raw.push(marker(start, &digest, ""));
    }
    for extra in [
        r#","kind":"x""#,
        r#","extra":1"#,
        r#","runId":"x""#,
        r#","runId":"run-2","operation":"review""#,
        r#","runId":"run-2","operation":"work""#,
        r#","runId":"run-2","operation":{}"#,
        r#","runId":"_","operation":"answer""#,
    ] {
        raw.push(marker("2", &digest, extra));
    }
    assert_eq!(raw.len(), 24);
    for _ in 0..n {
        let start = rng.choice(&["0.25", "-0", "true", "1e308", "1e-300", "42", "null"]);
        let digest = "abcde012".repeat(9);
        let len = rng.below(3) + 63;
        let operation = rng.choice(&["answer", "review", "", "bad"]);
        let prefix = rng.choice(&["", "X", "_", "9", "é"]);
        let suffix = ".".repeat(rng.below(130));
        let fields = format!(r#","runId":"{prefix}{suffix}","operation":"{operation}""#);
        raw.push(marker(
            start,
            &digest[..len],
            if rng.below(3) == 0 { "" } else { &fields },
        ));
    }
    for value in raw {
        let outcome = r::parse_nisi_marker(value.as_bytes());
        oracle.check(arr(vec![s("marker"), Value::string(value)]), outcome);
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _format_age(seconds)
fn ages() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let fixed = [
        -120.0,
        -0.0,
        0.1,
        1.0,
        59.9,
        60.0,
        600.0,
        3599.99,
        3600.0,
        3660.1,
        172799.0,
        172800.0,
        259200.0,
        1e80,
        f64::MAX,
        f64::NAN,
        f64::NEG_INFINITY,
        f64::INFINITY,
    ];
    for age in fixed
        .into_iter()
        .chain((0..n).map(|_| rng.below(35_000_000) as f64 / 100.0 - 1000.0))
    {
        oracle.check(
            arr(vec![s("age"), s(&age.to_string())]),
            r::format_age(age).map(Value::string),
        );
    }
    oracle.finish();
}

// online_code_repair.py: def _resident_pair(listing)
fn model(identifier: &str) -> Value {
    Value::object(vec![
        ("identifier", s(identifier)),
        ("modelKey", s(identifier)),
        ("type", s("llm")),
        ("status", s("idle")),
        ("queued", i(0)),
    ])
}

// online_code_repair.py: def _lms_idle_verdict(listing)
fn verdict((result, evidence): (&str, String)) -> Value {
    arr(vec![s(result), Value::string(evidence)])
}

#[test]
// online_code_repair.py: def _resident_pair(listing)
fn model_listings() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let model_a = model("a");
    let model_z = model("z");
    let author = model("google/gemma-4-26b-a4b-qat");
    let mut cases = vec![
        Value::Null,
        parse("{}"),
        parse("[]"),
        parse("[null]"),
        parse("[{}]"),
        arr(vec![model_a.clone()]),
        arr(vec![model_z.clone(), model_a.clone()]),
        arr(vec![model_z.clone(), model_a.clone(), author]),
        arr(vec![model_a.clone(); 2]),
        arr(vec![model("a:b/c+d-e.f_2"), model("x")]),
        arr(vec![model("-x")]),
        arr(vec![model(&"x".repeat(161))]),
        arr(vec![model_a.clone(); 256]),
        arr(vec![model_a.clone(); 257]),
    ];
    for (name, value) in [
        ("type", s("embedding")),
        ("type", s("other")),
        ("type", parse("[]")),
        ("type", parse("{}")),
        ("modelKey", s("renamed")),
        ("modelKey", s("bad!")),
        ("status", s("busy")),
        ("status", s("generating-queue")),
        ("status", s("bad 2")),
        ("status", i(0)),
        ("queued", i(-1)),
        ("queued", i(1)),
        ("queued", Value::Bool(false)),
        ("queued", Value::Float(0.0)),
    ] {
        let mut row = model_a.clone();
        row.set(name, value);
        cases.push(arr(vec![model_z.clone(), row]));
    }
    assert_eq!(cases.len(), 28);
    for _ in 0..n {
        let mut rows = Vec::new();
        for _ in 0..rng.below(12) {
            let id = rng.choice(&["a", "B", "Z", "z", "a-1", "aç", "Q:2", "X +Z"]);
            let mut row = model(id);
            match rng.below(8) {
                0 => row.set("status", s(&"b".repeat(rng.below(37)))),
                1 => row.set("type", s("embedding")),
                2 => row.set("queued", i(rng.below(10) as i128 - 2)),
                3 => row.set("modelKey", s("different")),
                _ => {}
            }
            rows.push(row);
        }
        cases.push(arr(rows));
    }
    for listing in cases {
        oracle.check(
            arr(vec![s("idle"), listing.clone()]),
            r::lms_idle_verdict(&listing).map(verdict),
        );
        let pair = r::resident_pair(&listing).map(|(status, author, reviewer, count)| {
            arr(vec![
                s(status),
                author.map_or(Value::Null, s),
                reviewer.map_or(Value::Null, s),
                i(count as i128),
            ])
        });
        oracle.check(arr(vec![s("pair"), listing]), pair);
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _lsof_sockets(text)
fn socket_fields() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let mut listings = vec![
        Value::Null,
        i(2),
        s(&"\n".repeat(65537)),
        s(&"\n".repeat(65536)),
    ];
    for listing in [
        "",
        "p",
        "p0",
        "p0000000012",
        "p12345678901",
        "p１２",
        "p5\ncname\ncagain",
        "cname",
        "f1",
        "p9\nf0",
        "p9\nf0\nnabc",
        "p9\nf0\nTST=LISTEN",
        "p9\nf0\nnabc\nTST=OTHER",
        "p9\nf0\nnabc\nTST=LISTEN\nTST=CLOSED",
        "p9\nf0\nnabc\nnagain\nTST=LISTEN",
        "p9\nf0\nnabc\nTST=LISTEN\nTQR=0",
        "p9\nf0\nnabc\nTST=LISTEN\np4\nnagain",
        "p9\nc☁\nf0\nnabc\nTST=CLOSED\nf1\nTST=TIME_WAIT\nnother\n",
        "p9\nf0\nnabc\nTST=CLOSED\ncafter\nf1\nTST=TIME_WAIT\nnother\n",
        "☁",
    ] {
        listings.push(s(listing));
    }
    assert_eq!(listings.len(), 24);
    for _ in 0..n {
        let mut lines = Vec::new();
        for _ in 0..rng.below(18) {
            lines.push(*rng.choice(&[
                "p96",
                "p83",
                "cfixture",
                "n127.0.0.1:54102",
                "f3",
                "TST=LISTEN",
                "TST=ESTABLISHED",
                "TST=CLOSE_WAIT",
                "TQR=0",
                "TST=",
                "",
                "x",
            ]));
        }
        listings.push(s(&lines.join("\n")));
    }
    for listing in listings {
        let result = r::lsof_sockets(&listing);
        oracle.check(arr(vec![s("sockets"), listing]), result);
    }
    oracle.finish();
}

// online_code_repair.py: def _server_client_verdict(sockets, own_pid)
fn endpoint(pid: i128, name: &str, state: &str) -> Value {
    Value::object(vec![
        ("pid", i(pid)),
        ("name", s(name)),
        ("state", s(state)),
        ("command", s("fixture")),
    ])
}

#[test]
// online_code_repair.py: def _server_client_verdict(sockets, own_pid)
fn client_evidence() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let addr = "127.0.0.1:54102";
    let peer = "127.0.0.1:54103";
    let server = format!("{addr}->{peer}");
    let client = format!("{peer}->{addr}");
    let listener = endpoint(83, addr, "LISTEN");
    let mut cases = vec![
        vec![],
        vec![listener.clone()],
        vec![endpoint(83, "*:54102", "LISTEN")],
        vec![endpoint(85, addr, "LISTEN")],
        vec![endpoint(83, peer, "LISTEN")],
        vec![listener.clone(), endpoint(85, addr, "LISTEN")],
        vec![listener.clone(), endpoint(84, &server, "ESTABLISHED")],
        vec![listener.clone(), endpoint(83, addr, "ESTABLISHED")],
        vec![
            listener.clone(),
            endpoint(83, &format!("{addr}->{addr}"), "ESTABLISHED"),
        ],
        vec![
            listener.clone(),
            endpoint(83, &format!("{addr}->127.0.0.1:123456"), "ESTABLISHED"),
        ],
        vec![
            listener.clone(),
            endpoint(83, &server, "CLOSE_WAIT"),
            endpoint(96, &client, "FIN_WAIT_1"),
        ],
        vec![
            listener.clone(),
            endpoint(83, &server, "CLOSE_WAIT"),
            endpoint(94, &client, "FIN_WAIT_1"),
        ],
        vec![
            listener.clone(),
            endpoint(83, &server, "ESTABLISHED"),
            endpoint(83, &client, "ESTABLISHED"),
        ],
        vec![
            listener.clone(),
            endpoint(83, &server, "ESTABLISHED"),
            endpoint(83, &server, "CLOSING"),
        ],
    ];
    let states = [
        "SYN_SENT",
        "SYN_RCVD",
        "CLOSE_WAIT",
        "ESTABLISHED",
        "FIN_WAIT_1",
        "FIN_WAIT_2",
        "LAST_ACK",
        "CLOSING",
        "TIME_WAIT",
        "CLOSED",
    ];
    for state in states {
        cases.push(vec![listener.clone(), endpoint(83, &server, state)]);
    }
    assert_eq!(cases.len(), 24);
    for _ in 0..n {
        let mut rows = vec![listener.clone()];
        for _ in 0..rng.below(8) {
            let port = rng.below(8) + 54000;
            let peer = format!("127.0.0.1:{port}");
            let pid = *rng.choice(&[83, 96, 27, 52]);
            if rng.below(4) > 0 {
                rows.push(endpoint(
                    83,
                    &format!("{addr}->{peer}"),
                    rng.choice(&states),
                ));
            }
            if rng.below(4) > 0 {
                rows.push(endpoint(
                    pid,
                    &format!("{peer}->{addr}"),
                    rng.choice(&states),
                ));
            }
        }
        cases.push(rows);
    }
    for (index, rows) in cases.into_iter().enumerate() {
        let verified = index != 1;
        let sockets = arr(rows);
        let result =
            r::server_client_verdict(&sockets, 96, verified.then_some(("127.0.0.1", 54102, 83)));
        oracle.check(
            arr(vec![s("clients"), sockets, Value::Bool(verified)]),
            Ok(verdict(result)),
        );
    }
    oracle.finish();
}

// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
fn journal_fixture(root: &Path, mode: &str) -> PathBuf {
    let dir = root.join("rust").join(mode);
    let path = dir.join("journal");
    if mode != "regular" {
        fs::create_dir_all(&dir).expect("fixture");
        let target = dir.join("data");
        fs::write(
            &target,
            if mode == "partial" {
                "partial"
            } else {
                "prior\n"
            },
        )
        .expect("fixture");
        let permissions = if mode == "open-mode" { 0o640 } else { 0o600 };
        fs::set_permissions(&target, fs::Permissions::from_mode(permissions))
            .expect("fixture permissions");
        match mode {
            "link" => symlink(&target, &path).expect("fixture symlink"),
            "hard-link" => fs::hard_link(&target, &path).expect("fixture hard link"),
            _ => fs::rename(&target, &path).expect("fixture path"),
        }
        if mode == "open-dir" {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o722)).expect("fixture mode");
        }
    }
    path
}

#[test]
// online_code_repair.py: def _append_journal(path, record, max_bytes=FIX_JOURNAL_MAX_BYTES)
fn journal() {
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let mut cases = vec![("regular", 1200, 8); 16];
    for mode in ["link", "hard-link", "partial", "open-mode", "open-dir"] {
        cases.push((mode, 1024, 1));
    }
    cases.extend([
        ("regular", 0, 8),
        ("regular", 500, 30),
        ("regular", 64000, 20000),
    ]);
    assert_eq!(cases.len(), 24);
    for _ in 0..n {
        cases.push(("regular", rng.below(2200), rng.below(180)));
    }
    for (id, (mode, limit, size)) in cases.into_iter().enumerate() {
        let path = journal_fixture(&root.0, mode);
        let record = Value::object(vec![
            ("kind", s("fixture")),
            ("operationId", i(id as i128)),
            ("status", s("ready")),
            ("action", s("fix-nisi")),
            ("message", s(&"é\n☁".repeat(size))),
        ]);
        let written = r::append_journal(&path, &record, limit);
        let contents = fs::read_to_string(&path).expect("journal");
        let permissions = fs::metadata(&path)
            .expect("journal mode")
            .permissions()
            .mode()
            & 0o777;
        oracle.check(
            arr(vec![
                s("journal"),
                s(&json::dumps(&record, json::DUMPS_COMPACT)),
                s(mode),
                i(limit as i128),
            ]),
            Ok(arr(vec![
                Value::Bool(written),
                s(&contents),
                i(permissions.into()),
            ])),
        );
    }
    oracle.finish();
}

#[test]
// online_code_repair.py: def _read_private(dir_fd, name, limit=NISI_MARKER_MAX_BYTES, subject="marker")
fn private_evidence() {
    use std::os::unix::fs::MetadataExt;
    let root = Temp::new();
    let mut oracle = Oracle::new(SOURCE, &root.0);
    let (mut rng, n) = fuzz();
    let dir = root.0.join("private");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("private fixture");
    let shared = root.0.join("shared");
    fs::create_dir(&shared).expect("shared fixture");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o750)).expect("shared permissions");
    symlink(&dir, root.0.join("alias")).expect("directory link");
    for (name, size, mode) in [
        ("pending", 4096, 0o600),
        ("too-large", 4097, 0o600),
        ("open-mode", 16, 0o640),
        ("empty", 0, 0o600),
        ("target", 8, 0o600),
    ] {
        let path = dir.join(name);
        fs::write(&path, "x".repeat(size)).expect("marker");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("mode");
    }
    fs::hard_link(dir.join("target"), dir.join("hard")).expect("hard link");
    symlink(dir.join("pending"), dir.join("link")).expect("file link");
    fs::create_dir(dir.join("directory")).expect("directory marker");
    for name in ["private", "absent", "shared", "alias", "private/pending"] {
        let outcome = r::private_dir_fd(&root.0.join(name)).map(|file| {
            let meta = file.metadata().expect("directory identity");
            arr(vec![i(meta.dev().into()), i(meta.ino().into())])
        });
        oracle.check(arr(vec![s("directory"), s(name)]), outcome);
    }
    let handle = fs::File::open(dir).expect("directory");
    let mut cases = vec![
        ("pending", 4096),
        ("pending", 4095),
        ("empty", 0),
        ("too-large", 4096),
        ("open-mode", 4096),
        ("hard", 4096),
        ("link", 4096),
        ("missing", 4096),
        ("directory", 4096),
        ("too-large", 4097),
    ];
    for _ in 0..n {
        cases.push((
            *rng.choice(&[
                "pending",
                "too-large",
                "empty",
                "link",
                "missing",
                "hard",
                "open-mode",
                "directory",
            ]),
            4094 + rng.below(5) as u64,
        ));
    }
    for (name, limit) in cases {
        let subject = *rng.choice(&["marker", "recovered marker"]);
        let result = r::read_private(&handle, name.as_ref(), limit, subject).map(|(raw, meta)| {
            arr(vec![
                Value::string(String::from_utf8(raw).expect("fixture")),
                i(meta.dev().into()),
                i(meta.ino().into()),
                i(meta.len().into()),
            ])
        });
        oracle.check(
            arr(vec![s("private"), s(name), i(limit.into()), s(subject)]),
            result,
        );
    }
    oracle.finish();
}
