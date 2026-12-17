use super::*;
use std::fs;

// telemetry.py: def _real_root(root: Path) -> Path
fn path_value(path: &Path) -> Value {
    Value::string(path.to_str().expect("UTF-8 fixture path"))
}

#[test]
// telemetry.py: def _find_lms() -> str | None
fn find_lms_paths_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let cwd = scratch.mkdir("search", 0o700);
    let target = scratch.write("search/valid/lms", b"", 0o700);
    scratch.write("search/denied/lms", b"", 0o600);
    scratch.write("search/rel-home/.lmstudio/bin/lms", b"", 0o700);
    scratch.mkdir("search/directory/lms", 0o700);
    let broken = scratch.mkdir("search/broken", 0o700);
    let linked = scratch.mkdir("search/linked", 0o700);
    symlink("missing", broken.join("lms")).expect("dangling link");
    symlink(&target, linked.join("lms")).expect("executable link");
    let mut root_set = roots(PathBuf::from("rel-home"), scratch.path().join("router"));
    root_set.current_dir = cwd.clone();
    let absolute = format!("denied:{}/:valid", linked.display());
    for path in [
        absolute.as_str(),
        "missing:broken:directory:denied:valid",
        "linked/:valid",
        "./valid//",
        "valid:linked",
        "",
        "broken:missing",
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("find_lms")),
            ("home", path_value(&root_set.home)),
            ("cwd", path_value(&cwd)),
            ("path", Value::string(path)),
        ]);
        let python = oracle.ask(&case);
        let found = find_lms(&root_set, Some(OsStr::new(path)));
        let rust = wire_ok(found.as_deref().map_or(Value::Null, path_value));
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn safe_file_types_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let linked = scratch.write("linked", b"{}", 0o600);
    for name in ["second", "third"] {
        fs::hard_link(&linked, scratch.path().join(name)).expect("hard link");
    }
    let fifo = scratch.path().join("fifo");
    for (path, expected) in [
        (linked, "VALUEERROR"),
        (scratch.mkdir("dir", 0o700), "VALUEERROR"),
        (fifo.clone(), "VALUEERROR"),
        (
            scratch.write("utf8", b"{\"v\":\"\xff\"}", 0o600),
            "UNICODEDECODEERROR",
        ),
        (scratch.write("json", b"{", 0o600), "JSONDECODEERROR"),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("safe_file")),
            ("path", path_value(&path)),
            ("fifo", Value::Bool(path == fifo)),
            ("limit", Value::integer(64)),
        ]);
        let python = oracle.ask(&case);
        assert_eq!(python.get("error"), Some(&Value::string(expected)));
        let rust = wire_result(safe_file(&path, 64, agiw_posix_sys::getuid()));
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry_records.py: def _safe_file(path: Path, limit: int) -> dict[str, Any]
fn safe_file_maximum_limit_matches_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let path = scratch.write("small.json", b"{}", 0o600);
    let case = Value::object(vec![
        ("kind", Value::string("safe_file")),
        ("path", path_value(&path)),
        ("limit", Value::integer(usize::MAX as i128)),
    ]);
    let python = oracle.ask(&case);
    let rust = wire_result(safe_file(&path, usize::MAX, agiw_posix_sys::getuid()));
    assert_same(&case, &python, &rust);
}

#[test]
// telemetry.py: def _router_record(path: Path, info: os.stat_result) -> tuple[str, dict[str, Any] | None]
fn router_record_size_matches_python() {
    const MAX_STATE: usize = 3 * 1024 * 1024;
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let mut cache = RouterRecordCache::default();
    let mut data = b"{}".to_vec();
    for size in [MAX_STATE, MAX_STATE + 1] {
        data.resize(size, b' ');
        let path = scratch.write("active.json", &data, 0o600);
        let case = Value::object(vec![
            ("kind", Value::string("router_record")),
            ("path", path_value(&path)),
        ]);
        let python = oracle.ask(&case);
        let info = fs::symlink_metadata(&path).expect("active record");
        let result = router_record(
            &path,
            &info,
            MAX_STATE,
            agiw_posix_sys::getuid(),
            &mut cache,
        );
        assert_same(&case, &python, &wire_ok(router_record_value(result)));
    }
}

