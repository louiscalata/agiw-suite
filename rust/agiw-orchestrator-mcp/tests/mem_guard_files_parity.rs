mod oracle_batch;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common as common;
use agiw_orchestrator_mcp::mem_guard_events as events;
use agiw_orchestrator_mcp::mem_guard_probes::LevelFile;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const ORACLE: &str = r#"
import json, math, os, sys
sys.path.insert(0, sys.argv[1])
import mem_guard as g
from mem_guard_events import Journal
from mem_guard_probes import LevelFile
uid = os.getuid()
for line in sys.stdin:
    op, path, arg = json.loads(line)
    try:
        if op == "dir":
            g._ensure_private_dir(g.Path(path), uid)
            result = "OK"
        elif op == "read":
            inode = []
            value = g._read_small_json(path, arg, uid, inode=inode)
            result = [json.dumps(value, sort_keys=True, separators=(",", ":")), bool(inode)]
        elif op == "write":
            obj, exclusive = arg
            if obj == "nan":
                obj = {"x": math.nan}
            g._write_file(g.Path(path), "state.json", obj, exclusive=exclusive)
            result = "OK"
        elif op == "lwrite":
            result = LevelFile(path, clock=lambda: 1765800000.12345).write(arg)
        elif op == "lread":
            value = LevelFile(path, clock=lambda: 1765800001.5).read()
            result = json.dumps(value, sort_keys=True, separators=(",", ":"))
        else:
            event, max_bytes = arg
            result = Journal(path, clock=lambda: 1765800000.12345, max_bytes=max_bytes).write(event)
    except Exception as exc:
        result = type(exc).__name__.upper()
        if isinstance(exc, (OSError, g.RegistryError)):
            result += ": " + str(exc).replace("/python-", "/rust-")
    print(json.dumps(result, sort_keys=True, separators=(",", ":")))
"#;

// mem_guard_common.py: def _read_small_json(path, limit, uid, *, dir_fd=None, inode=None)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/os.py: def walk(top, topdown=True, onerror=None, followlinks=False)
fn listing(base: &Path, directory: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.map(|entry| entry.expect("entry").path()).collect();
    paths.sort();
    for path in paths {
        let shown = path
            .strip_prefix(base)
            .expect("inside")
            .display()
            .to_string();
        let meta = std::fs::symlink_metadata(&path).expect("lstat");
        let raw = if meta.is_file() {
            String::from_utf8_lossy(&std::fs::read(&path).expect("read")).to_string()
        } else {
            String::new()
        };
        let content = match &mut json::loads(&raw, json::LOADS) {
            json::Parsed::Value(Value::Object(pairs)) if shown.ends_with("level.json") => {
                json::dumps(
                    &Value::Object(pairs.drain(..).filter(|(k, _)| k != "pid").collect()),
                    DUMPS_COMPACT_SORTED,
                )
            }
            _ => raw,
        };
        let content = if meta.is_file() {
            content
        } else {
            String::new()
        };
        let shown = if shown.contains(".tmp") {
            "<tmp>".to_string()
        } else {
            shown
        };
        out.push(format!("{shown} {:o} {content}", meta.mode()));
        if meta.is_dir() {
            listing(base, &path, out);
        }
    }
}

