use super::{count, listing_value, noise, path_value, Oracle, Rng};
use agiw_orchestrator_mcp::activity;
use agiw_orchestrator_mcp::json::{self, Value};
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

// activity.py: def _read_record(path: Path)
pub(super) fn write(path: &Path, bytes: &[u8], time: u64) {
    let mut file = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .expect("private fixture");
    file.write_all(bytes).expect("write fixture");
    file.set_modified(UNIX_EPOCH + Duration::from_millis(1_700_000_000_000 + time))
        .expect("fixture mtime");
}

// activity.py: def _read_retry(path: Path)
fn check_record(oracle: &mut Oracle, path: &Path) {
    oracle.check(
        "_read_record",
        vec![path_value(path)],
        activity::read_record(path),
    );
    oracle.check(
        "_read_archive",
        vec![path_value(path)],
        activity::read_archive(path),
    );
    let (status, value) = activity::read_retry(path);
    oracle.check(
        "_read_retry",
        vec![path_value(path)],
        Ok(Value::Array(vec![
            Value::string(status),
            value.unwrap_or(Value::Null),
        ])),
    );
}

#[test]
// activity.py: def _read_record(path: Path)
fn record_and_archive_reads_match_python() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    let path = oracle.home().join("record.json");
    check_record(&mut oracle, &path);
    for data in [
        b"{}".as_slice(),
        br#"{"nested":{"n":[-1,2.5,null,true,"\u2603"]}}"#,
        b"",
        b"[]",
        b"{",
        b"{\n  \"n\": 2,\n}",
        b"\xef\xbb\xbf{}",
        b"{\"a\": \"\xff\"}",
        b"{\"b\": \"\xe2\x82",
        br#"{"a":1,"\u0061":2}"#,
        br#"{"nested":{"a":1,"a":2}}x"#,
        br#"{"n":NaN}"#,
        br#"{"n":Infinity,?}"#,
        br#"{"n":-Infinity}"#,
    ] {
        write(&path, data, 0);
        check_record(&mut oracle, &path);
    }
    for data in [
        format!(r#"{{"n":{}}}"#, "9".repeat(4301)),
        format!(r#"{{"a":{}0{}}}"#, "[".repeat(12_000), "]".repeat(12_000)),
    ] {
        write(&path, data.as_bytes(), 0);
        check_record(&mut oracle, &path);
    }
    let mut padded = b"{}".to_vec();
    for size in [3 * 1024 * 1024, 3 * 1024 * 1024 + 1] {
        padded.resize(size, b' ');
        write(&path, &padded, 0);
        check_record(&mut oracle, &path);
    }
    write(&path, b"{}", 0);
    check_record(&mut oracle, &path.join(""));
    check_record(&mut oracle, &path.join("bad\0name"));
    check_record(&mut oracle, &path.join("child"));
    let directory = oracle.home().join("dir");
    fs::create_dir(&directory).expect("directory");
    check_record(&mut oracle, &directory);
    let link = directory.join("symlink");
    symlink(&path, &link).expect("symlink");
    check_record(&mut oracle, &link);
    fs::set_permissions(&path, Permissions::from_mode(0o640)).expect("group-readable file");
    check_record(&mut oracle, &path);
    fs::set_permissions(&path, Permissions::from_mode(0o600)).expect("private file");
    for name in ["second", "third"] {
        fs::hard_link(&path, directory.join(name)).expect("hard link");
        check_record(&mut oracle, &path);
    }
    fs::remove_file(&path).expect("unlink fixture");
    for i in 0..count() {
        let item = json::dumps(&noise(&mut rng), json::DUMPS_COMPACT);
        let mut data = match rng.pick(5) {
            0 => item,
            1 => format!(r#"{{"k":{item},"k":null}}"#),
            2 => format!(r#"{{"k":{item},"a":}}"#),
            _ => format!(r#"{{"k":{item}}}"#),
        }
        .into_bytes();
        if rng.pick(6) == 0 {
            let index = rng.pick(data.len());
            data[index] = 0xff;
        }
        write(&path, &data, i as u64);
        check_record(&mut oracle, &path);
    }
}

// activity.py: def _listing(rows: list[tuple[float, Path]], scan_cut: bool)
fn timed_paths(rows: &[(f64, PathBuf)]) -> Value {
    Value::Array(
        rows.iter()
            .map(|(time, path)| Value::Array(vec![Value::Float(*time), path_value(path)]))
            .collect(),
    )
}

#[test]
// activity.py: def _listing(rows: list[tuple[float, Path]], scan_cut: bool)
fn listing_bounds_match_python() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    let fixed = [0, 1, 11, 12, 13, 26];
    for i in 0..fixed.len() * 2 + count() {
        let size = fixed.get(i / 2).copied().unwrap_or_else(|| rng.pick(48));
        let cut = if i < fixed.len() * 2 {
            i % 2 != 0
        } else {
            rng.pick(2) != 0
        };
        let rows: Vec<_> = (0..size)
            .map(|index| {
                let stamp = rng.pick(5) as f64 - 1.5;
                (stamp, oracle.home().join(format!("run-{index}.json")))
            })
            .collect();
        oracle.check(
            "_listing",
            vec![timed_paths(&rows), Value::Bool(cut)],
            Ok(listing_value(&activity::listing(rows, cut))),
        );
    }
}

// activity.py: def _read_actives()
pub(super) fn active(run_id: &str, digest: &str, per_run: bool) -> Value {
    let mut record = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(digest)),
        ("stage", Value::string("started")),
        ("startedUnix", Value::Float(1_700_000_000.0)),
        ("checkpoint", Value::Null),
    ]);
    if per_run {
        record.set(
            "runLock",
            Value::object(vec![("dev", Value::integer(0)), ("ino", Value::integer(1))]),
        );
    }
    record
}