#[test]
// telemetry.py: def _real_root(root: Path) -> Path
fn real_root_symlink_paths_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let root = scratch.path();
    let real = scratch.mkdir("real", 0o700);
    symlink(&real, root.join("absolute")).expect("absolute symlink");
    symlink("real", root.join("relative")).expect("relative symlink");
    symlink("loop-b", root.join("loop-a")).expect("first loop link");
    symlink("loop-a", root.join("loop-b")).expect("second loop link");
    for path in [
        root.join("loop-a/missing"),
        root.join("absolute/child"),
        root.join("relative/../relative/child"),
        PathBuf::from("./src/../tests"),
        PathBuf::from("/../../"),
    ] {
        let case = Value::object(vec![
            ("kind", Value::string("real_root")),
            ("root", path_value(&path)),
        ]);
        let python = oracle.ask(&case);
        let rust = wire_result(real_root(&path).map(|resolved| path_value(&resolved)));
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry.py: def _router_namespace_initialized() -> bool
fn router_namespace_lock_matches_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    scratch.mkdir("archive", 0o700);
    scratch.mkdir("checkpoints", 0o700);
    let lock = scratch.write("owner.lock", b"", 0o600);
    let case = Value::object(vec![
        ("kind", Value::string("router_namespace")),
        ("root", path_value(scratch.path())),
    ]);
    for (mode, linked) in [(0o600, false), (0o640, false), (0o600, true)] {
        fs::set_permissions(&lock, fs::Permissions::from_mode(mode)).expect("lock mode");
        if linked {
            fs::hard_link(&lock, scratch.path().join("linked")).expect("linked owner lock");
        }
        let python = oracle.ask(&case);
        let rust = wire_result(
            router_namespace_initialized(scratch.path(), agiw_posix_sys::getuid()).map(Value::Bool),
        );
        assert_same(&case, &python, &rust);
    }
}

#[test]
// telemetry.py: def _router_listing(directory: Path, suffix: str) -> tuple[list[str], bool, str]
fn router_listing_boundaries_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let active = scratch.mkdir("active", 0o700);
    let mut count = 0;
    for (size, suffix) in [(1, ""), (4096, ".json"), (4097, ".json")] {
        while count < size {
            fs::File::create(active.join(format!("run-{count}.json"))).expect("entry");
            count += 1;
        }
        let case = Value::object(vec![
            ("kind", Value::string("router_listing")),
            ("path", path_value(&active)),
            ("suffix", Value::string(suffix)),
        ]);
        let python = oracle.ask(&case);
        let result = router_listing(&active, suffix, agiw_posix_sys::getuid());
        assert_same(&case, &python, &wire_result(result.map(listing_value)));
    }
}

#[test]
// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
fn router_note_fields_match_python() {
    let scratch = Scratch::new();
    let mut oracle = Oracle::new();
    let case = Value::object(vec![
        ("kind", Value::string("router_note")),
        ("root", path_value(scratch.path())),
        ("runId", Value::string("run-a")),
    ]);
    let valid = value!(
        r#"{"schemaVersion":1,"kind":"codemode.router.note.v1","runId":"run-a","inputSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","operation":"work","client":"codex","host":"mac","admission":"shared","phase":"running","resource":null,"step":"backend","sinceUnix":1000.0,"untilUnix":null,"pid":41}"#
    );
    for (key, value) in [
        ("schemaVersion", Value::Bool(true)),
        ("kind", Value::string("other")),
        ("runId", Value::string("run-b")),
        ("inputSha256", Value::String("A".repeat(64))),
        ("operation", Value::Array(Vec::new())),
        ("client", Value::string("missing")),
        ("host", Value::Bool(false)),
        ("admission", Value::Null),
        ("phase", Value::string("finished")),
        ("resource", Value::string("unknown")),
        ("step", Value::string("unknown")),
        ("sinceUnix", Value::Bool(true)),
        ("untilUnix", Value::string("soon")),
        ("pid", Value::integer(0)),
        ("pid", Value::Bool(true)),
        ("extra", Value::Null),
    ] {
        let mut note = valid.clone();
        note.set(key, value);
        let json = json::dumps(&note, json::DUMPS_COMPACT);
        scratch.write("notes/run-a.json", json.as_bytes(), 0o600);
        let python = oracle.ask(&case);
        assert_eq!(python, wire_ok(Value::Null), "invalid {key}");
        let rust = router_note(scratch.path(), "run-a", agiw_posix_sys::getuid());
        assert_same(&case, &python, &wire_ok(rust.unwrap_or(Value::Null)));
    }
}