// CPython 3.13, Lib/os.py: def makedirs(name, mode=0o777, exist_ok=False)
fn setup(base: &Path, kind: &str) {
    std::fs::create_dir_all(base).expect("base");
    let mode = |path: &Path, bits: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).expect("chmod")
    };
    match kind {
        "dir-open" => {
            std::fs::create_dir(base.join("t")).expect("dir");
            mode(&base.join("t"), 0o755);
        }
        "file" => std::fs::write(base.join("t"), "x").expect("file"),
        "link-dir" => {
            std::fs::create_dir(base.join("real")).expect("dir");
            std::os::unix::fs::symlink(base.join("real"), base.join("t")).expect("link");
        }
        "link-file" => {
            std::fs::write(base.join("real"), "{}").expect("file");
            std::os::unix::fs::symlink(base.join("real"), base.join("t")).expect("link");
        }
        "parent-file" => std::fs::write(base.join("p"), "x").expect("file"),
        "json-ok" => {
            std::fs::write(base.join("t"), "{\"a\": [1, 2.5, \"\\u00e9\"]}").expect("file")
        }
        "json-big" => {
            std::fs::write(base.join("t"), format!("\"{}\"", "a".repeat(64))).expect("file")
        }
        "json-edge" => {
            std::fs::write(base.join("t"), format!("\"{}\"", "a".repeat(30))).expect("file")
        }
        "json-bad" => std::fs::write(base.join("t"), b"\xff{").expect("file"),
        "json-deep" => {
            std::fs::write(base.join("t"), "[".repeat(5000) + &"]".repeat(5000)).expect("file")
        }
        "json-nan" => std::fs::write(base.join("t"), "NaN").expect("file"),
        "fifo" => {
            let status = Command::new("mkfifo")
                .arg(base.join("t"))
                .status()
                .expect("mkfifo");
            assert!(status.success());
        }
        "target-exists" => {
            std::fs::write(base.join("state.json"), "old").expect("file");
        }
        "target-dir" => std::fs::create_dir(base.join("state.json")).expect("dir"),
        "journal-big" => {
            std::fs::write(base.join("journal.jsonl"), "x".repeat(40)).expect("file");
            mode(&base.join("journal.jsonl"), 0o600);
        }
        "journal-link" => {
            std::fs::write(base.join("real"), "").expect("file");
            std::os::unix::fs::symlink(base.join("real"), base.join("journal.jsonl"))
                .expect("link");
        }
        "level-ok" | "level-open" | "level-stale" | "level-future" | "level-bom" | "level-big"
        | "level-empty" | "level-schema" | "level-overflow" => {
            let body = match kind {
                "level-overflow" => format!(r#"{{"schemaVersion":1,"source":"sysctl","writtenAt":{},"pressure":2}}"#, "9".repeat(400)),
                "level-stale" => r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765799990.0,"pid":7,"pressure":2,"availablePercent":40,"ramBytes":68719476736}"#.to_string(),
                "level-future" => r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765800003.0,"pid":7,"pressure":2,"availablePercent":40,"ramBytes":68719476736}"#.to_string(),
                "level-bom" => format!("\u{feff}{}", r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765800000.0,"pid":7,"pressure":2,"availablePercent":40,"ramBytes":68719476736}"#),
                "level-big" => r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765800000.0,"pid":7,"pressure":2,"availablePercent":40,"ramBytes":68719476736,"pad":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}"#.to_string(),
                "level-empty" => r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765800000.0,"pressure":null}"#.to_string(),
                "level-schema" => r#"{"schemaVersion":2,"source":"sysctl","writtenAt":1765800000.0,"pressure":2}"#.to_string(),
                _ => r#"{"schemaVersion":1,"source":"sysctl","writtenAt":1765800000.0,"pid":7,"pressure":2,"availablePercent":40,"ramBytes":68719476736}"#.to_string(),
            };
            std::fs::write(base.join("level.json"), body).expect("file");
            mode(
                &base.join("level.json"),
                if kind == "level-open" { 0o644 } else { 0o600 },
            );
        }
        _ => {}
    }
}

// CPython 3.13, Lib/traceback.py: def format_exception_only(exc, /, value=_sentinel, *, show_group=False)
fn shown(error: &common::Error) -> String {
    match error {
        common::Error::ValueError(code) => code.to_string(),
        _ => format!("{}: {}", error.code(), error.text()),
    }
}

