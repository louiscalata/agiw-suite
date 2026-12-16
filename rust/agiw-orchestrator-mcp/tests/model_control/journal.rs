use crate::fuzz_support::{soup, XorShift64Star};
use crate::{compare, Temp};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::model_control::journal::{DurableModelJournal, Identity, JournalError};
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

const SCRIPT: &str = r#"
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from durable_model_journal import DurableModelJournal
path = Path(sys.argv[2]) / "python"
journal = DurableModelJournal(path)
for line in sys.stdin:
    name, arguments = json.loads(line)
    if name == "inject":
        path.write_bytes(arguments.encode() if arguments is not None else b'\xff')
    try:
        value = journal.read() if name == "inject" else getattr(journal, name)(**arguments)
        result = {"ok": value}
    except Exception as exc:
        result = {"raised": type(exc).__name__.upper(), "message": str(exc)}
    if name != "inject":
        result["disk"] = path.read_text() if path.exists() else None
    print(json.dumps(result, sort_keys=True, separators=(",", ":")))
"#;

const ID: Identity<'_> = Identity {
    operation_id: "abcde0123456789fabcde0123456789f",
    action: "unload",
    model_id: "instance-A",
    model_key: "publisher/model",
};

// durable_model_journal.py: def read(self)
fn answer(result: Result<Value, JournalError>) -> Value {
    match result {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(error) => Value::object(vec![
            ("raised", Value::string(error.code())),
            ("message", Value::string(&error.to_string())),
        ]),
    }
}

// durable_model_journal.py: def _match(record, *, operation_id, action, model_id, model_key, generation)
fn identity() -> Value {
    Value::object(vec![
        ("operation_id", Value::string(ID.operation_id)),
        ("action", Value::string(ID.action)),
        ("model_id", Value::string(ID.model_id)),
        ("model_key", Value::string(ID.model_key)),
    ])
}

#[test]
// durable_model_journal.py: def confirm_recovered(self, *, operation_id, action, model_id, model_key, generation, observed_at, recovery_started_at)
fn journal_transactions() {
    let home = Temp::new();
    let path = home.0.join("rust");
    let journal = DurableModelJournal::new(&path).expect("absolute path");
    let mut input = String::new();
    let mut expected = String::new();
    let empty = || Value::object(Vec::new());
    let mut case = |name, args, outcome| {
        let request = Value::Array(vec![Value::string(name), args]);
        writeln!(input, "{}", json::dumps(&request, DUMPS_COMPACT_SORTED)).unwrap();
        let mut result = answer(outcome);
        result.set(
            "disk",
            fs::read_to_string(&path).map_or(Value::Null, Value::String),
        );
        writeln!(expected, "{}", json::dumps(&result, DUMPS_COMPACT_SORTED)).unwrap();
    };
    case("read", empty(), journal.read());
    for _ in 0..2 {
        case(
            "provision_new",
            empty(),
            journal.provision_new().map(|()| Value::Null),
        );
    }
    case("read", empty(), journal.read());
    for started in [-1.0, 100.0, 101.0] {
        let mut args = identity();
        args.set("started_at", Value::Float(started));
        case("begin", args, journal.begin(ID, started));
    }
    for (generation, finished, cleanup, observed) in [
        (2, 101.0, true, None),
        (1, 99.0, true, None),
        (1, 101.0, false, Some(102.0)),
        (1, 101.0, true, Some(100.0)),
        (1, 101.0, false, None),
    ] {
        let mut args = identity();
        args.set("generation", Value::integer(generation.into()));
        args.set("finished_at", Value::Float(finished));
        args.set("cleanup_confirmed", Value::Bool(cleanup));
        args.set("observed_at", observed.map_or(Value::Null, Value::Float));
        case(
            "finish",
            args,
            journal.finish(
                ID,
                generation,
                finished,
                cleanup,
                observed.map(Value::Float).as_ref(),
            ),
        );
    }
    for observed in [102.0, 103.0, 104.0, 105.0] {
        if observed == 103.0 {
            let mut args = identity();
            args.set("generation", Value::integer(1));
            args.set("finished_at", Value::Float(102.0));
            args.set("cleanup_confirmed", Value::Bool(true));
            case("finish", args, journal.finish(ID, 1, 102.0, true, None));
        }
        let mut args = identity();
        args.set("generation", Value::integer(1));
        args.set("observed_at", Value::Float(observed));
        args.set("recovery_started_at", Value::Float(103.0));
        case(
            "confirm_recovered",
            args,
            journal.confirm_recovered(ID, 1, &Value::Float(observed), 103.0),
        );
    }
    let mut args = identity();
    args.set("started_at", Value::Float(110.0));
    case("begin", args, journal.begin(ID, 110.0));
    let mut args = identity();
    args.set("generation", Value::integer(2));
    args.set("finished_at", Value::Float(112.0));
    args.set("cleanup_confirmed", Value::Bool(true));
    args.set("observed_at", Value::Float(111.0));
    case(
        "finish",
        args,
        journal.finish(ID, 2, 112.0, true, Some(&Value::Float(111.0))),
    );
    case("read", empty(), journal.read());
    compare(SCRIPT, &home.0, &input, &expected);
}

