pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_jev::{self, JevCache};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use suite_oracle::{corpus, Oracle, XorShift64Star};

const NOW: f64 = 1_000_000.0;

// telemetry_records.py: def _metadata_label(value: Any, limit: int = 96)
fn model_value(model: Option<String>) -> Value {
    match model {
        Some(text) => Value::string(text),
        None => Value::Null,
    }
}

// telemetry.py: def _archive_signature(archive: Path)
fn path_value(path: &Path) -> Value {
    Value::string(path.to_str().expect("utf-8"))
}

// telemetry_records.py: def _safe_file(path: Path, limit: int)
fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(ch))),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

// telemetry_records.py: def _safe_file(path: Path, limit: int)
fn plant(dir: &Path, name: &str, body: &str, mode: u32, secs: u64) -> PathBuf {
    let path = dir.join(name);
    let mut file = File::create(&path).expect("create");
    file.write_all(body.as_bytes()).expect("write");
    file.set_permissions(fs::Permissions::from_mode(mode))
        .expect("mode");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .expect("mtime");
    file.sync_all().expect("sync");
    path
}

// telemetry.py: def _last_jev_judgment(now: float)
fn archive_at(home: &Path, name: &str, mode: u32) -> (PathBuf, PathBuf) {
    let root = home.join(name);
    let archive = root.join("archive");
    fs::create_dir_all(&archive).expect("dir");
    fs::set_permissions(&archive, fs::Permissions::from_mode(mode)).expect("dir mode");
    (root, archive)
}

// telemetry.py: def _archive_signature(archive: Path)
fn render_signature(archive: &Path) -> Value {
    match telemetry_jev::archive_signature(archive) {
        Ok(rows) => Value::Array(
            rows.into_iter()
                .map(|row| {
                    Value::Array(vec![
                        Value::string(row.0.to_str().expect("utf-8 name")),
                        Value::integer(i128::from(row.1)),
                        Value::integer(i128::from(row.2)),
                        Value::integer(row.3),
                        Value::integer(row.4),
                    ])
                })
                .collect(),
        ),
        Err(_) => Value::Array(vec![Value::string("OSERROR")]),
    }
}

// telemetry.py: def _scan_jev_judgment(archive: Path)
fn render_scan(archive: &Path, uid: u32) -> Value {
    let (when, model) = telemetry_jev::scan_jev_judgment(archive, uid);
    Value::Array(vec![when.unwrap_or(Value::Null), model_value(model)])
}

// telemetry.py: def _last_jev_judgment(now: float)
fn render_last(cache: &mut JevCache, root: &Path, uid: u32, now: f64, fresh: bool) -> Value {
    if fresh {
        *cache = JevCache::new();
    }
    let (age, model) = telemetry_jev::last_jev_judgment(cache, root, uid, now);
    Value::Array(vec![
        match age {
            Some(value) => Value::Float(value),
            None => Value::Null,
        },
        model_value(model),
    ])
}

