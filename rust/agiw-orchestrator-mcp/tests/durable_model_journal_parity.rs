pub mod suite_oracle;

use agiw_orchestrator_mcp::durable_model_journal::{
    self as journal, DurableModelJournal, Identity, JournalError,
};
use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, s, text};
use agiw_orchestrator_mcp::json::{self, Value};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null};

const ID: Identity<'_> = Identity {
    operation_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    model_id: "model-1",
    model_key: "model/base",
    action: "load",
};

// durable_model_journal.py: def _validate(record)
fn run(j: &DurableModelJournal, op: &str, arg: &Value) -> Result<Value, JournalError> {
    let args = || array(arg);
    let generation = || count(&args()[0]) as u64;
    match op {
        "finite" => journal::finite_time(arg).map(Bool),
        "pairs" => journal::unique_pairs(
            args()
                .iter()
                .map(|p| (text(&array(p)[0]).to_owned(), array(p)[1].clone())),
        ),
        "constant" => journal::invalid_constant(text(arg)),
        "validate" => journal::validate(arg).map(|()| arg.clone()),
        "relative" => DurableModelJournal::new("relative").map(|_| Null),
        "provision" => j.provision_new().map(|()| Null),
        "begin" => j.begin_value(ID, arg.clone()),
        "finish" => j.finish_value(
            ID,
            generation(),
            args()[1].clone(),
            args()[2].clone(),
            Some(&args()[3]),
        ),
        "recover" => j.confirm_recovered_value(ID, generation(), &args()[1], &args()[2]),
        "match" => DurableModelJournal::match_operation(&args()[0], ID, count(&args()[1]) as u64)
            .map(|()| Null),
        "read" => j.read(),
        _ => unreachable!(),
    }
}

// durable_model_journal.py: def read(self)
fn check(oracle: &mut Oracle, op: &str, arg: Value) {
    let path = oracle.home.join("rust");
    let journal = DurableModelJournal::new(&path).unwrap();
    let actual = match run(&journal, op, &arg) {
        Ok(val) => Array(vec![s("ok"), val]),
        Err(e) => Array(vec![s(e.code()), s(e.0)]),
    };
    let case = Array(vec![s(op), arg]);
    let expected = oracle.ask(&case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
        "{case:?}"
    );
    for suffix in ["", ".lock"] {
        let state = |name: &str| {
            let file = oracle.home.join(format!("{name}{suffix}"));
            fs::symlink_metadata(&file)
                .ok()
                .map(|m| (m.permissions().mode(), fs::read(&file).ok()))
        };
        assert_eq!(state("rust"), state("python"), "{case:?}");
    }
}

#[test]
#[should_panic(expected = "VALUEERROR: PosixPath('/') has an empty name")]
// durable_model_journal.py: def __init__(self, path)
fn root_has_no_lock_name() {
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    assert_eq!(
        oracle.ask(&Array(vec![s("root"), s("/")])),
        Array(vec![s("VALUEERROR"), s("PosixPath('/') has an empty name")])
    );
    drop(oracle);
    let _ = DurableModelJournal::new("/");
}

#[test]
// durable_model_journal.py: def _finite_time(value)
fn overflowing_time() {
    use agiw_orchestrator_mcp::model_control::{ModelControl, Options, Runner};
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    check(&mut oracle, "provision", Null);
    let huge = Value::Integer(format!("1{}", "0".repeat(400)));
    check(&mut oracle, "begin", huge.clone());
    check(&mut oracle, "begin", Value::integer(1));
    let path = oracle.home.join("rust");
    let mut record = DurableModelJournal::new(&path).unwrap().read().unwrap();
    let mut operation = record.get("operation").unwrap().clone();
    operation.set("startedAt", huge);
    record.set("operation", operation);
    let raw = json::dumps(&record, json::DUMPS_COMPACT);
    fs::write(&path, &raw).unwrap();
    let expected = oracle.ask(&Array(vec![s("startup"), s(raw)]));
    let mut options = Options::new(|| Ok(Null), Runner::Injected(Box::new(|_, _| Ok(()))));
    options.journal_path = Some(path);
    let actual = match ModelControl::new(options) {
        Ok(_) => Array(vec![s("ok"), Null]),
        Err(e) => Array(vec![s(e.code()), s(e.0)]),
    };
    assert_eq!(actual, expected);
}

#[test]
// durable_model_journal.py: def _read_locked(self)
fn single_journal_read() {
    use std::io::Read;
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    let record = br#"{"schema":1,"generation":0,"phase":"ready","operation":null}"#;
    let reader = record.as_slice().chain(b"!".as_slice());
    let expected = oracle.ask(&Array(vec![
        s("append"),
        s(std::str::from_utf8(record).unwrap()),
    ]));
    assert_eq!(
        DurableModelJournal::read_record(reader).map(|v| Array(vec![s("ok"), v])),
        Ok(expected)
    );
}

