use super::*;
use agiw_orchestrator_mcp::python_str::fsdecode;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};

const EMPTY: &str = r#"{"schema_version":1,"runs":[],"items":[]}"#;

struct RestorePermissions<'a>(&'a Path, fs::Permissions);

impl Drop for RestorePermissions<'_> {
    // eci_tuning.py: def _configured_view(configured)
    fn drop(&mut self) {
        fs::set_permissions(self.0, self.1.clone()).unwrap();
    }
}

// eci_tuning.py: def _fingerprint(info)
fn identity((dev, ino, len, mtime, ctime): e::Fingerprint) -> Value {
    Value::Array(
        [
            i128::from(dev),
            i128::from(ino),
            i128::from(len),
            mtime,
            ctime,
        ]
        .into_iter()
        .map(Value::integer)
        .collect(),
    )
}

// eci_tuning.py: def _dataset_source(configured)
fn check_source(oracle: &mut Oracle, name: impl AsRef<Path>) {
    let name = name.as_ref();
    let result = e::_dataset_source(name).map(|(source, id)| {
        Value::Array(vec![
            Value::String(fsdecode(source.as_os_str())),
            identity(id),
        ])
    });
    oracle.check(
        "_dataset_source",
        vec![Value::String(fsdecode(name.as_os_str()))],
        result,
    );
}

// eci_tuning.py: def _read_dataset(source, expected)
fn check_read(oracle: &mut Oracle, path: &Path, id: e::Fingerprint) {
    oracle.check(
        "_read_dataset",
        vec![s(path.to_str().unwrap()), identity(id)],
        e::_read_dataset(path, id),
    );
}

#[test]
// eci_tuning.py: def _read_dataset(source, expected)
fn descriptor_identity_and_link_replacements() {
    let mut oracle = Oracle::new();
    let home = oracle.home.canonicalize().unwrap();
    let dir = home.join("data");
    let name = dir.to_str().unwrap();
    let moved = home.join("moved");
    let source = dir.join("dataset.json");
    let other = dir.join("other.json");
    fs::create_dir(&dir).unwrap();
    for value in [
        "",
        " \n",
        "relative",
        &format!("{name}/../data"),
        &format!("{name}\0"),
        name,
        &format!("{name}/absent"),
    ] {
        check_source(&mut oracle, value);
    }
    fs::write(&source, EMPTY).unwrap();
    let fingerprint = |oracle: &mut Oracle| {
        let id = e::_fingerprint(&source.symlink_metadata().unwrap());
        oracle.check(
            "_fingerprint",
            vec![s(source.to_str().unwrap())],
            Ok(identity(id)),
        );
        id
    };
    let initial = fingerprint(&mut oracle);
    check_source(&mut oracle, name);
    check_read(&mut oracle, &source, initial);
    fs::write(&source, format!("{EMPTY}\n")).unwrap();
    let changed = fingerprint(&mut oracle);
    check_read(&mut oracle, &source, initial);
    fs::rename(&dir, &moved).unwrap();
    symlink(&moved, &dir).unwrap();
    check_source(&mut oracle, name);
    check_read(&mut oracle, &source, changed);
    fs::remove_file(&dir).unwrap();
    fs::rename(&moved, &dir).unwrap();
    fs::hard_link(&source, &other).unwrap();
    check_source(&mut oracle, name);
    check_read(&mut oracle, &source, changed);
    fs::remove_file(&source).unwrap();
    symlink(&other, &source).unwrap();
    check_source(&mut oracle, name);
    check_read(&mut oracle, &source, changed);
    fs::remove_file(&source).unwrap();
    fs::create_dir(&source).unwrap();
    check_source(&mut oracle, name);
    fs::remove_dir(&source).unwrap();
    fs::File::create(&source)
        .unwrap()
        .set_len(e::MAX_DATASET_BYTES + 1)
        .unwrap();
    let large = fingerprint(&mut oracle);
    check_source(&mut oracle, name);
    check_read(&mut oracle, &source, large);
    oracle.finish(&[
        ("_fingerprint", 3),
        ("_dataset_source", 13),
        ("_read_dataset", 6),
    ]);
}

