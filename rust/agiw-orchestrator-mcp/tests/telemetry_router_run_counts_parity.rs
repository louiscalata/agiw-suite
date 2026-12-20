pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::telemetry_router_run_counts::router_projection;
use suite_oracle::{corpus, Oracle, XorShift64Star};

const NOW: f64 = 1_700_000_000.0;
const ALL: u32 = (1 << 22) - 1;
const COMPLETE_TRUE: u32 = 1 << 0;
const COMPLETE_FALSE: u32 = 1 << 1;
const OVERFLOW_ACTIVE: u32 = 1 << 2;
const OVERFLOW_QUEUED: u32 = 1 << 3;
const TRUNC_NON_BOOL: u32 = 1 << 4;
const SECONDS_NULL: u32 = 1 << 5;
const SECONDS_ZERO: u32 = 1 << 6;
const SECONDS_TENTH: u32 = 1 << 7;
const UNRESOLVED: u32 = 1 << 8;
const RUNNING: u32 = 1 << 9;
const EVIDENCE_LOCK: u32 = 1 << 10;
const EVIDENCE_PID: u32 = 1 << 11;
const EVIDENCE_NOTE: u32 = 1 << 12;
const EVIDENCE_RECORDED: u32 = 1 << 13;
const LOCK_TRUE: u32 = 1 << 14;
const LOCK_FALSE: u32 = 1 << 15;
const LOCK_NULL: u32 = 1 << 16;
const RAISED_KEY: u32 = 1 << 17;
const RAISED_TYPE: u32 = 1 << 18;
const RAISED_ATTR: u32 = 1 << 19;
const COLLISIONS_STRING: u32 = 1 << 20;
const COLLISIONS_DICT: u32 = 1 << 21;

const STATES: &[&str] = &[
    "waiting",
    "admitting",
    "running",
    "changing",
    "unreadable",
    "unverified",
    "archived-uncleared",
    "done",
];
const DROP_KEYS: &[&str] = &[
    "runId",
    "state",
    "stage",
    "host",
    "client",
    "live",
    "layout",
    "pid",
    "recoveryRequired",
    "collision",
    "note",
];
const OBS_KEYS: &[&str] = &[
    "rows",
    "error",
    "truncated",
    "lanes",
    "admission",
    "install",
];

