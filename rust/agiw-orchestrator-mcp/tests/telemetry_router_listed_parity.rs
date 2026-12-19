pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_live::RouterRecordCache;
use agiw_orchestrator_mcp::telemetry_router_listed::{
    last_router_observation, router_listed_record, LastRouterObservation,
};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use suite_oracle::{corpus, Oracle};

const LIMIT: usize = 3 * 1024 * 1024;
const VALID_BODY: &str = concat!(
    "{\"schemaVersion\":1,\"runId\":\"run1\",\"inputSha256\":",
    "\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\",",
    "\"stage\":\"started\",\"checkpoint\":null,\"startedUnix\":10.0,",
    "\"runLock\":{\"dev\":1,\"ino\":2}}"
);

#[derive(Clone, Copy)]
enum Rec {
    Missing,
    Valid,
    Invalid,
    Unsafe,
    Dir,
    Symlink,
    ParentFile,
}

#[derive(Clone, Copy)]
enum ArcKind {
    Missing,
    File,
    Dangling,
    Dir,
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn write_mode(path: &Path, body: &str, mode: u32) {
    fs::write(path, body).unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions).unwrap();
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn prepare(home: &Path, id: &str, rec: Rec, arc: ArcKind) -> (PathBuf, PathBuf) {
    let base = home.join(id);
    fs::create_dir_all(&base).unwrap();
    let record = base.join("rec");
    let archive = base.join("arc");
    let path = match rec {
        Rec::Missing => record,
        Rec::Valid => {
            write_mode(&record, VALID_BODY, 0o600);
            record
        }
        Rec::Invalid => {
            write_mode(&record, "{", 0o600);
            record
        }
        Rec::Unsafe => {
            write_mode(&record, VALID_BODY, 0o644);
            record
        }
        Rec::Dir => {
            fs::create_dir(&record).unwrap();
            record
        }
        Rec::Symlink => {
            symlink(base.join("absent-target"), &record).unwrap();
            record
        }
        Rec::ParentFile => {
            write_mode(&record, "x", 0o600);
            record.join("child.json")
        }
    };
    match arc {
        ArcKind::Missing => {}
        ArcKind::File => write_mode(&archive, "{\"done\":1}", 0o600),
        ArcKind::Dangling => symlink(base.join("no-archive"), &archive).unwrap(),
        ArcKind::Dir => fs::create_dir(&archive).unwrap(),
    }
    (path, archive)
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn listed_case(path: &Path, archive: &Path, read: bool) -> Value {
    Value::object(vec![
        ("fn", Value::string("listed")),
        ("path", Value::string(path.to_str().unwrap())),
        ("archive", Value::string(archive.to_str().unwrap())),
        ("read", Value::Bool(read)),
    ])
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn rust_listed(path: &Path, archive: &Path, read: bool, uid: u32, sleeps: &mut Vec<f64>) -> Value {
    let mut cache = RouterRecordCache::default();
    let mut sleeper = |duration: f64| sleeps.push(duration);
    let (status, record, info) =
        router_listed_record(path, archive, read, LIMIT, uid, &mut cache, &mut sleeper);
    Value::object(vec![
        ("status", Value::string(status)),
        ("record", record.unwrap_or(Value::Null)),
        ("has_info", Value::Bool(info.is_some())),
        (
            "sleeps",
            Value::Array(sleeps.iter().copied().map(Value::Float).collect()),
        ),
    ])
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn compare_listed(oracle: &mut Oracle, path: &Path, archive: &Path, read: bool, uid: u32) -> Value {
    let case = listed_case(path, archive, read);
    let expected = oracle.ask(&case);
    let mut sleeps = Vec::new();
    let actual = rust_listed(path, archive, read, uid, &mut sleeps);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT),
        "{}",
        json::dumps(&case, json::DUMPS_COMPACT)
    );
    actual
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn note_listed(answer: &Value, saw: &mut [bool; 6]) {
    let status = answer.get("status").and_then(Value::as_str).unwrap_or("");
    match status {
        "ok" => saw[0] = true,
        "unread" => saw[1] = true,
        "finished" => saw[2] = true,
        "unreadable" => saw[3] = true,
        _ => {}
    }
    let Some(Value::Array(sleeps)) = answer.get("sleeps") else {
        return;
    };
    if sleeps.len() == 2
        && sleeps
            .iter()
            .all(|item| matches!(item, Value::Float(v) if *v == 0.02))
    {
        saw[4] = true;
    }
    if sleeps.is_empty() && status == "unreadable" {
        saw[5] = true;
    }
}

// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
fn last_case(sampled: Value, value: Value, wall: Value, max_age: f64) -> Value {
    Value::object(vec![
        ("fn", Value::string("last")),
        ("sampled", sampled),
        ("value", value),
        ("wall", wall),
        ("max_age", Value::Float(max_age)),
    ])
}

// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
fn wall_of(value: &Value) -> f64 {
    match value {
        Value::Float(wall) => *wall,
        Value::String(text) if text.as_str() == Some("nan") => f64::NAN,
        _ => panic!("wall"),
    }
}

// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
fn rust_last(case: &Value) -> Value {
    let last = LastRouterObservation::new();
    if let (Some(Value::Float(sampled)), Some(value)) = (case.get("sampled"), case.get("value")) {
        if !matches!(value, Value::Null) {
            last.store(*sampled, value.clone());
        }
    }
    let wall = wall_of(case.get("wall").unwrap());
    let max_age = match case.get("max_age") {
        Some(Value::Float(age)) => *age,
        _ => panic!("max_age"),
    };
    Value::object(vec![(
        "value",
        last_router_observation(&last, wall, max_age).unwrap_or(Value::Null),
    )])
}

// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
fn compare_last(oracle: &mut Oracle, case: &Value) -> Value {
    let expected = oracle.ask(case);
    let actual = rust_last(case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT),
        "{}",
        json::dumps(case, json::DUMPS_COMPACT)
    );
    actual
}

#[test]
// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
fn router_listed_record_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_listed.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let fixed = [
        (Rec::Missing, ArcKind::Missing, true),
        (Rec::Missing, ArcKind::Missing, false),
        (Rec::Missing, ArcKind::File, true),
        (Rec::Missing, ArcKind::File, false),
        (Rec::Missing, ArcKind::Dangling, true),
        (Rec::Missing, ArcKind::Dir, true),
        (Rec::Valid, ArcKind::Missing, true),
        (Rec::Valid, ArcKind::File, true),
        (Rec::Valid, ArcKind::Missing, false),
        (Rec::Valid, ArcKind::Dangling, false),
        (Rec::Invalid, ArcKind::Missing, true),
        (Rec::Invalid, ArcKind::File, false),
        (Rec::Unsafe, ArcKind::Missing, true),
        (Rec::Unsafe, ArcKind::Missing, false),
        (Rec::Dir, ArcKind::Missing, true),
        (Rec::Dir, ArcKind::File, false),
        (Rec::Symlink, ArcKind::Missing, true),
        (Rec::Symlink, ArcKind::Dir, false),
        (Rec::ParentFile, ArcKind::Missing, true),
        (Rec::ParentFile, ArcKind::File, true),
        (Rec::ParentFile, ArcKind::Dangling, false),
    ];
    let mut saw = [false; 6];
    for (index, (rec, arc, read)) in fixed.into_iter().enumerate() {
        let (path, archive) = prepare(&oracle.home, &format!("c{index}"), rec, arc);
        let answer = compare_listed(&mut oracle, &path, &archive, read, uid);
        note_listed(&answer, &mut saw);
    }
    let (mut rng, count) = corpus(64);
    let recs = [
        Rec::Missing,
        Rec::Valid,
        Rec::Invalid,
        Rec::Unsafe,
        Rec::Dir,
        Rec::Symlink,
        Rec::ParentFile,
    ];
    let arcs = [
        ArcKind::Missing,
        ArcKind::File,
        ArcKind::Dangling,
        ArcKind::Dir,
    ];
    for index in 0..count {
        let rec = *rng.choice(&recs);
        let arc = *rng.choice(&arcs);
        let read = rng.below(2) == 0;
        let (path, archive) = prepare(&oracle.home, &format!("z{index}"), rec, arc);
        let answer = compare_listed(&mut oracle, &path, &archive, read, uid);
        note_listed(&answer, &mut saw);
    }
    assert!(saw[0] && saw[1] && saw[2] && saw[3] && saw[4] && saw[5]);
}

#[test]
// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
fn last_router_observation_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_listed.pyfragment"));
    let object = Value::object(vec![
        ("lane", Value::string("mac")),
        ("n", Value::integer(1)),
    ]);
    let sampled = Value::Float(1000.0);
    let cases = [
        last_case(Value::Null, Value::Null, Value::Float(0.0), 5.0),
        last_case(sampled.clone(), object.clone(), Value::Float(999.0), 5.0),
        last_case(
            sampled.clone(),
            object.clone(),
            Value::Float(998.9999999),
            5.0,
        ),
        last_case(sampled.clone(), object.clone(), Value::Float(1000.0), 5.0),
        last_case(sampled.clone(), object.clone(), Value::Float(1005.0), 5.0),
        last_case(
            sampled.clone(),
            object.clone(),
            Value::Float(1005.0000001),
            5.0,
        ),
        last_case(sampled.clone(), object.clone(), Value::Float(1000.0), 0.0),
        last_case(
            sampled.clone(),
            object.clone(),
            Value::Float(1000.0000001),
            0.0,
        ),
        last_case(sampled.clone(), object.clone(), Value::string("nan"), 5.0),
        last_case(sampled.clone(), Value::Null, Value::Float(1000.0), 5.0),
        last_case(Value::Null, object.clone(), Value::Float(1000.0), 5.0),
        last_case(sampled, object, Value::Float(1004.5), 5.0),
    ];
    let mut saw_some = false;
    let mut saw_none = false;
    for case in cases {
        let answer = compare_last(&mut oracle, &case);
        match answer.get("value") {
            Some(Value::Null) => saw_none = true,
            Some(_) => saw_some = true,
            None => {}
        }
    }
    assert!(saw_some && saw_none);
}