// eci_tuning.py: def _configured_view(configured)
fn check_configured(oracle: &mut Oracle, dir: &Path) {
    let name = dir.to_str().unwrap();
    for _ in 0..100 {
        let (view, ids) = e::_configured_view(name).unwrap();
        if at(at(&view, "dataset"), "pending") == &Value::Bool(false) {
            let ids = Value::Array(ids.into_iter().map(Value::string).collect());
            oracle.check(
                "_configured_view",
                vec![s(name)],
                Ok(Value::Array(vec![view, ids])),
            );
            return;
        }
    }
    panic!("configured view did not settle");
}

// eci_tuning.py: def status(data=None)
fn check_status(oracle: &mut Oracle, data: Option<&Value>, directory: Option<&str>) {
    let policy = oracle.home.join("policy.json");
    for _ in 0..100 {
        let result = e::status_from(data, directory, Some(&policy), &oracle.home);
        if result
            .as_ref()
            .is_ok_and(|v| at(at(v, "dataset"), "pending") == &Value::Bool(true))
        {
            continue;
        }
        oracle.check(
            "status",
            vec![
                data.cloned().unwrap_or(Value::Null),
                directory.map_or(Value::Null, s),
            ],
            result,
        );
        return;
    }
    panic!("status did not settle");
}

// eci_tuning.py: def normalize_item(row)
fn normalized_item(gold: &str) -> String {
    let row = format!(
        r#"{{"run_id":"r","model":"m","item_id":"i","benchmark":"b","scorer_id":"strict_choice","gold":{gold}}}"#
    );
    format!(r#"{{"schema_version":1,"runs":[],"items":[{row}],"ingested_at":"then"}}"#)
}

#[test]
// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn direct_provenance_recursion() {
    let mut oracle = Oracle::new();
    let path = oracle.home.join("dataset.json");
    let policy = oracle.home.join("policy.json");
    for (operation, limits) in [
        ("ingest", [994, 992, 993]),
        ("_read_dataset", [993, 991, 991]),
        ("rank", [995, 993, 993]),
        ("recommend", [995, 993, 993]),
        ("apply_policy", [994, 992, 993]),
        ("status", [993, 991, 991]),
    ] {
        for gold in cli_tests::nested_values(limits) {
            fs::write(&path, normalized_item(&gold)).unwrap();
            let data = e::load(&path).unwrap();
            let result = match operation {
                "ingest" => e::ingest(std::slice::from_ref(&path), None, false),
                "_read_dataset" => e::_dataset_source(&oracle.home)
                    .and_then(|(source, id)| e::_read_dataset(&source, id)),
                "rank" => e::rank(&data),
                "recommend" => e::recommend(&data),
                "apply_policy" => e::apply_policy(&data, &policy, false).map(s),
                "status" => e::status_from(Some(&data), None, Some(&policy), &oracle.home),
                _ => unreachable!(),
            };
            oracle.check(
                "direct_depth",
                vec![s(operation), path_value(&path)],
                result.map(|_| Value::Null),
            );
        }
    }
    let sink = agiw_orchestrator_mcp::eci_jobs::DatasetSink::new(&oracle.home).unwrap();
    let records = oracle.fixture("fast");
    let record = &array(&records)[0];
    for gold in cli_tests::nested_values([993, 991, 991]) {
        let document = normalized_item(&gold);
        fs::write(&path, &document).unwrap();
        let result = sink.ingest(record).map(s);
        if result.is_err() {
            assert_eq!(fs::read_to_string(&path).unwrap(), document);
        }
        oracle.check("sink_depth", vec![s(document), record.clone()], result);
    }
    oracle.finish(&[("direct_depth", 54), ("sink_depth", 9)]);
}