#[test]
// durable_model_journal.py: def _read_locked(self)
fn journal_corruption_and_evidence() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let home = Temp::new();
    let path = home.0.join("rust");
    let journal = DurableModelJournal::new(&path).unwrap();
    journal.provision_new().unwrap();
    let before = journal.begin(ID, 100.0).unwrap();
    let mut input = String::from("[\"provision_new\",{}]\n");
    let mut ready = answer(Ok(Value::Null));
    ready.set(
        "disk",
        Value::String(json::dumps(
            &Value::object(vec![
                ("schema", Value::integer(1)),
                ("generation", Value::integer(0)),
                ("phase", Value::string("ready")),
                ("operation", Value::Null),
            ]),
            DUMPS_COMPACT_SORTED,
        )),
    );
    let mut expected = json::dumps(&ready, DUMPS_COMPACT_SORTED) + "\n";
    let mut inject = |raw: Option<String>| {
        fs::write(
            &path,
            raw.as_ref().map_or(&[0xff][..], |text| text.as_bytes()),
        )
        .unwrap();
        let request = Value::Array(vec![
            Value::string("inject"),
            raw.map_or(Value::Null, Value::String),
        ]);
        writeln!(input, "{}", json::dumps(&request, DUMPS_COMPACT_SORTED)).unwrap();
        writeln!(
            expected,
            "{}",
            json::dumps(&answer(journal.read()), DUMPS_COMPACT_SORTED)
        )
        .unwrap();
    };
    inject(None);
    for raw in [
        "",
        "{",
        "[]",
        r#"{"a":1,"\u0061":0}"#,
        r#"{"x":{"x":2,"x":1}}"#,
        r#"{"schema":NaN}"#,
        "Infinity",
        "-Infinity",
        r#"{"x":NaN,"x":1}"#,
        r#"{"generation":0,"operation":null,"phase":"ready","schema":true}"#,
        r#"{"generation":9223372036854775808,"operation":null,"phase":"ready","schema":1}"#,
        r#"{"generation":1,"operation":null,"phase":"ready","schema":1}"#,
        r#"{"generation":1,"operation":null,"phase":"pending","schema":1}"#,
    ] {
        inject(Some(raw.to_owned()));
    }
    let valid = json::dumps(&before, DUMPS_COMPACT_SORTED);
    for size in [4096, 4097] {
        inject(Some(format!("{valid:<size$}")));
    }
    for (key, value) in [
        ("operationId", Value::string(&"A".repeat(32))),
        ("action", Value::string("stop")),
        ("modelId", Value::string("-bad")),
        ("modelKey", Value::string("bad key")),
        ("startedAt", Value::Bool(true)),
        ("updatedAt", Value::integer(99)),
        ("finishedAt", Value::integer(99)),
        ("cleanupConfirmed", Value::integer(1)),
        ("observedAt", Value::integer(100)),
    ] {
        let mut record = before.clone();
        let mut op = before.get("operation").unwrap().clone();
        op.set(key, value);
        record.set("operation", op);
        inject(Some(json::dumps(&record, DUMPS_COMPACT_SORTED)));
    }
    inject(Some(valid.replace("pending", "confirmed")));
    inject(Some(valid.replace("100.0", "9007199254740993").replace(
        "\"updatedAt\":9007199254740993",
        "\"updatedAt\":9007199254740992.0",
    )));
    for _ in 0..count {
        let mut raw = valid.clone();
        let index = rng.below(raw.len());
        let length = rng.below(5).min(raw.len() - index);
        raw.replace_range(index..index + length, &soup(&mut rng, 3));
        inject(Some(raw));
    }
    compare(SCRIPT, &home.0, &input, &expected);
}

#[test]
// durable_model_journal.py: def _locked(self, *, provision_lock=False)
fn journal_ownership() {
    let home = Temp::new();
    let mut input = String::new();
    let mut expected = String::new();
    for variant in [
        "missing",
        "missing_lock",
        "missing_file",
        "linked",
        "symlink",
        "open",
        "open_lock",
        "open_directory",
        "symlink_lock",
    ] {
        let root = home.0.join(variant);
        let path = root.join("state");
        let lock = root.join("state.lock");
        let other = root.join("other");
        let journal = DurableModelJournal::new(&path).unwrap();
        if variant != "missing" {
            fs::create_dir(&root).unwrap();
            journal.provision_new().unwrap();
        }
        let chmod =
            |path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        match variant {
            "missing" => (),
            "missing_lock" => fs::remove_file(&lock).unwrap(),
            "missing_file" => fs::remove_file(&path).unwrap(),
            "linked" => fs::hard_link(&path, &other).unwrap(),
            "symlink" | "symlink_lock" => {
                let file = if variant == "symlink" { &path } else { &lock };
                fs::rename(file, &other).unwrap();
                symlink(&other, file).unwrap();
            }
            "open" => chmod(&path, 0o644),
            "open_lock" => chmod(&lock, 0o644),
            "open_directory" => chmod(&root, 0o777),
            _ => unreachable!(),
        }
        writeln!(input, "{variant}").unwrap();
        writeln!(
            expected,
            "{}",
            json::dumps(&answer(journal.read()), DUMPS_COMPACT_SORTED)
        )
        .unwrap();
    }
    compare(
        r#"
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from durable_model_journal import DurableModelJournal
for line in sys.stdin:
    journal = DurableModelJournal(Path(sys.argv[2]) / line.strip() / "state")
    try:
        result = {"ok":journal.read()}
    except Exception as exc:
        result = {"raised":type(exc).__name__.upper(),"message":str(exc)}
    print(json.dumps(result,sort_keys=True,separators=(",",":")))
"#,
        &home.0,
        &input,
        &expected,
    );
}