struct Seen(u32);

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn mark(seen: &mut Seen, bit: u32) {
    seen.0 |= bit;
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn row(state: &str, live: Value, id: usize) -> Value {
    Value::object(vec![
        ("runId", Value::string(format!("r{id}"))),
        ("state", Value::string(state)),
        ("stage", Value::string("build")),
        ("host", Value::string("host")),
        ("client", Value::string("client")),
        ("live", live),
        ("layout", Value::string("legacy")),
        ("pid", Null),
        ("recoveryRequired", Bool(false)),
        ("lockHeld", Bool(false)),
        ("collision", Bool(false)),
        ("note", Value::object(vec![])),
    ])
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn without(value: &Value, key: &str) -> Value {
    match value {
        Object(pairs) => Object(pairs.iter().filter(|(k, _)| k != key).cloned().collect()),
        other => other.clone(),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn observation(rows: Vec<Value>, error: Value, truncated: Value) -> Value {
    Value::object(vec![
        ("rows", Array(rows)),
        ("error", error),
        ("truncated", truncated),
        ("lanes", Value::object(vec![("free", Value::integer(2))])),
        ("admission", Value::object(vec![("open", Bool(true))])),
        ("install", Array(vec![Value::string("wheel")])),
    ])
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn queued_row(row: &Value) -> bool {
    row.get("live").is_some_and(Value::truthy)
        && matches!(
            row.get("state").and_then(Value::as_str),
            Some("waiting" | "admitting")
        )
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn tenths(value: f64) -> bool {
    value > 0.0
        && ((value * 10.0).round() - value * 10.0).abs() < 1e-6
        && (value * 10.0).round() % 10.0 != 0.0
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn in_window(value: &Value, now: f64) -> bool {
    let Float(time) = value else {
        return false;
    };
    time.is_finite() && (-2.0..=300.0).contains(&(now - time))
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn note_evidence(seen: &mut Seen, row: &Value, now: f64) {
    let live = row.get("live").is_some_and(Value::truthy);
    let lock = row.get("lockBound") == Some(&Bool(true));
    let pid = row.get("pid").is_some_and(|pid| *pid != Null);
    let note = row.get("layout").and_then(Value::as_str) == Some("note")
        && row.get("lockHeld") == Some(&Bool(true));
    if live && lock && !pid && !note {
        mark(seen, EVIDENCE_LOCK);
    }
    if live && pid && !lock && !note {
        mark(seen, EVIDENCE_PID);
    }
    if live && note && !lock && !pid {
        mark(seen, EVIDENCE_NOTE);
    }
    if !live && in_window(row.get("recordedUnix").unwrap_or(&Null), now) {
        mark(seen, EVIDENCE_RECORDED);
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn absorb(seen: &mut Seen, observation: &Value, answer: &Value, now: f64) {
    if let Some(raised) = answer.get("raised").and_then(Value::as_str) {
        match raised {
            "KeyError" => mark(seen, RAISED_KEY),
            "TypeError" => mark(seen, RAISED_TYPE),
            "AttributeError" => mark(seen, RAISED_ATTR),
            _ => {}
        }
        return;
    }
    let ok = answer.get("ok").expect("oracle answer");
    match ok.get("runCountsComplete") {
        Some(&Bool(true)) => mark(seen, COMPLETE_TRUE),
        Some(&Bool(false)) => mark(seen, COMPLETE_FALSE),
        _ => {}
    }
    if !matches!(ok.get("runsTruncated"), Some(Bool(_))) {
        mark(seen, TRUNC_NON_BOOL);
    }
    if observation.get("truncated") == Some(&Bool(false))
        && ok.get("runsTruncated") == Some(&Bool(true))
    {
        if let Some(Array(rows)) = observation.get("rows") {
            let queued = rows.iter().filter(|row| queued_row(row)).count();
            if rows.len() - queued > 8 {
                mark(seen, OVERFLOW_ACTIVE);
            }
            if queued > 8 {
                mark(seen, OVERFLOW_QUEUED);
            }
        }
    }
    if let Some(counts) = ok.get("runCounts") {
        if let Some(Value::Integer(n)) = counts.get("running") {
            if n != "0" {
                mark(seen, RUNNING);
            }
        }
        if let Some(Value::Integer(n)) = counts.get("unresolved") {
            if n != "0" {
                mark(seen, UNRESOLVED);
            }
        }
    }
    if let Some(Array(rows)) = ok.get("activeRuns") {
        for row in rows {
            match row.get("lockHeld") {
                Some(&Bool(true)) => mark(seen, LOCK_TRUE),
                Some(&Bool(false)) => mark(seen, LOCK_FALSE),
                Some(&Null) => mark(seen, LOCK_NULL),
                _ => {}
            }
        }
    }
    if let Some(Array(rows)) = ok.get("queuedRuns") {
        for row in rows {
            match row.get("secondsLeft") {
                Some(&Null) => mark(seen, SECONDS_NULL),
                Some(&Float(0.0)) => mark(seen, SECONDS_ZERO),
                Some(&Float(v)) if tenths(v) => mark(seen, SECONDS_TENTH),
                _ => {}
            }
        }
    }
    if ok.get("runCountsComplete") == Some(&Bool(true)) {
        if let Some(Array(rows)) = observation.get("rows") {
            for row in rows {
                note_evidence(seen, row, now);
            }
        }
    }
    match observation.get("collisions") {
        Some(Value::String(_)) => {
            if let Some(Array(items)) = ok.get("runIdCollisions") {
                if !items.is_empty() {
                    mark(seen, COLLISIONS_STRING);
                }
            }
        }
        Some(Object(_)) => {
            if let Some(Array(items)) = ok.get("runIdCollisions") {
                if !items.is_empty() {
                    mark(seen, COLLISIONS_DICT);
                }
            }
        }
        _ => {}
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn ask(oracle: &mut Oracle, seen: &mut Seen, observation: &Value, namespace_initialized: bool) {
    let case = Value::object(vec![
        ("observation", observation.clone()),
        ("now", Float(NOW)),
        ("namespace_initialized", Bool(namespace_initialized)),
    ]);
    let answer = oracle.ask(&case);
    let rust = router_projection(observation, NOW, namespace_initialized);
    if let Some(expected) = answer.get("ok") {
        let value = rust.expect("rust error where python returned a projection");
        assert_eq!(
            json::dumps(&value, json::DUMPS_COMPACT),
            json::dumps(expected, json::DUMPS_COMPACT)
        );
    } else {
        let raised = answer
            .get("raised")
            .and_then(Value::as_str)
            .expect("oracle answer");
        let err = rust.expect_err("rust ok where python raised");
        assert_eq!(err.code.to_ascii_uppercase(), raised.to_ascii_uppercase());
    }
    absorb(seen, observation, &answer, NOW);
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn with_evidence(state: &str, live: Value, id: usize) -> Value {
    let mut item = row(state, live, id);
    item.set("lockBound", Bool(true));
    item
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fixed_cases(oracle: &mut Oracle, seen: &mut Seen) {
    ask(
        oracle,
        seen,
        &observation(vec![], Bool(false), Bool(false)),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 1)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    let mut by_pid = row("running", Bool(true), 2);
    by_pid.set("pid", Value::integer(0));
    by_pid.set("lockBound", Bool(false));
    by_pid.set("collision", Bool(true));
    by_pid.set("recoveryRequired", Bool(true));
    ask(
        oracle,
        seen,
        &observation(vec![by_pid], Bool(false), Bool(false)),
        true,
    );
    let mut by_note = row("running", Bool(true), 3);
    by_note.set("layout", Value::string("note"));
    by_note.set("lockHeld", Bool(true));
    by_note.set("lockBound", Bool(false));
    ask(
        oracle,
        seen,
        &observation(vec![by_note], Null, Bool(false)),
        true,
    );
    let mut by_time = row("done", Bool(false), 4);
    by_time.set("recordedUnix", Float(NOW - 100.0));
    by_time.set("client", Null);
    by_time.set("host", Null);
    by_time.set("stage", Null);
    ask(
        oracle,
        seen,
        &observation(vec![by_time], Value::string(""), Bool(false)),
        true,
    );
    for recorded in [NOW - 300.0, NOW + 2.0] {
        let mut item = row("done", Bool(false), 5);
        item.set("recordedUnix", Float(recorded));
        ask(
            oracle,
            seen,
            &observation(vec![item], Bool(false), Bool(false)),
            true,
        );
    }
    for recorded in [Float(NOW - 300.5), Float(NOW + 2.5), Bool(false), Null] {
        let mut item = row("done", Bool(false), 6);
        item.set("recordedUnix", recorded);
        ask(
            oracle,
            seen,
            &observation(vec![item], Bool(false), Bool(false)),
            true,
        );
    }
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("unreadable", Bool(true), 7)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![row("unverified", Bool(false), 8)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![row("changing", Bool(false), 9)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("changing", Bool(true), 10)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("archived-uncleared", Bool(true), 11)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 12)],
            Bool(false),
            Bool(false),
        ),
        false,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 13)],
            Value::string("x"),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Value::integer(1), 14)],
            Bool(false),
            Bool(true),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 15)],
            Bool(false),
            Value::string("yes"),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 16)],
            Bool(false),
            Value::integer(1),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![with_evidence("running", Bool(true), 17)],
            Bool(false),
            Value::integer(0),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![row("waiting", Value::integer(0), 18)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    ask(
        oracle,
        seen,
        &observation(
            vec![row("waiting", Value::string(""), 19)],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    let active = (0..9)
        .map(|id| row("running", Bool(false), 100 + id))
        .collect();
    ask(
        oracle,
        seen,
        &observation(active, Bool(false), Bool(false)),
        true,
    );
    let queued = (0..9)
        .map(|id| {
            let state = if id % 2 == 0 { "waiting" } else { "admitting" };
            row(state, Bool(true), 200 + id)
        })
        .collect();
    ask(
        oracle,
        seen,
        &observation(queued, Bool(false), Bool(false)),
        true,
    );
    let fitted = (0..8)
        .map(|id| with_evidence("admitting", Bool(true), 300 + id))
        .collect();
    ask(
        oracle,
        seen,
        &observation(fitted, Bool(false), Bool(false)),
        true,
    );
    let mut seconds = Vec::new();
    let mut null_until = row("waiting", Bool(true), 30);
    null_until.set(
        "note",
        Value::object(vec![
            ("resource", Value::string("gpu")),
            ("step", Value::integer(2)),
            ("sinceUnix", Float(NOW - 3.0)),
            ("untilUnix", Null),
        ]),
    );
    seconds.push(null_until);
    let mut zero_until = row("admitting", Bool(true), 31);
    zero_until.set(
        "note",
        Value::object(vec![("untilUnix", Float(NOW - 10.0))]),
    );
    seconds.push(zero_until);
    let mut tenth_until = row("waiting", Bool(true), 32);
    tenth_until.set(
        "note",
        Value::object(vec![
            ("resource", Value::string("cpu")),
            ("step", Value::string("fetch")),
            ("sinceUnix", Value::integer((NOW - 8.0) as i64 as i128)),
            ("untilUnix", Float(NOW + 1.5)),
        ]),
    );
    seconds.push(tenth_until);
    let mut int_until = row("waiting", Bool(true), 33);
    int_until.set(
        "note",
        Value::object(vec![(
            "untilUnix",
            Value::integer((NOW + 4.0) as i64 as i128),
        )]),
    );
    seconds.push(int_until);
    let mut bool_until = row("admitting", Bool(true), 34);
    bool_until.set("note", Value::object(vec![("untilUnix", Bool(true))]));
    seconds.push(bool_until);
    let mut empty_note = row("waiting", Bool(true), 35);
    empty_note.set("note", Null);
    seconds.push(empty_note);
    ask(
        oracle,
        seen,
        &observation(seconds, Bool(false), Bool(false)),
        true,
    );
    let mut held_true = row("done", Bool(false), 40);
    held_true.set("lockHeld", Bool(true));
    held_true.set("recordedUnix", Float(NOW - 1.0));
    let mut held_false = with_evidence("running", Bool(true), 41);
    held_false.set("lockHeld", Bool(true));
    let mut held_null = row("done", Bool(false), 42);
    held_null.set("lockHeld", Null);
    held_null.set("recordedUnix", Float(NOW + 2.0));
    held_null.set("collision", Bool(false));
    ask(
        oracle,
        seen,
        &observation(
            vec![held_true, held_false, held_null],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    let mut from_string = observation(
        vec![with_evidence("running", Bool(true), 50)],
        Bool(false),
        Bool(false),
    );
    from_string.set("collisions", Value::string("ab"));
    ask(oracle, seen, &from_string, true);
    let mut from_dict = observation(
        vec![with_evidence("running", Bool(true), 51)],
        Bool(false),
        Bool(false),
    );
    from_dict.set("collisions", Value::object(vec![("k", Value::integer(1))]));
    ask(oracle, seen, &from_dict, true);
    let mut empty_collisions = observation(vec![], Bool(false), Bool(false));
    empty_collisions.set("collisions", Array(vec![]));
    ask(oracle, seen, &empty_collisions, true);
    let mut bad_collisions = observation(
        vec![with_evidence("running", Bool(true), 52)],
        Bool(false),
        Bool(false),
    );
    bad_collisions.set("collisions", Value::integer(5));
    ask(oracle, seen, &bad_collisions, true);
    let mut bad_note = row("waiting", Bool(true), 60);
    bad_note.set("note", Value::string("x"));
    ask(
        oracle,
        seen,
        &observation(vec![bad_note], Bool(false), Bool(false)),
        true,
    );
    let mut bad_list = row("admitting", Bool(true), 61);
    bad_list.set("note", Array(vec![Value::integer(1)]));
    ask(
        oracle,
        seen,
        &observation(vec![bad_list], Bool(false), Bool(false)),
        true,
    );
    let mut bad_until = row("waiting", Bool(true), 62);
    bad_until.set(
        "note",
        Value::object(vec![("untilUnix", Value::string("soon"))]),
    );
    ask(
        oracle,
        seen,
        &observation(vec![bad_until], Bool(false), Bool(false)),
        true,
    );
    let valid = observation(
        vec![with_evidence("running", Bool(true), 70)],
        Bool(false),
        Bool(false),
    );
    for key in OBS_KEYS {
        ask(oracle, seen, &without(&valid, key), true);
    }
    let active_row = row("running", Bool(false), 80);
    for key in [
        "runId",
        "state",
        "stage",
        "host",
        "client",
        "live",
        "layout",
        "pid",
        "recoveryRequired",
        "lockHeld",
        "collision",
    ] {
        ask(
            oracle,
            seen,
            &observation(vec![without(&active_row, key)], Bool(false), Bool(false)),
            true,
        );
    }
    ask(
        oracle,
        seen,
        &observation(
            vec![without(&row("waiting", Bool(true), 81), "note")],
            Bool(false),
            Bool(false),
        ),
        true,
    );
    for rows in [
        Value::integer(5),
        Value::string("ab"),
        Value::object(vec![("k", Value::integer(1))]),
        Null,
    ] {
        let mut broken = valid.clone();
        broken.set("rows", rows);
        ask(oracle, seen, &broken, true);
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_live(rng: &mut XorShift64Star) -> Value {
    match rng.below(5) {
        0 => Bool(true),
        1 => Bool(false),
        2 => Value::integer(1),
        3 => Value::integer(0),
        _ => Value::string(""),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_until(rng: &mut XorShift64Star) -> Value {
    match rng.below(10) {
        0 => Null,
        1 => Value::integer(NOW as i64 as i128),
        2 => Float(NOW - 300.0),
        3 => Float(NOW + 1.5),
        4 => Float(NOW + 1.0e12),
        5 => Bool(true),
        6 => Bool(false),
        7 => Float(NOW + 2.5),
        8 => Value::string("soon"),
        _ => Float(NOW - 0.25),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_note(rng: &mut XorShift64Star) -> Value {
    match rng.below(8) {
        0 => Null,
        1 => Value::string("note"),
        2 => Array(vec![Value::integer(1)]),
        3 => Value::object(vec![]),
        _ => Value::object(vec![
            ("resource", Value::string(["cpu", "gpu"][rng.below(2)])),
            ("step", Value::integer(rng.below(4) as i128)),
            ("sinceUnix", Float(NOW - 4.0)),
            ("untilUnix", fuzz_until(rng)),
        ]),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_row(rng: &mut XorShift64Star, id: usize) -> Value {
    let mut item = row(STATES[rng.below(STATES.len())], fuzz_live(rng), id);
    item.set("note", fuzz_note(rng));
    item.set(
        "client",
        if rng.below(4) == 0 {
            Null
        } else {
            Value::string(["c", "client"][rng.below(2)])
        },
    );
    item.set(
        "host",
        if rng.below(4) == 0 {
            Null
        } else {
            Value::string("h")
        },
    );
    item.set(
        "stage",
        if rng.below(4) == 0 {
            Null
        } else {
            Value::string("stage")
        },
    );
    item.set(
        "pid",
        if rng.below(2) == 0 {
            Null
        } else {
            Value::integer(rng.below(20) as i128)
        },
    );
    item.set(
        "lockHeld",
        match rng.below(3) {
            0 => Bool(true),
            1 => Bool(false),
            _ => Null,
        },
    );
    item.set("recoveryRequired", Bool(rng.below(2) == 0));
    item.set("collision", Bool(rng.below(2) == 0));
    match rng.below(3) {
        0 => item.set("layout", Value::string("note")),
        1 => item.set("layout", Value::string("legacy")),
        _ => {}
    }
    if rng.below(3) == 0 {
        item = without(&item, "layout");
    }
    if rng.below(2) == 0 {
        item.set("lockBound", Bool(rng.below(2) == 0));
    }
    match rng.below(8) {
        0 => {}
        1 => item.set("recordedUnix", Null),
        2 => item.set("recordedUnix", Bool(rng.below(2) == 0)),
        3 => item.set("recordedUnix", Value::integer((NOW - 100.0) as i64 as i128)),
        4 => item.set("recordedUnix", Float(NOW - 300.0)),
        5 => item.set("recordedUnix", Float(NOW - 300.5)),
        6 => item.set("recordedUnix", Float(NOW + 2.0)),
        _ => item.set("recordedUnix", Float(NOW + 2.5)),
    }
    if rng.below(12) == 0 {
        item = without(&item, DROP_KEYS[rng.below(DROP_KEYS.len())]);
    }
    item
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_truncated(rng: &mut XorShift64Star) -> Value {
    match rng.below(5) {
        0 => Bool(false),
        1 => Bool(true),
        2 => Value::integer(0),
        3 => Value::integer(1),
        _ => Value::string("yes"),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_error(rng: &mut XorShift64Star) -> Value {
    match rng.below(4) {
        0 => Bool(false),
        1 => Null,
        2 => Value::string(""),
        _ => Value::string("x"),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_collisions(rng: &mut XorShift64Star) -> Value {
    match rng.below(6) {
        0 => Null,
        1 => Array(vec![]),
        2 => Array(vec![Value::string("ab")]),
        3 => Value::string("ab"),
        4 => Value::object(vec![("k", Value::integer(1))]),
        _ => Value::integer(5),
    }
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn fuzz_observation(rng: &mut XorShift64Star, n: usize) -> Value {
    let rows = (0..rng.below(21))
        .map(|id| fuzz_row(rng, n * 100 + id))
        .collect();
    let mut obs = Value::object(vec![
        (
            "rows",
            if rng.below(10) == 0 {
                match rng.below(3) {
                    0 => Value::integer(5),
                    1 => Value::string("ab"),
                    _ => Value::object(vec![("k", Value::integer(1))]),
                }
            } else {
                Array(rows)
            },
        ),
        ("error", fuzz_error(rng)),
        ("truncated", fuzz_truncated(rng)),
        (
            "lanes",
            Value::object(vec![("n", Value::integer(rng.below(3) as i128))]),
        ),
        (
            "admission",
            Value::object(vec![("open", Bool(rng.below(2) == 0))]),
        ),
        ("install", Array(vec![Value::string("pkg")])),
    ]);
    if rng.below(8) == 0 {
        obs = without(&obs, OBS_KEYS[rng.below(OBS_KEYS.len())]);
    }
    if rng.below(5) != 0 {
        obs.set("collisions", fuzz_collisions(rng));
    }
    obs
}

// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn assert_seen(seen: &Seen) {
    let mask = seen.0;
    assert!(mask == ALL, "coverage {mask:#x}");
}

#[test]
// telemetry.py: def _router_projection(observation: dict[str, Any], now: float) -> dict[str, Any]
fn router_projection_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_run_counts.pyfragment"));
    let mut seen = Seen(0);
    fixed_cases(&mut oracle, &mut seen);
    let (mut rng, count) = corpus(64);
    for n in 0..count {
        let observation = fuzz_observation(&mut rng, n);
        ask(&mut oracle, &mut seen, &observation, rng.below(2) == 0);
    }
    assert_seen(&seen);
}