// CPython 3.13, Lib/re/__init__.py: def sub(pattern, repl, string, count=0, flags=0)
fn untemp(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest
        .find("/.state.json.")
        .or_else(|| rest.find("/.level.json."))
    {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail.find(".tmp").expect("temp suffix") + 4;
        out.push_str("/<tmp>");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

// CPython 3.13, Modules/timemodule.c: static PyObject *time_time(PyObject *self, PyObject *unused)
fn written_clock() -> f64 {
    1765800000.12345
}

// CPython 3.13, Modules/timemodule.c: static PyObject *time_time(PyObject *self, PyObject *unused)
fn read_clock() -> f64 {
    1765800001.5
}

#[test]
// mem_guard_common.py: def _read_small_json(path, limit, uid, *, dir_fd=None, inode=None)
fn private_files_and_journal_match_python() {
    python_version::require_python();
    let scratch = agiw_orchestrator_mcp::urandom::mkdtemp("agiw-mg-files-").expect("mkdtemp");
    let object = r#"{"b":1,"a":[true,null,"x"]}"#;
    let cases: Vec<(&str, &str, &str, String)> = vec![
        ("dir", "none", "a/b/t", "null".into()),
        ("dir", "none", "t", "null".into()),
        ("dir", "dir-open", "t", "null".into()),
        ("dir", "file", "t", "null".into()),
        ("dir", "link-dir", "t", "null".into()),
        ("dir", "link-file", "t", "null".into()),
        ("dir", "parent-file", "p/t", "null".into()),
        ("read", "json-ok", "t", "64".into()),
        ("read", "json-big", "t", "64".into()),
        ("read", "json-edge", "t", "32".into()),
        ("read", "json-bad", "t", "64".into()),
        ("read", "json-deep", "t", "20000".into()),
        ("read", "json-nan", "t", "64".into()),
        ("read", "link-file", "t", "64".into()),
        ("read", "dir-open", "t", "64".into()),
        ("read", "fifo", "t", "64".into()),
        ("read", "none", "t", "64".into()),
        ("write", "none", "", format!("[{object},false]")),
        ("write", "none", "", format!("[{object},true]")),
        ("write", "target-exists", "", format!("[{object},false]")),
        ("write", "target-exists", "", format!("[{object},true]")),
        ("write", "target-dir", "", format!("[{object},false]")),
        ("write", "none", "", "[\"nan\",false]".into()),
        ("write", "none", "missing", format!("[{object},false]")),
        (
            "journal",
            "none",
            "j/journal.jsonl",
            "[{\"event\":\"x\",\"n\":1.5},1048576]".into(),
        ),
        (
            "journal",
            "journal-big",
            "journal.jsonl",
            "[{\"event\":\"y\"},40]".into(),
        ),
        (
            "journal",
            "journal-big",
            "journal.jsonl",
            "[{\"event\":\"y\"},41]".into(),
        ),
        (
            "journal",
            "journal-link",
            "journal.jsonl",
            "[{\"event\":\"z\"},100]".into(),
        ),
        ("journal", "none", "journal.jsonl", "[[1,2],100]".into()),
        (
            "journal",
            "parent-file",
            "p/journal.jsonl",
            "[{\"event\":\"z\"},100]".into(),
        ),
        ("lwrite", "none", "s/level.json", r#"{"levelSource":"sysctl","pressure":2,"availablePercent":40,"ramBytes":68719476736,"swapUsedBytes":1024,"swapTotalBytes":2048}"#.into()),
        ("lwrite", "dir-open", "t/level.json", r#"{"levelSource":"sysctl","pressure":2,"availablePercent":40,"ramBytes":68719476736,"swapUsedBytes":1024,"swapTotalBytes":2048}"#.into()),
        ("lwrite", "none", "level.json", r#"{"levelSource":"level-file","pressure":2}"#.into()),
        ("lwrite", "none", "level.json", r#"{"levelSource":"sysctl","pressure":9}"#.into()),
        ("lwrite", "none", "level.json", "[1]".into()),
        ("lwrite", "parent-file", "p/level.json", r#"{"levelSource":"sysctl","pressure":2,"availablePercent":40,"ramBytes":68719476736,"swapUsedBytes":1024,"swapTotalBytes":2048}"#.into()),
        ("lwrite", "level-ok", "level.json", r#"{"levelSource":"sysctl","pressure":2,"availablePercent":40,"ramBytes":68719476736,"swapUsedBytes":1024,"swapTotalBytes":2048}"#.into()),
        ("lwrite", "link-dir", "t/level.json", r#"{"levelSource":"sysctl","pressure":2,"availablePercent":40,"ramBytes":68719476736,"swapUsedBytes":1024,"swapTotalBytes":2048}"#.into()),
        ("lread", "level-ok", "level.json", "null".into()),
        ("lread", "level-open", "level.json", "null".into()),
        ("lread", "level-overflow", "level.json", "null".into()),
        ("lread", "level-stale", "level.json", "null".into()),
        ("lread", "level-future", "level.json", "null".into()),
        ("lread", "level-bom", "level.json", "null".into()),
        ("lread", "level-big", "level.json", "null".into()),
        ("lread", "level-empty", "level.json", "null".into()),
        ("lread", "level-schema", "level.json", "null".into()),
        ("lread", "link-file", "t", "null".into()),
        ("lread", "fifo", "t", "null".into()),
        ("lread", "none", "level.json", "null".into()),
        ("lread", "dir-open", "t", "null".into()),
    ];
    let mut input = String::new();
    for (index, (op, kind, name, arg)) in cases.iter().enumerate() {
        for side in ["python", "rust"] {
            setup(&scratch.join(format!("{side}-{index}")), kind);
        }
        let target = scratch.join(format!("python-{index}")).join(name);
        input.push_str(&format!(
            "[\"{op}\",{},{arg}]\n",
            json::dumps(
                &Value::string(target.to_str().expect("UTF-8")),
                DUMPS_COMPACT_SORTED
            )
        ));
    }
    let expected: Vec<String> = oracle_batch::run(
        Command::new(oracle_batch::python()).args([
            "-I",
            "-B",
            "-c",
            ORACLE,
            repository_root().to_str().expect("UTF-8"),
        ]),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(expected.len(), cases.len());
    let uid = agiw_posix_sys::getuid();
    for (index, (op, kind, name, arg)) in cases.iter().enumerate() {
        let base = scratch.join(format!("rust-{index}"));
        let target = base.join(name);
        let parsed = match json::loads(arg, json::LOADS) {
            json::Parsed::Value(value) => value,
            _ => panic!("case argument"),
        };
        let string = |text: &str| json::dumps(&Value::string(text), DUMPS_COMPACT_SORTED);
        let rust = match *op {
            "dir" => string(
                &common::ensure_private_dir(&target, uid)
                    .err()
                    .map_or("OK".to_string(), |error| shown(&error)),
            ),
            "read" => {
                let limit = arg.parse().expect("limit");
                let (value, inode) = common::read_small_json_file(&target, limit, uid);
                let value = json::dumps(&value.unwrap_or(Value::Null), DUMPS_COMPACT_SORTED);
                json::dumps(
                    &Value::Array(vec![Value::string(value), Value::Bool(inode.is_some())]),
                    DUMPS_COMPACT_SORTED,
                )
            }
            "write" => {
                let Value::Array(items) = &parsed else {
                    panic!("write args")
                };
                let obj = match &items[0] {
                    Value::String(_) => Value::object(vec![("x", Value::Float(f64::NAN))]),
                    other => other.clone(),
                };
                let exclusive = matches!(items[1], Value::Bool(true));
                string(
                    &common::write_file(&target, "state.json", &obj, exclusive)
                        .err()
                        .map_or("OK".to_string(), |error| shown(&error)),
                )
            }
            "lwrite" => {
                let level = LevelFile::new(target.clone(), 3.0, written_clock, uid);
                match level.write(&parsed) {
                    Ok(written) => json::dumps(&Value::Bool(written), DUMPS_COMPACT_SORTED),
                    Err(error) => string(&shown(&error)),
                }
            }
            "lread" => {
                let level = LevelFile::new(target.clone(), 3.0, read_clock, uid);
                match level.read() {
                    Ok(value) => string(&json::dumps(
                        &value.unwrap_or(Value::Null),
                        DUMPS_COMPACT_SORTED,
                    )),
                    Err(error) => string(error.code()),
                }
            }
            _ => {
                let Value::Array(items) = &parsed else {
                    panic!("journal args")
                };
                let max_bytes = match &items[1] {
                    Value::Integer(text) => text.parse().expect("max"),
                    _ => panic!("max"),
                };
                match events::journal_write(&target, &items[0], 1765800000.12345, max_bytes) {
                    Ok(written) => json::dumps(&Value::Bool(written), DUMPS_COMPACT_SORTED),
                    Err(error) => string(&shown(&error)),
                }
            }
        };
        assert_eq!(
            untemp(&rust),
            untemp(&expected[index]),
            "case {index}: {op} {kind} {name}"
        );
        let mut python_tree = Vec::new();
        let mut rust_tree = Vec::new();
        let python_base = scratch.join(format!("python-{index}"));
        listing(&python_base, &python_base, &mut python_tree);
        listing(&base, &base, &mut rust_tree);
        assert_eq!(python_tree, rust_tree, "case {index}: {op} {kind} {name}");
    }
    std::fs::remove_dir_all(&scratch).expect("cleanup");
}
