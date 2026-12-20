pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_router_projection::ProjectionError;
use agiw_orchestrator_mcp::telemetry_router_rows::{per_run_row, router_row};
use suite_oracle::{corpus, Oracle, XorShift64Star};

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const BAD_SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde";
const RUN_A: &str = "0123456789abcdef0123456789abcdef";
const RUN_B: &str = "fedcba9876543210fedcba9876543210";
const RUN_UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const RUN_UUID_B: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn err_value(error: &ProjectionError) -> Value {
    let class_name = match error.code {
        "TYPEERROR" => "TypeError",
        "VALUEERROR" => "ValueError",
        "KEYERROR" => "KeyError",
        "ATTRIBUTEERROR" => "AttributeError",
        "OVERFLOWERROR" => "OverflowError",
        other => other,
    };
    Value::Array(vec![Value::string("ERR"), Value::string(class_name)])
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn flagged(case: &Value, key: &str) -> bool {
    matches!(case.get(key), Some(Value::Bool(value)) if *value)
}

// telemetry.py: def _per_run_row(run_id: str, record: dict[str, Any] | None, readable: bool)
fn rust_answer(case: &Value) -> Value {
    let run_id = case.get("run_id").and_then(Value::as_str);
    let layout = case.get("layout").and_then(Value::as_str).unwrap_or("");
    let record = case
        .get("record")
        .filter(|value| !matches!(value, Value::Null));
    let readable = flagged(case, "readable");
    let per_run = flagged(case, "per_run");
    let result = if case.get("fn").and_then(Value::as_str) == Some("per_run") {
        per_run_row(run_id.unwrap_or(""), record, readable)
    } else {
        router_row(run_id, layout, record, readable, per_run)
    };
    match result {
        Ok(value) => value,
        Err(error) => err_value(&error),
    }
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn compare(oracle: &mut Oracle, case: &Value) {
    let expected = oracle.ask(case);
    let actual = rust_answer(case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT),
        "{}",
        json::dumps(case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn row_case(
    run_id: Option<&str>,
    layout: &str,
    record: Value,
    readable: bool,
    per_run: bool,
) -> Value {
    Value::object(vec![
        ("fn", Value::string("row")),
        ("run_id", run_id.map(Value::string).unwrap_or(Value::Null)),
        ("layout", Value::string(layout)),
        ("record", record),
        ("readable", Value::Bool(readable)),
        ("per_run", Value::Bool(per_run)),
    ])
}

// telemetry.py: def _per_run_row(run_id: str, record: dict[str, Any] | None, readable: bool)
fn per_run_case(run_id: &str, record: Value, readable: bool) -> Value {
    Value::object(vec![
        ("fn", Value::string("per_run")),
        ("run_id", Value::string(run_id)),
        ("layout", Value::string("per-run")),
        ("record", record),
        ("readable", Value::Bool(readable)),
        ("per_run", Value::Bool(true)),
    ])
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False)
fn run_lock(dev: Value, ino: Value) -> Value {
    Value::object(vec![("dev", dev), ("ino", ino)])
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False)
fn checkpoint(
    run_id: &str,
    stage: &str,
    sequence: Value,
    evidence: Value,
    recorded: Value,
) -> Value {
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(SHA)),
        ("sequence", sequence),
        ("stage", Value::string(stage)),
        ("evidence", evidence),
        ("recordedUnix", recorded),
    ])
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False)
fn route_record(
    run_id: &str,
    stage: &str,
    checkpoint_value: Value,
    started: Value,
    sequence: Option<Value>,
    run_lock_value: Option<Value>,
) -> Value {
    let mut record = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(SHA)),
        ("stage", Value::string(stage)),
        ("checkpoint", checkpoint_value),
        ("startedUnix", started),
    ]);
    if let Some(sequence) = sequence {
        record.set("sequence", sequence);
    }
    if let Some(run_lock_value) = run_lock_value {
        record.set("runLock", run_lock_value);
    }
    record
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn with_code(run_id: &str, stage: &str, evidence: Value, per_run: bool) -> Value {
    let lock = if per_run {
        Some(run_lock(Value::integer(7), Value::integer(9)))
    } else {
        None
    };
    route_record(
        run_id,
        stage,
        checkpoint(
            run_id,
            stage,
            Value::integer(3),
            evidence,
            Value::integer(40),
        ),
        Value::integer(10),
        Some(Value::integer(3)),
        lock,
    )
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn push_both(cases: &mut Vec<Value>, run_id: &str, other: &str, record: Value, per_run: bool) {
    for readable in [true, false] {
        for layout in ["active", "queued"] {
            cases.push(row_case(
                Some(run_id),
                layout,
                record.clone(),
                readable,
                per_run,
            ));
        }
        cases.push(row_case(
            Some(other),
            "per-run",
            record.clone(),
            readable,
            per_run,
        ));
        cases.push(row_case(None, "active", record.clone(), readable, per_run));
        cases.push(per_run_case(run_id, record.clone(), readable));
        cases.push(per_run_case(other, record.clone(), readable));
    }
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False)
fn fixed_cases() -> Vec<Value> {
    let mut cases = Vec::new();
    let ids = [(RUN_A, RUN_B), (RUN_UUID, RUN_UUID_B)];
    for (run_id, other) in ids {
        let bare = route_record(
            run_id,
            "started",
            Value::Null,
            Value::integer(10),
            None,
            None,
        );
        push_both(&mut cases, run_id, other, bare, false);
        let locked = route_record(
            run_id,
            "started",
            Value::Null,
            Value::Float(1.5),
            None,
            Some(run_lock(Value::integer(0), Value::integer(0))),
        );
        push_both(&mut cases, run_id, other, locked, true);
        let ordered = with_code(
            run_id,
            "started",
            Value::object(vec![
                ("code", Value::string("ROUTER_X9")),
                ("recoveryRequired", Value::Bool(true)),
                ("selectedHost", Value::string("windows")),
            ]),
            false,
        );
        push_both(&mut cases, run_id, other, ordered, false);
    }
    let long = format!("A{}", "B".repeat(63));
    let longer = format!("A{}", "C".repeat(64));
    let codes = [
        Value::string("A"),
        Value::string("ROUTER_X9"),
        Value::string(&long),
        Value::string("A_B0"),
        Value::string(&longer),
        Value::string("router"),
        Value::string("9ABC"),
        Value::string(""),
        Value::string("ABC\n"),
        Value::string("ABc"),
        Value::integer(1),
        Value::Bool(true),
        Value::Null,
        Value::Array(vec![Value::string("A")]),
    ];
    for code in codes {
        let record = with_code(
            RUN_A,
            "incomplete",
            Value::object(vec![("code", code)]),
            false,
        );
        push_both(&mut cases, RUN_A, RUN_B, record, false);
    }
    for recovery in [
        Value::Bool(true),
        Value::Bool(false),
        Value::integer(1),
        Value::string("true"),
        Value::Null,
    ] {
        let record = with_code(
            RUN_UUID,
            "incomplete",
            Value::object(vec![
                ("code", Value::string("A")),
                ("recoveryRequired", recovery),
            ]),
            true,
        );
        push_both(&mut cases, RUN_UUID, RUN_UUID_B, record, true);
    }
    let mac_stages = [
        "intake_intent",
        "intake_response",
        "mac_return_intent",
        "mac_return_response",
        "final_validation_intent",
    ];
    for stage in mac_stages {
        let record = with_code(
            RUN_A,
            stage,
            Value::object(vec![
                ("selectedHost", Value::string("windows")),
                ("code", Value::string("A")),
            ]),
            false,
        );
        push_both(&mut cases, RUN_A, RUN_B, record, false);
    }
    let host_rows = [
        vec![("selectedHost", Value::string("mac"))],
        vec![("selectedHost", Value::string("windows"))],
        vec![("selectedHost", Value::string("auto"))],
        vec![("selectedHost", Value::string("linux"))],
        vec![
            ("selectedHost", Value::string("linux")),
            ("host", Value::string("windows")),
        ],
        vec![("host", Value::string("mac"))],
        vec![("requestedHost", Value::string("auto"))],
        vec![
            ("host", Value::string("nope")),
            ("requestedHost", Value::string("mac")),
        ],
        vec![("selectedHost", Value::string(""))],
        vec![("selectedHost", Value::integer(1))],
        vec![],
    ];
    for pairs in host_rows {
        let mut evidence = vec![("code", Value::string("ROUTER_X9"))];
        evidence.extend(pairs);
        let record = with_code(RUN_A, "incomplete", Value::object(evidence), true);
        push_both(&mut cases, RUN_A, RUN_B, record, true);
    }
    let mut missing = route_record(
        RUN_A,
        "started",
        Value::Null,
        Value::integer(10),
        None,
        None,
    );
    if let Value::Object(pairs) = &mut missing {
        pairs.retain(|(key, _)| key.as_str() != Some("checkpoint"));
    }
    push_both(&mut cases, RUN_A, RUN_B, missing, false);
    let broken = [
        route_record(
            RUN_A,
            "incomplete",
            Value::Null,
            Value::integer(10),
            None,
            None,
        ),
        route_record(
            RUN_A,
            "started",
            Value::object(vec![]),
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "started",
            Value::string("checkpoint"),
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "started",
            Value::Array(vec![]),
            Value::integer(4),
            Some(Value::integer(1)),
            None,
        ),
        with_code(RUN_A, "incomplete", Value::string("evidence"), false),
        with_code(RUN_A, "incomplete", Value::Null, false),
        with_code(RUN_A, "incomplete", Value::Array(vec![]), false),
        with_code(RUN_A, "incomplete", Value::integer(1), false),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::integer(1),
                Value::object(vec![]),
                Value::integer(2),
            ),
            Value::integer(9),
            None,
            None,
        ),
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("extra", Value::string("x"));
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            if let Value::Object(pairs) = &mut record {
                pairs.retain(|(key, _)| key.as_str() != Some("runId"));
            }
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("stage", Value::integer(1));
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("inputSha256", Value::string(BAD_SHA));
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("schemaVersion", Value::integer(2));
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("schemaVersion", Value::Bool(true));
            record
        },
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                None,
            );
            record.set("schemaVersion", Value::Float(1.0));
            record
        },
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::string("10"),
            None,
            None,
        ),
        route_record(RUN_A, "started", Value::Null, Value::Bool(true), None, None),
        route_record(RUN_A, "started", Value::Null, Value::Null, None, None),
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::integer(10),
            None,
            Some(run_lock(Value::integer(-1), Value::integer(1))),
        ),
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::integer(10),
            None,
            Some(run_lock(Value::Bool(true), Value::integer(1))),
        ),
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::integer(10),
            None,
            Some(run_lock(Value::Float(1.0), Value::integer(1))),
        ),
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::integer(10),
            None,
            Some(Value::string("lock")),
        ),
        {
            let mut record = route_record(
                RUN_A,
                "started",
                Value::Null,
                Value::integer(10),
                None,
                Some(run_lock(Value::integer(1), Value::integer(2))),
            );
            record.get("runLock").is_some().then(|| {
                record.set("runLock", {
                    let mut lock = run_lock(Value::integer(1), Value::integer(2));
                    lock.set("gen", Value::integer(1));
                    lock
                })
            });
            record
        },
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_B,
                "incomplete",
                Value::integer(1),
                Value::object(vec![]),
                Value::integer(12),
            ),
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "started",
                Value::integer(1),
                Value::object(vec![]),
                Value::integer(12),
            ),
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::integer(2),
                Value::object(vec![]),
                Value::integer(12),
            ),
            Value::integer(10),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::integer(0),
                Value::object(vec![]),
                Value::integer(12),
            ),
            Value::integer(10),
            Some(Value::integer(0)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::Bool(true),
                Value::object(vec![]),
                Value::integer(12),
            ),
            Value::integer(10),
            Some(Value::Bool(true)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::integer(1),
                Value::object(vec![]),
                Value::string("12"),
            ),
            Value::integer(30),
            Some(Value::integer(1)),
            None,
        ),
        route_record(
            RUN_A,
            "incomplete",
            checkpoint(
                RUN_A,
                "incomplete",
                Value::integer(1),
                Value::object(vec![]),
                Value::integer(4),
            ),
            Value::integer(30),
            Some(Value::integer(1)),
            None,
        ),
        Value::object(vec![]),
        Value::Array(vec![Value::string(RUN_A)]),
        Value::string("record"),
        Value::integer(1),
        Value::Bool(false),
    ];
    for record in broken {
        push_both(&mut cases, RUN_A, RUN_B, record, true);
        push_both(&mut cases, RUN_A, RUN_B, Value::Null, false);
    }
    cases.push(per_run_case(RUN_A, Value::Null, true));
    cases.push(per_run_case(RUN_A, Value::Null, false));
    cases.push(row_case(None, "", Value::Null, false, false));
    cases.push(row_case(
        Some(""),
        "layout",
        route_record(
            RUN_A,
            "started",
            Value::Null,
            Value::Float(-2.5),
            None,
            None,
        ),
        true,
        false,
    ));
    cases
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False)
fn fuzz_record(rng: &mut XorShift64Star) -> Value {
    let run_id = *rng.choice(&[RUN_A, RUN_B, RUN_UUID, RUN_UUID_B]);
    let per_run = rng.below(2) == 0;
    let lock = per_run.then(|| run_lock(Value::integer(3), Value::integer(4)));
    if rng.below(2) == 0 {
        return route_record(
            run_id,
            "started",
            Value::Null,
            Value::integer(8),
            None,
            lock,
        );
    }
    let stage = *rng.choice(&["incomplete", "started", "intake_intent", "validation"]);
    let host = *rng.choice(&["mac", "windows", "auto", "linux"]);
    route_record(
        run_id,
        stage,
        checkpoint(
            run_id,
            stage,
            Value::integer(1),
            Value::object(vec![
                ("code", Value::string("ROUTER_X9")),
                ("recoveryRequired", Value::Bool(rng.below(2) == 0)),
                ("selectedHost", Value::string(host)),
                ("host", Value::string("mac")),
                ("requestedHost", Value::string("auto")),
            ]),
            Value::integer(20),
        ),
        Value::integer(5),
        Some(Value::integer(1)),
        lock,
    )
}

// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn mutate(rng: &mut XorShift64Star, record: &mut Value) {
    let Value::Object(pairs) = record else {
        return;
    };
    if pairs.is_empty() {
        return;
    }
    let index = rng.below(pairs.len());
    match rng.below(3) {
        0 => {
            pairs.remove(index);
        }
        1 => pairs[index].1 = Value::string("tweaked"),
        _ => {
            let replacement = *rng.choice(&[0, 1, 2, 3]);
            pairs[index].1 = match replacement {
                0 => Value::integer(0),
                1 => Value::Bool(true),
                2 => Value::Null,
                _ => Value::Float(1.25),
            };
        }
    }
}

#[test]
// telemetry.py: def _router_row(run_id: str | None, layout: str, record: dict[str, Any] | None, *, readable: bool, per_run: bool)
fn router_rows_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_rows.pyfragment"));
    for case in fixed_cases() {
        compare(&mut oracle, &case);
    }
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        let mut record = fuzz_record(&mut rng);
        let times = 1 + rng.below(3);
        for _ in 0..times {
            mutate(&mut rng, &mut record);
        }
        let readable = rng.below(2) == 0;
        let per_run = rng.below(2) == 0;
        let run_id = *rng.choice(&[RUN_A, RUN_B, RUN_UUID, "other-run"]);
        let layout = *rng.choice(&["active", "queued", "per-run", ""]);
        compare(
            &mut oracle,
            &row_case(Some(run_id), layout, record.clone(), readable, per_run),
        );
        compare(&mut oracle, &per_run_case(run_id, record, readable));
    }
}