#[test]
// server.py: def do_GET(self)
fn monitor_provenance_recursion() {
    use agiw_orchestrator_mcp::agiw_monitor::live_services;
    use agiw_orchestrator_mcp::server::{handler::Handler, Services, SnapshotStore};
    let mut oracle = Oracle::new();
    let dir = oracle.home.canonicalize().unwrap();
    let live = live_services(&dir, &dir).unwrap();
    for (configured, limits) in [(true, [990, 988, 989]), (false, [983, 981, 981])] {
        let store = SnapshotStore::new().into();
        let mut options = live.options(&store, false);
        let path = if configured {
            let root = dir.clone();
            options.tuning = std::sync::Arc::new(move || {
                e::status_from(None, root.to_str(), None, &root).map(Some)
            });
            dir.join("dataset.json")
        } else {
            e::catalog(&dir)
        };
        let handler = Handler::new(0, store, options);
        for gold in cli_tests::nested_values(limits) {
            fs::write(&path, normalized_item(&gold)).unwrap();
            let reply = (0..100)
                .find_map(|_| {
                    let Some(reply) = handler.dispatch(
                        "GET",
                        "/api/eci-tuning",
                        &[("Host".into(), "127.0.0.1:0".into())],
                        |_| None,
                    ) else {
                        return Some(Value::Null);
                    };
                    let body = parse(std::str::from_utf8(&reply.payload).unwrap());
                    let dataset = at(&body, "dataset");
                    (!at(dataset, "pending").truthy())
                        .then(|| Value::Array(vec![num(reply.status.into()), dataset.clone()]))
                })
                .expect("configured view did not settle");
            oracle.check("_http_status", vec![Value::Bool(configured)], Ok(reply));
            if configured {
                check_status(&mut oracle, None, dir.to_str());
            }
        }
    }
    oracle.finish(&[("status", 9), ("_http_status", 18)]);
}

#[test]
// eci_tuning.py: def status(data=None)
fn status_preserves_dataset_directory_bytes() {
    if std::env::var("AGIW_ECI_TEST_CHILD").as_deref() == Ok("dataset-bytes")
        && std::env::args_os().any(|a| a == "--exact")
        && std::env::current_dir().unwrap() == std::env::temp_dir().canonicalize().unwrap()
    {
        let root = std::env::current_dir().unwrap();
        use std::io::Write;
        let status = e::status(None, &root).unwrap();
        std::io::stderr()
            .write_all(json::dumps(&status, json::DUMPS_COMPACT).as_bytes())
            .unwrap();
        return;
    }
    let mut oracle = Oracle::new();
    let home = oracle.home.canonicalize().unwrap();
    let replacement = home.join("data\u{fffd}");
    fs::create_dir(&replacement).unwrap();
    fs::write(replacement.join("dataset.json"), EMPTY).unwrap();
    let mut rng = rng(12);
    for i in 0..=cases() {
        let byte = if i == 0 {
            0xff
        } else {
            0x80 | rng.next_u64() as u8
        };
        let raw = home.join(OsStr::from_bytes(&[b'd', b'a', b't', b'a', byte]));
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env_clear()
                .env("HOME", &oracle.home)
                .env("TMPDIR", &oracle.home)
                .env("AGIW_ECI_TUNING_CONFIG", oracle.home.join("policy.json"))
                .env("AGIW_ECI_TUNING_DATASET_DIR", &raw)
                .env("AGIW_ECI_TEST_CHILD", "dataset-bytes")
                .current_dir(&oracle.home)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let reply = std::io::read_to_string(child.0.stderr.take().unwrap()).unwrap();
        assert_eq!(child.0.wait().unwrap().code(), Some(0), "{reply}");
        let status = parse(&reply);
        oracle.check(
            "status",
            vec![Value::Null, Value::String(fsdecode(raw.as_os_str()))],
            Ok(status),
        );
        check_source(&mut oracle, &raw);
    }
    oracle.finish(&[("status", cases() + 1), ("_dataset_source", cases() + 1)]);
}