// telemetry.py: def _archive_signature(archive: Path)
fn check_signature(oracle: &mut Oracle, archive: &Path) {
    let case = Value::object(vec![
        ("op", Value::string("signature")),
        ("archive", path_value(archive)),
    ]);
    let expected = oracle.ask(&case);
    let actual = render_signature(archive);
    assert_eq!(
        json::dumps(&expected, json::DUMPS_COMPACT),
        json::dumps(&actual, json::DUMPS_COMPACT),
        "{}",
        json::dumps(&case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _scan_jev_judgment(archive: Path)
fn check_scan(oracle: &mut Oracle, archive: &Path, uid: u32) {
    let case = Value::object(vec![
        ("op", Value::string("scan")),
        ("archive", path_value(archive)),
    ]);
    let expected = oracle.ask(&case);
    let actual = render_scan(archive, uid);
    assert_eq!(
        json::dumps(&expected, json::DUMPS_COMPACT),
        json::dumps(&actual, json::DUMPS_COMPACT),
        "{}",
        json::dumps(&case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _last_jev_judgment(now: float)
fn check_last(
    oracle: &mut Oracle,
    cache: &mut JevCache,
    root: &Path,
    uid: u32,
    now: f64,
    fresh: bool,
) {
    let case = Value::object(vec![
        ("op", Value::string("last")),
        ("root", path_value(root)),
        ("now", Value::Float(now)),
        ("fresh", Value::Bool(fresh)),
    ]);
    let expected = oracle.ask(&case);
    let actual = render_last(cache, root, uid, now, fresh);
    assert_eq!(
        json::dumps(&expected, json::DUMPS_COMPACT),
        json::dumps(&actual, json::DUMPS_COMPACT),
        "{}",
        json::dumps(&case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _last_jev_judgment(now: float)
fn check_all(
    oracle: &mut Oracle,
    cache: &mut JevCache,
    root: &Path,
    archive: &Path,
    uid: u32,
    now: f64,
) {
    check_signature(oracle, archive);
    check_scan(oracle, archive, uid);
    check_last(oracle, cache, root, uid, now, true);
}

// telemetry.py: def _scan_jev_judgment(archive: Path)
fn judged(model_json: &str, finished_json: &str, recorded_json: Option<&str>) -> String {
    let mut body = format!(
        "{{\"result\":{{\"stages\":{{\"intake\":{{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":{model_json}}}}}}}}}"
    );
    body.pop();
    if !finished_json.is_empty() {
        body.push_str(&format!(",\"finishedUnix\":{finished_json}"));
    }
    if let Some(recorded) = recorded_json {
        body.push_str(&format!(",\"recordedUnix\":{recorded}"));
    }
    body.push('}');
    body
}

// telemetry.py: def _scan_jev_judgment(archive: Path)
fn fuzz_file(rng: &mut XorShift64Star, archive: &Path, index: usize) {
    let secs = if rng.below(3) == 0 {
        500
    } else {
        100 + index as u64 * 3
    };
    let mode = if rng.below(6) == 0 { 0o644 } else { 0o600 };
    let name = format!("f{index}.json");
    let models = ["alpha", "gpt-4.1 (preview)", "bad\nmodel", "", " A", "9ok"];
    let model = quote(rng.choice(&models));
    let long = "B".repeat(90 + rng.below(20));
    match rng.below(12) {
        0 => {
            plant(archive, &name, &judged(&model, "120", None), mode, secs);
        }
        1 => {
            plant(
                archive,
                &name,
                &judged(&quote(&long), "12.5", Some("4")),
                mode,
                secs,
            );
        }
        2 => {
            plant(
                archive,
                &name,
                &format!(
                    "{{\"finishedUnix\":0,\"recordedUnix\":77,\"stages\":{{\"intake\":{{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":{model}}}}}}}"
                ),
                mode,
                secs,
            );
        }
        3 => {
            plant(
                archive,
                &format!("note{index}.txt"),
                &judged("\"txt\"", "9", None),
                0o600,
                secs + 50,
            );
        }
        4 => {
            fs::create_dir(archive.join(format!("dir{index}.json"))).expect("subdir");
        }
        5 => {
            let target = plant(
                archive.parent().expect("parent"),
                &format!("out{index}.json"),
                &judged("\"linked\"", "8", None),
                0o600,
                secs + 80,
            );
            symlink(target, archive.join(&name)).expect("symlink");
        }
        6 => {
            plant(archive, &name, "{", 0o600, secs);
        }
        7 => {
            plant(archive, &name, "[1, {\"status\": \"JUDGED\"}]", 0o600, secs);
        }
        8 => {
            plant(
                archive,
                &name,
                &format!(
                    "{{\"finishedUnix\":3,\"result\":{{\"stages\":{{\"intake\":{{\"status\":\"PENDING\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":{model}}}}}}}}}"
                ),
                mode,
                secs,
            );
        }
        9 => {
            plant(
                archive,
                &name,
                &format!(
                    "{{\"finishedUnix\":\"12\",\"result\":\"nope\",\"stages\":{{\"intake\":{{\"status\":\"JUDGED\",\"kind\":\"other\",\"model\":{model}}}}}}}"
                ),
                mode,
                secs,
            );
        }
        10 => {
            plant(archive, &name, &judged("12", "", None), mode, secs);
        }
        _ => {
            plant(
                archive,
                &name,
                &judged("true", "100000000000000000000", None),
                mode,
                secs,
            );
        }
    }
}