// activity.py: def _read_actives()
fn save(path: &Path, record: &Value, time: u64) {
    write(
        path,
        json::dumps(record, json::DUMPS_COMPACT).as_bytes(),
        time,
    );
}

// activity.py: def _per_run_names()
fn check_directories(oracle: &mut Oracle, root: &Path) {
    let active_dir = root.join("active");
    let archive = root.join("archive");
    let receipts = oracle
        .home()
        .join(".local/state/inference-monitor/receipts");
    let present = active_dir.symlink_metadata().is_ok();
    let (names, status) = activity::per_run_names(root);
    oracle.check(
        "_per_run_names",
        vec![],
        Ok(Value::Array(vec![
            timed_paths(&names),
            Value::string(status),
        ])),
    );
    let (records, problem, listing) = activity::read_actives(root);
    oracle.check(
        "_read_actives",
        vec![],
        Ok(Value::Array(vec![
            Value::Array(records),
            Value::Bool(problem),
            Value::string(listing),
        ])),
    );
    if present {
        fs::rename(&active_dir, &archive).expect("archive fixture");
    }
    oracle.check(
        "_archive_files",
        vec![],
        Ok(listing_value(&activity::archive_files(root))),
    );
    if present {
        fs::rename(&archive, &receipts).expect("receipt fixture");
    }
    oracle.check(
        "_receipt_files",
        vec![],
        Ok(listing_value(&activity::receipt_files(&receipts))),
    );
    if present {
        fs::rename(&receipts, &active_dir).expect("restore active fixture");
    }
}

#[test]
// activity.py: def _read_actives()
fn active_and_history_directories_match_python() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    let state = oracle.home().join(".local/state");
    let root = state.join("codemode-router");
    let directory = root.join("active");
    let legacy = root.join("active.json");
    let record = directory.join("r.json");
    fs::create_dir_all(&root).expect("router root");
    fs::create_dir_all(state.join("inference-monitor")).expect("monitor root");
    check_directories(&mut oracle, &root);
    write(&directory, b"{}", 0);
    check_directories(&mut oracle, &root);
    fs::remove_file(&directory).expect("remove plain file");
    symlink(&root, &directory).expect("symlink directory");
    check_directories(&mut oracle, &root);
    fs::remove_file(&directory).expect("unlink directory");
    fs::create_dir(&directory).expect("active directory");
    fs::set_permissions(&directory, Permissions::from_mode(0o750))
        .expect("group-readable directory");
    check_directories(&mut oracle, &root);
    fs::set_permissions(&directory, Permissions::from_mode(0o700)).expect("private directory");
    let mut previous = 0;
    for size in [0, 1, 11, 12, 13, 64, 65, 256, 257, 4096, 4097] {
        for n in previous..size {
            if n < 65 {
                let name = format!("run-{n}");
                save(
                    &directory.join(format!("{name}.json")),
                    &active(&name, &"a".repeat(64), true),
                    n % 5,
                );
            } else {
                File::create(directory.join(format!("other-{n}"))).expect("scan limit fixture");
            }
        }
        check_directories(&mut oracle, &root);
        previous = size;
    }
    fs::remove_dir_all(&directory).expect("remove scan fixtures");
    fs::create_dir(&directory).expect("fresh directory");
    fs::set_permissions(&directory, Permissions::from_mode(0o700)).expect("private directory");
    let digest = "a".repeat(64);
    let valid = active("r", &digest, true);
    save(&record, &valid, 4);
    for row in [
        active("r", &digest, false),
        active("r", &"b".repeat(64), false),
        active("r", &digest, true),
        active("!", &digest, false),
        Value::Null,
    ] {
        save(&legacy, &row, 0);
        check_directories(&mut oracle, &root);
    }
    save(&legacy, &active("r", &digest, false), 0);
    save(&record, &active("other", &digest, true), 4);
    check_directories(&mut oracle, &root);
    save(&record, &valid, 4);
    for stem in [
        "_skip",
        "a+",
        "a b",
        "a.",
        "0:z",
        "Ä",
        &"x".repeat(80),
        &"x".repeat(81),
    ] {
        write(&directory.join(format!("{stem}.json")), b"{}", 1);
    }
    check_directories(&mut oracle, &root);
    fs::create_dir(directory.join("dir.json")).expect("non-file");
    symlink(&record, directory.join("link.json")).expect("linked record");
    fs::hard_link(&record, directory.join("copy.json")).expect("hard link");
    check_directories(&mut oracle, &root);
    fs::remove_dir_all(&directory).expect("remove invalid entries");
    fs::create_dir(&directory).expect("fuzz directory");
    fs::set_permissions(&directory, Permissions::from_mode(0o700)).expect("private directory");
    for _ in 0..count() {
        let mut row = valid.clone();
        if rng.pick(2) != 0 {
            let key = [
                "runId",
                "runLock",
                "inputSha256",
                "stage",
                "checkpoint",
                "unknown",
            ][rng.pick(6)];
            row.set(key, noise(&mut rng));
        }
        save(&record, &row, rng.pick(10) as u64);
        let mode = [0o600, 0o600, 0o640, 0o601][rng.pick(4)];
        fs::set_permissions(&record, Permissions::from_mode(mode)).expect("record mode");
        let legacy_row = match rng.pick(4) {
            0 => noise(&mut rng),
            1 => active("r", &"b".repeat(64), false),
            _ => active("r", &digest, false),
        };
        save(&legacy, &legacy_row, 0);
        let extra = directory.join(format!("x-{}.json", rng.pick(16)));
        save(&extra, &noise(&mut rng), rng.pick(10) as u64);
        check_directories(&mut oracle, &root);
    }
}