#[test]
// eci_tuning.py: def _configured_view(configured)
fn configured_limits_cache_and_failures() {
    let mut oracle = Oracle::new();
    let dir = oracle.home.canonicalize().unwrap().join("configured");
    fs::create_dir(&dir).unwrap();
    let source = dir.join("dataset.json");
    let name = dir.to_str().unwrap();
    check_configured(&mut oracle, &dir);
    check_status(&mut oracle, None, Some(name));
    let payloads = [
        b"{".to_vec(),
        b"\xff".to_vec(),
        br#"{"runs":[],"runs":[]}"#.to_vec(),
        br#"{"schema_version":1,"runs":null,"items":[]}"#.to_vec(),
        br#"{"schema_version":1,"runs":[null],"items":[]}"#.to_vec(),
        br#"{"schema_version":1,"runs":[],"items":[],"fast_checks":{}}"#.to_vec(),
        format!(r#"{{"schema_version":1,"runs":[{}],"items":[]}}"#, ["null"; 129].join(",")).into_bytes(),
        format!(r#"{{"schema_version":1,"runs":[{}],"items":[]}}"#, [r#"{"status":"COMPUTED"}"#; 65].join(",")).into_bytes(),
        format!(r#"{{"schema_version":1,"runs":[],"items":[],"fast_checks":[{}]}}"#, ["null"; 65].join(",")).into_bytes(),
        format!(r#"{{"schema_version":1,"runs":[{{"note":"{}"}}],"items":[]}}"#, "Ω".repeat(11_000)).into_bytes(),
        EMPTY.as_bytes().to_vec(),
        br#"{"schema_version":1,"runs":[{"model":"x","run_id":"r"}],"items":[],"fast_checks":[{"record_id":"private text"}],"as_of":"fixture-date"}"#.to_vec(),
    ];
    let count = payloads.len();
    for payload in payloads {
        fs::write(&source, payload).unwrap();
        let id = e::_fingerprint(&source.metadata().unwrap());
        check_read(&mut oracle, &source, id);
        check_configured(&mut oracle, &dir);
    }
    let (mut cached, _) = e::_configured_view(name).unwrap();
    cached.set("dataset", Value::Null);
    check_configured(&mut oracle, &dir);
    check_status(&mut oracle, None, Some(name));
    fs::write(&source, r#"{"schema_version":1,"runs":[{"model":"m","run_id":"r","status":"COMPUTED","components":{"beta":1,"alpha":0}}],"items":[]}"#).unwrap();
    check_read(
        &mut oracle,
        &source,
        e::_fingerprint(&source.metadata().unwrap()),
    );
    check_configured(&mut oracle, &dir);
    check_status(&mut oracle, None, Some(name));
    fs::write(&source, format!("{EMPTY}  ")).unwrap();
    let restore = RestorePermissions(&dir, dir.metadata().unwrap().permissions());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o100)).unwrap();
    check_configured(&mut oracle, &dir);
    drop(restore);
    check_configured(&mut oracle, &dir);
    let large = (0..36)
        .map(|i| {
            format!(
                r#"{{"run_id":"r{i}","model":"x","reason":"{}"}}"#,
                "x".repeat(60_000)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    fs::write(
        &source,
        format!(r#"{{"schema_version":1,"runs":[{large}],"items":[]}}"#),
    )
    .unwrap();
    check_configured(&mut oracle, &dir);
    fs::write(
        &source,
        format!("{}0{}", "[".repeat(1_200), "]".repeat(1_200)),
    )
    .unwrap();
    check_configured(&mut oracle, &dir);
    oracle.finish(&[
        ("_read_dataset", count + 1),
        ("_configured_view", count + 7),
        ("status", 3),
    ]);
}

#[test]
// eci_tuning.py: def _dataset_failure(error)
fn dataset_error_redaction() {
    let mut oracle = Oracle::new();
    for pending in [false, true] {
        let reason = if pending {
            "Dataset validation is in progress; retry shortly."
        } else {
            "No data"
        };
        oracle.check(
            "_unknown_dataset",
            vec![s(reason), Value::Bool(pending)],
            Ok(e::_unknown_dataset(reason, pending)),
        );
    }
    let errors = [
        ("FileNotFoundError", "private path"),
        ("PermissionError", "private file"),
        ("UnicodeError", "private bytes"),
        ("OSError", "private failure"),
        ("ValidationError", "private input"),
        (
            "ValidationError",
            "Dataset directory must be an absolute path without parent segments.",
        ),
        (
            "ValidationError",
            "dataset.json must be a regular file, not a link.",
        ),
        (
            "ValidationError",
            "dataset.json changed during validation or is not a regular file, not a link.",
        ),
        (
            "ValidationError",
            "Configured dataset exceeds the size limit.",
        ),
        (
            "ValidationError",
            "Configured dataset exceeds the comparison limit; select fewer runs.",
        ),
        (
            "ValidationError",
            "Configured dataset exceeds the per-run size limit.",
        ),
        (
            "ValidationError",
            "Configured dataset exceeds the response size limit; select fewer runs.",
        ),
        (
            "ValidationError",
            "Configured dataset changed during validation; retry.",
        ),
        (
            "TypeError",
            "Configured dataset changed during validation; retry.",
        ),
    ];
    for (class, message) in errors {
        let error = e::Error::new(class, message);
        oracle.check(
            "_dataset_failure",
            vec![s(class), s(message)],
            Ok(e::_dataset_failure(&error)),
        );
    }
    oracle.finish(&[("_unknown_dataset", 2), ("_dataset_failure", errors.len())]);
}

#[test]
// eci_tuning.py: def _data_view(data, origin)
fn dataset_views_and_public_policy() {
    let mut oracle = Oracle::new();
    let mut rng = rng(9);
    let mut data = oracle.fixture("cross_class");
    let entries = oracle.fixture("rejected");
    for origin in ["bundled", "configured", "supplied"] {
        oracle.check(
            "_data_view",
            vec![data.clone(), s(origin)],
            e::_data_view(&data, origin),
        );
    }
    let fixed = 9;
    for i in 0..fixed + cases() {
        let rejected = match i {
            0..=3 => Value::Array(array(&entries)[..[0, 1, 32, 37][i]].to_vec()),
            4 => Value::Null,
            5 => Value::Object(Vec::new()),
            6 => Value::Array(vec![Value::object(vec![
                ("record_id", s("private text")),
                ("reason", s("r")),
            ])]),
            7 => Value::Array(vec![Value::object(vec![
                ("record_id", Value::Null),
                ("reason", s("x".repeat(201))),
            ])]),
            8 => Value::Array(vec![Value::object(vec![
                ("record_id", Value::Null),
                ("reason", s("r")),
                ("extra", s("private")),
            ])]),
            _ => {
                let mut batch = array(&entries)[..rng.below(38)].to_vec();
                if let Some(first) = batch.first_mut() {
                    first.set(
                        rng.choice(&["reason", "record_id"]),
                        Value::string(soup(&mut rng, 10)),
                    );
                }
                Value::Array(batch)
            }
        };
        let mut supplied = data.clone();
        supplied.set("rejected_fast_checks", rejected);
        oracle.check(
            "_data_view",
            vec![supplied.clone(), s("supplied")],
            e::_data_view(&supplied, "supplied"),
        );
    }
    check_status(&mut oracle, None, None);
    check_status(&mut oracle, Some(&data), Some("invalid path"));
    let policy = oracle.home.join("policy.json");
    let policies = [
        r#"{"schema_version":1,"routes":{"general":{"status":"PROVISIONAL","run_id":"missing","secret":"private"},"coding":{"status":"PROVISIONAL"},"reasoning":{"status":"PROVISIONAL","run_id":"left","model":"fixture"},"other":{"model":"private"}}}"#,
        r#"{"schema_version":1,"routes":{"general":{"status":"PROVISIONAL","run_id":[]}}}"#,
        r#"{"schema_version":1,"routes":{"general":{"status":"invalid"}}}"#,
        "{",
    ];
    for contents in policies {
        fs::write(&policy, contents).unwrap();
        check_status(&mut oracle, Some(&data), None);
    }
    data.set("rejected_fast_checks", Value::Array(vec![Value::Null]));
    check_status(&mut oracle, Some(&data), None);
    oracle.finish(&[
        ("_data_view", 3 + fixed + cases()),
        ("status", 3 + policies.len()),
    ]);
}

#[test]
// eci_tuning.py: def status(data=None)
fn surrogate_policy_source_and_ranking_notes() {
    let mut oracle = Oracle::new();
    let policy = oracle.home.join("policy.json");
    fs::write(&policy, r#"{"schema_version":1,"routes":{"general":{"status":"PROVISIONAL","run_id":"left\ud800"}}}"#).unwrap();
    let mut left = oracle.fixture("left");
    left.set("run_id", parse(r#""left\ud800""#));
    left.set("diagnostics", Value::object(vec![("status", s("FAIL"))]));
    let mut right = left.clone();
    right.set("run_id", parse(r#""right\udcff""#));
    let mut data = Value::object(vec![
        ("runs", Value::Array(vec![left.clone(), right.clone()])),
        ("items", Value::Array(vec![])),
    ]);
    oracle.check("rank", vec![data.clone()], e::rank(&data));
    right.set("comparability_class", s("pipeline_configured"));
    data.set("runs", Value::Array(vec![left, right]));
    check_status(&mut oracle, Some(&data), None);
    oracle.finish(&[("rank", 1), ("status", 1)]);
}