#[test]
// telemetry.py: def _last_jev_judgment(now: float)
fn jev_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_jev.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let mut cache = JevCache::new();
    let home = oracle.home.clone();

    let missing_root = home.join("missing");
    fs::create_dir_all(&missing_root).expect("missing root");
    check_all(
        &mut oracle,
        &mut cache,
        &missing_root,
        &missing_root.join("archive"),
        uid,
        NOW,
    );

    let (mode_root, mode_archive) = archive_at(&home, "mode-755", 0o755);
    plant(
        &mode_archive,
        "open.json",
        &judged("\"mode-model\"", "20", None),
        0o600,
        20,
    );
    check_all(&mut oracle, &mut cache, &mode_root, &mode_archive, uid, NOW);

    let link_root = home.join("symlink-archive");
    let real = link_root.join("real");
    fs::create_dir_all(&real).expect("real");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).expect("real mode");
    plant(
        &real,
        "inside.json",
        &judged("\"via-link\"", "30", None),
        0o600,
        30,
    );
    symlink(&real, link_root.join("archive")).expect("archive symlink");
    check_all(
        &mut oracle,
        &mut cache,
        &link_root,
        &link_root.join("archive"),
        uid,
        NOW,
    );

    let file_root = home.join("archive-file");
    fs::create_dir_all(&file_root).expect("file root");
    plant(&file_root, "archive", "not a directory", 0o600, 1);
    check_all(
        &mut oracle,
        &mut cache,
        &file_root,
        &file_root.join("archive"),
        uid,
        NOW,
    );

    let (empty_root, empty_archive) = archive_at(&home, "empty", 0o700);
    check_all(
        &mut oracle,
        &mut cache,
        &empty_root,
        &empty_archive,
        uid,
        NOW,
    );

    let solos = [
        (
            "int-finished",
            judged("\"int-model\"", "12", None),
            12,
        ),
        (
            "float-finished",
            judged("\"float-model\"", "12.5", None),
            13,
        ),
        (
            "zero-finished",
            judged("\"recorded-model\"", "0", Some("77")),
            5,
        ),
        (
            "zero-only",
            judged("\"zero-only\"", "0", None),
            6,
        ),
        ("missing-times", judged("\"mtime-model\"", "", None), 33),
        (
            "string-finished",
            judged("\"string-time\"", "\"12\"", None),
            44,
        ),
        (
            "bool-finished",
            judged("\"bool-time\"", "true", None),
            61,
        ),
        (
            "big-finished",
            judged("\"big-time\"", "100000000000000000000", None),
            60,
        ),
        (
            "future",
            judged("\"future-model\"", "5000000", None),
            70,
        ),
        (
            "model-missing",
            "{\"finishedUnix\":18,\"result\":{\"stages\":{\"intake\":{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\"}}}}".to_string(),
            18,
        ),
        (
            "model-number",
            judged("12", "19", None),
            19,
        ),
        (
            "model-control",
            judged("\"bad\\nname\"", "21", None),
            21,
        ),
        (
            "model-label",
            judged("\"gpt-4.1 (preview)\"", "22", None),
            22,
        ),
        (
            "top-stages",
            "{\"finishedUnix\":15,\"stages\":{\"intake\":{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":\"top-stage\"}}}".to_string(),
            15,
        ),
        (
            "result-not-dict",
            "{\"finishedUnix\":16,\"result\":\"nope\",\"stages\":{\"intake\":{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":\"fallback-stages\"}}}".to_string(),
            16,
        ),
        (
            "result-list",
            "{\"finishedUnix\":17,\"result\":[1],\"stages\":{\"intake\":{\"status\":\"JUDGED\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":\"list-result\"}}}".to_string(),
            17,
        ),
    ];
    for (name, body, secs) in solos {
        let (root, archive) = archive_at(&home, name, 0o700);
        plant(&archive, "only.json", &body, 0o600, secs);
        check_all(&mut oracle, &mut cache, &root, &archive, uid, NOW);
    }
    let (long_root, long_archive) = archive_at(&home, "model-long", 0o700);
    plant(
        &long_archive,
        "only.json",
        &judged(&quote(&"A".repeat(97)), "23", None),
        0o600,
        23,
    );
    check_all(&mut oracle, &mut cache, &long_root, &long_archive, uid, NOW);

    for (name, width) in [("model-95", 95usize), ("model-96", 96), ("model-97", 97)] {
        let (root, archive) = archive_at(&home, name, 0o700);
        plant(
            &archive,
            "only.json",
            &judged(&quote(&"M".repeat(width)), "24", None),
            0o600,
            24,
        );
        check_all(&mut oracle, &mut cache, &root, &archive, uid, NOW);
    }

    for (name, mode) in [
        ("dir-700", 0o700u32),
        ("dir-750", 0o750),
        ("dir-710", 0o710),
        ("dir-770", 0o770),
    ] {
        let (root, archive) = archive_at(&home, name, mode);
        plant(
            &archive,
            "only.json",
            &judged("\"group-bits\"", "25", None),
            0o600,
            25,
        );
        check_all(&mut oracle, &mut cache, &root, &archive, uid, NOW);
    }

    let (names_root, names_archive) = archive_at(&home, "names", 0o700);
    plant(&names_archive, "notes.txt", "{}", 0o600, 3);
    plant(&names_archive, "A.json", "{}", 0o600, 7);
    plant(&names_archive, "a.json", "{\"a\":1}", 0o600, 7);
    plant(&names_archive, "cafe.json", "{}", 0o600, 8);
    plant(&names_archive, "café.json", "{\"c\":1}", 0o600, 9);
    plant(&names_archive, "m.json", "{}", 0o600, 11);
    plant(&names_archive, "n.json", "{\"n\":1}", 0o600, 11);
    fs::create_dir(names_archive.join("x.json")).expect("x.json dir");
    let outside = plant(
        &names_root,
        "outside.json",
        &judged("\"hidden\"", "1", None),
        0o600,
        9000,
    );
    symlink(outside, names_archive.join("y.json")).expect("y.json");
    check_all(
        &mut oracle,
        &mut cache,
        &names_root,
        &names_archive,
        uid,
        NOW,
    );

    let (skip_root, skip_archive) = archive_at(&home, "skips", 0o700);
    plant(
        &skip_archive,
        "notes.txt",
        &judged("\"txt-win\"", "900", None),
        0o600,
        900,
    );
    fs::create_dir(skip_archive.join("x.json")).expect("skip dir");
    let skip_target = plant(
        &skip_root,
        "followed.json",
        &judged("\"followed\"", "880", None),
        0o600,
        8800,
    );
    symlink(skip_target, skip_archive.join("y.json")).expect("skip symlink");
    plant(
        &skip_archive,
        "loose.json",
        &judged("\"loose\"", "870", None),
        0o644,
        870,
    );
    plant(&skip_archive, "bad.json", "{", 0o600, 860);
    plant(
        &skip_archive,
        "array.json",
        "[{\"status\":\"JUDGED\"}]",
        0o600,
        850,
    );
    plant(&skip_archive, "empty.json", "", 0o600, 845);
    plant(
        &skip_archive,
        "pending.json",
        "{\"finishedUnix\":840,\"result\":{\"stages\":{\"intake\":{\"status\":\"OPEN\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":\"nope\"}}}}",
        0o600,
        840,
    );
    plant(
        &skip_archive,
        "kind.json",
        "{\"finishedUnix\":830,\"result\":{\"stages\":{\"intake\":{\"status\":\"JUDGED\",\"kind\":\"other.kind\",\"model\":\"nope\"}}}}",
        0o600,
        830,
    );
    plant(
        &skip_archive,
        "intake.json",
        "{\"finishedUnix\":820,\"result\":{\"stages\":{\"intake\":\"JUDGED\"}}}",
        0o600,
        820,
    );
    plant(
        &skip_archive,
        "stages.json",
        "{\"finishedUnix\":810,\"result\":{\"stages\":[]}}",
        0o600,
        810,
    );
    plant(
        &skip_archive,
        "winner.json",
        &judged("\"winner-after-skips\"", "7", None),
        0o600,
        100,
    );
    check_all(&mut oracle, &mut cache, &skip_root, &skip_archive, uid, NOW);

    let (hard_root, hard_archive) = archive_at(&home, "hardlink", 0o700);
    let linked = plant(
        &hard_archive,
        "linked.json",
        &judged("\"hard-new\"", "500", None),
        0o600,
        500,
    );
    fs::hard_link(&linked, hard_archive.join("linked-b.json")).expect("hard link");
    plant(
        &hard_archive,
        "older.json",
        &judged("\"hard-old\"", "100", None),
        0o600,
        100,
    );
    check_all(&mut oracle, &mut cache, &hard_root, &hard_archive, uid, NOW);

    let (tie_root, tie_archive) = archive_at(&home, "tie", 0o700);
    plant(
        &tie_archive,
        "tie-a.json",
        &judged("\"from-a\"", "41", None),
        0o600,
        40,
    );
    plant(
        &tie_archive,
        "tie-b.json",
        &judged("\"from-b\"", "42", None),
        0o600,
        40,
    );
    plant(
        &tie_archive,
        "tie-old.json",
        &judged("\"from-old\"", "1", None),
        0o600,
        10,
    );
    check_all(&mut oracle, &mut cache, &tie_root, &tie_archive, uid, NOW);

    let (new_root, new_archive) = archive_at(&home, "newest", 0o700);
    plant(
        &new_archive,
        "old.json",
        &judged("\"old-model\"", "10", None),
        0o600,
        10,
    );
    plant(
        &new_archive,
        "mid.json",
        &judged("\"mid-model\"", "20", None),
        0o600,
        20,
    );
    plant(
        &new_archive,
        "new.json",
        &judged("\"new-model\"", "30", None),
        0o600,
        30,
    );
    plant(
        &new_archive,
        "zzz.json",
        "{\"finishedUnix\":99,\"result\":{\"stages\":{\"intake\":{\"status\":\"NO\",\"kind\":\"chami.intake.typesafe.v1\",\"model\":\"newer\"}}}}",
        0o600,
        95,
    );
    check_all(&mut oracle, &mut cache, &new_root, &new_archive, uid, NOW);

    let (dozen_root, dozen_archive) = archive_at(&home, "dozen", 0o700);
    for index in 0..13 {
        let body = if index == 0 {
            judged("\"too-old\"", "1", None)
        } else {
            "{}".to_string()
        };
        plant(
            &dozen_archive,
            &format!("a{index:02}.json"),
            &body,
            0o600,
            1000 + index,
        );
    }
    check_all(
        &mut oracle,
        &mut cache,
        &dozen_root,
        &dozen_archive,
        uid,
        NOW,
    );

    let (cache_root, cache_archive) = archive_at(&home, "cache", 0o700);
    plant(
        &cache_archive,
        "first.json",
        &judged("\"first\"", "100", None),
        0o600,
        100,
    );
    check_last(&mut oracle, &mut cache, &cache_root, uid, 2_000_000.0, true);
    check_last(
        &mut oracle,
        &mut cache,
        &cache_root,
        uid,
        2_000_000.0,
        false,
    );
    check_last(
        &mut oracle,
        &mut cache,
        &cache_root,
        uid,
        2_000_010.0,
        false,
    );
    check_signature(&mut oracle, &cache_archive);
    check_scan(&mut oracle, &cache_archive, uid);
    plant(
        &cache_archive,
        "second.json",
        &judged("\"second\"", "200", None),
        0o600,
        200,
    );
    check_last(
        &mut oracle,
        &mut cache,
        &cache_root,
        uid,
        2_000_010.0,
        false,
    );
    check_signature(&mut oracle, &cache_archive);
    check_scan(&mut oracle, &cache_archive, uid);

    let (mut rng, count) = corpus(64);
    for index in 0..count {
        let name = format!("fuzz-{index}");
        if rng.below(11) == 0 {
            let root = home.join(&name);
            fs::create_dir_all(&root).expect("fuzz root");
            let archive = root.join("archive");
            check_all(&mut oracle, &mut cache, &root, &archive, uid, NOW);
            continue;
        }
        let mode = if rng.below(5) == 0 { 0o755 } else { 0o700 };
        let (root, archive) = archive_at(&home, &name, mode);
        let files = rng.below(7);
        for file_index in 0..files {
            fuzz_file(&mut rng, &archive, file_index);
        }
        check_all(&mut oracle, &mut cache, &root, &archive, uid, NOW);
        check_last(&mut oracle, &mut cache, &root, uid, NOW + 10.0, false);
        if archive.is_dir() {
            plant(
                &archive,
                "added.json",
                &judged("\"added\"", "400", None),
                0o600,
                400 + index as u64,
            );
            check_last(&mut oracle, &mut cache, &root, uid, NOW + 10.0, false);
            check_signature(&mut oracle, &archive);
            check_scan(&mut oracle, &archive, uid);
        }
    }
}