#[test]
// durable_model_journal.py: def begin(self, *, operation_id, action, model_id, model_key, started_at)
fn lifecycle() {
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    let mut call = |op, arg| check(&mut oracle, op, arg);
    call("relative", Null);
    call("read", Null);
    call("provision", Null);
    call("provision", Null);
    call("read", Null);
    for start in [
        Null,
        Bool(true),
        Value::integer(0),
        Float(-0.5),
        Value::integer(10),
        Value::integer(11),
    ] {
        call("begin", start);
    }
    for (g, time, cleanup, observation) in [
        (2, 12, Bool(true), Null),
        (1, 2, Bool(true), Null),
        (1, 12, Value::integer(1), Null),
        (1, 12, Bool(false), Value::integer(13)),
        (1, 12, Bool(true), Value::integer(10)),
        (1, 12, Bool(false), Null),
    ] {
        call(
            "finish",
            Array(vec![
                Value::integer(g),
                Value::integer(time),
                cleanup,
                observation,
            ]),
        );
    }
    call(
        "recover",
        Array(vec![
            Value::integer(1),
            Value::integer(15),
            Value::integer(14),
        ]),
    );
    call(
        "finish",
        Array(vec![Value::integer(1), Float(12.5), Bool(true), Null]),
    );
    for (g, observed, start) in [(2, 15, 14), (1, 11, 10), (1, 14, 14), (1, 15, 14)] {
        call(
            "recover",
            Array(vec![
                Value::integer(g),
                Value::integer(observed),
                Value::integer(start),
            ]),
        );
    }
    call("begin", Float(16.0));
    call(
        "finish",
        Array(vec![
            Value::integer(2),
            Float(17.0),
            Bool(true),
            Value::integer(18),
        ]),
    );
    call("read", Null);
}

#[test]
// durable_model_journal.py: def _validate(record)
fn validation() {
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    let (mut rng, cases) = corpus(128);
    let op = Value::object(vec![
        ("operationId", s(ID.operation_id)),
        ("modelId", s(ID.model_id)),
        ("modelKey", s(ID.model_key)),
        ("action", s(ID.action)),
        ("startedAt", Value::integer(5)),
        ("updatedAt", Value::integer(6)),
        ("observedAt", Null),
        ("finishedAt", Null),
        ("cleanupConfirmed", Bool(false)),
    ]);
    for c in ["NaN", "Infinity", "-Infinity"] {
        check(&mut oracle, "constant", s(c));
    }
    for value in [
        Value::Integer(format!("1{}", "0".repeat(308))),
        Value::Integer(format!("-1{}", "0".repeat(308))),
        Float(f64::INFINITY),
        Float(f64::NAN),
    ] {
        check(&mut oracle, "finite", value);
    }
    for i in 0..cases {
        let name = s(soup(&mut rng, 6));
        let pairs = Array(vec![
            Array(vec![name.clone(), Value::integer(2)]),
            Array(vec![
                if i % 2 == 0 { name.clone() } else { s("extra") },
                Bool(true),
            ]),
        ]);
        check(&mut oracle, "pairs", pairs);
        let value = rng
            .choice(&[
                Null,
                name,
                Value::integer(0),
                Value::integer(6),
                Bool(true),
                Float(-1.4),
                Value::integer(1 << 63),
                Float(5.1),
            ])
            .clone();
        check(&mut oracle, "finite", value.clone());
        let mut operation = op.clone();
        let mut record = Value::object(vec![
            ("schema", Value::integer(1)),
            ("phase", s("pending")),
            ("generation", Value::integer(1)),
            ("operation", operation.clone()),
        ]);
        let field = *rng.choice(&[
            "operationId",
            "action",
            "modelId",
            "modelKey",
            "startedAt",
            "updatedAt",
            "finishedAt",
            "observedAt",
            "cleanupConfirmed",
            "extra",
        ]);
        if i % 3 == 0 {
            record.set(
                rng.choice(&["schema", "phase", "generation", "unknown"]),
                value,
            );
        } else if i % 3 == 1 {
            operation.set(field, value);
            record.set("operation", operation);
        }
        check(&mut oracle, "validate", record.clone());
        check(
            &mut oracle,
            "match",
            Array(vec![record, Value::integer((i % 2) as i128)]),
        );
    }
}

#[test]
// durable_model_journal.py: def _read_locked(self)
fn private_files_and_corruption() {
    let mut oracle = Oracle::new(include_str!("durable_model_journal.pyfragment"));
    check(&mut oracle, "provision", Null);
    let paths = [oracle.home.join("rust"), oracle.home.join("python")];
    for raw in [
        b"bad".to_vec(),
        vec![255],
        b"{\"a\":0,\"a\":null}".to_vec(),
        b"[Infinity]".to_vec(),
        [vec![b'['; 1200], vec![b']'; 1200]].concat(),
        b"{}".to_vec(),
        vec![b' '; 4097],
    ] {
        for p in &paths {
            fs::write(p, &raw).unwrap();
        }
        check(&mut oracle, "read", Null);
    }
    for p in &paths {
        fs::set_permissions(p, fs::Permissions::from_mode(0o644)).unwrap();
    }
    check(&mut oracle, "read", Null);
    for p in &paths {
        fs::remove_file(p).unwrap();
        symlink("absent", p).unwrap();
    }
    check(&mut oracle, "read", Null);
    for p in &paths {
        fs::remove_file(p).unwrap();
    }
    check(&mut oracle, "read", Null);
    for p in &paths {
        fs::write(p, b"{}").unwrap();
        fs::remove_file(p.with_extension("lock")).unwrap();
    }
    check(&mut oracle, "provision", Null);
    check(&mut oracle, "read", Null);
}
