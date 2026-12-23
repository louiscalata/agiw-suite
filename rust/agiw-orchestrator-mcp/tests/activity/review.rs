use super::fixtures::{archive, backend, child, receipt};
use super::{
    activity, count, fixed_cases, json, noise, path_value, projection, readers, Oracle, Rng,
};
use agiw_orchestrator_mcp::eci_fast_check::values::text;
use json::Value::{self, Array, Bool, Float, Null};
use std::time::{Duration, UNIX_EPOCH};

const LEFT: &str = "@left@";
const RIGHT: &str = "@right@";

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
fn collisions(name: &str, mut check: impl FnMut(usize, &str, &str)) {
    let mut rng = Rng::new();
    let pairs = [
        (r"\uD800", r"\uFFFD"),
        (r"\ufffd", r"\udfff"),
        (r"\uDBFF", r"\uDC00"),
        (r"\ud83d\ude00", "😀"),
    ];
    for i in 0..fixed_cases(name) {
        let (left, right) = pairs[i % pairs.len()];
        check(i / pairs.len(), left, right);
    }
    for _ in 0..count() {
        let lone = format!(r"\u{:04x}", 0xd800 + rng.pick(2048));
        let other = if rng.pick(2) == 0 { "�" } else { r"\ufffd" };
        let case = rng.pick(fixed_cases(name) / pairs.len());
        if rng.pick(2) == 0 {
            check(case, &lone, other);
        } else {
            check(case, other, &lone);
        }
    }
}

// activity.py: def _read_archive(path)
fn escaped(value: &Value, left: &str, right: &str) -> String {
    let raw = json::dumps(value, json::DUMPS_COMPACT);
    assert!(raw.contains(LEFT) && raw.contains(RIGHT));
    raw.replace(LEFT, left).replace(RIGHT, right)
}

#[test]
// activity.py: def _project_archive(record, now)
fn surrogate_archive_evidence() {
    let mut oracle = Oracle::new();
    let path = oracle.home().join("archive.json");
    let name = "_project_archive";
    collisions(name, |case, left, right| {
        let mut row = archive("r", 0.0, &"d".repeat(64));
        if case == 5 {
            row.set("inputSha256", Value::string(LEFT));
            child(&mut row, "result").set("requestSha256", Value::string(RIGHT));
        } else {
            let backend = child(&mut row, "result.stages.backend");
            for (path, marker) in [
                ("stages.draft.result.receipts.0", LEFT),
                ("roleEvidence.author", RIGHT),
            ] {
                let row = child(backend, path);
                let field = if matches!(case, 2 | 3) {
                    "usage"
                } else {
                    "lifecycle"
                };
                let target = child(row, field);
                match case {
                    0 => target.set("settled", Value::string(marker)),
                    1 | 2 => target.set("extra", Array(vec![Value::object(vec![(marker, Null)])])),
                    3 => target.set("extra", Array(vec![Value::string(marker)])),
                    _ => target.set(marker, Bool(true)),
                }
            }
        }
        readers::write(&path, escaped(&row, left, right).as_bytes(), 0);
        let result = activity::read_archive(&path).and_then(|v| projection(name, &[v, Float(0.0)]));
        oracle.check(name, vec![path_value(&path)], result);
    });
}

#[test]
// activity.py: def _project_monitor_receipt(receipt, now)
fn surrogate_receipt_bindings() {
    let mut oracle = Oracle::new();
    let path = oracle.home().join("receipt.json");
    let name = "_project_monitor_receipt";
    collisions(name, |case, left, right| {
        let mut row = receipt("r", 0.0, LEFT);
        let target = match case % 4 {
            0 => &mut row,
            1 => child(&mut row, "calls.0"),
            2 if case == 2 => child(&mut row, "calls.1.bindings"),
            2 => child(&mut row, "calls.1"),
            _ => child(&mut row, "calls.2"),
        };
        let binding = Value::object(vec![("routerRequestSha256", Value::string(RIGHT))]);
        if case < 4 {
            target.set("routerRequestSha256", Value::string(RIGHT));
        } else {
            target.set("binding", binding);
        }
        readers::write(&path, escaped(&row, left, right).as_bytes(), 0);
        let result = activity::read_archive(&path).and_then(|v| projection(name, &[v, Float(0.0)]));
        oracle.check(name, vec![path_value(&path)], result);
    });
}

#[test]
// activity.py: def _binding_conflict(value, run_id, digest)
fn surrogate_binding_conflicts() {
    let mut oracle = Oracle::new();
    let name = "_binding_conflict";
    collisions(name, |case, left, right| {
        let digest = Value::string("d".repeat(64));
        let (key, value, run, hash) = match case {
            0 => ("parentRunId", Value::string(LEFT), RIGHT, digest),
            1 => (
                "attemptId",
                Value::string(format!("{LEFT}:{}", text(&digest))),
                RIGHT,
                digest,
            ),
            2 => (
                "routerRequestSha256",
                Value::string(LEFT),
                "r",
                Value::string(RIGHT),
            ),
            _ => {
                let nested = |key| Array(vec![Value::object(vec![(key, Bool(true))])]);
                ("routerRequestSha256", nested(LEFT), "r", nested(RIGHT))
            }
        };
        let row = Value::object(vec![("bindings", Value::object(vec![(key, value)]))]);
        let raw = escaped(&Array(vec![row, Value::string(run), hash]), left, right);
        let json::Parsed::Value(Array(args)) = &json::loads(&raw, json::LOADS) else {
            unreachable!()
        };
        let conflict = activity::binding_conflict(&args[0], args[1].as_pystr().unwrap(), &args[2]);
        oracle.check_raw(name, &raw, Ok(Bool(conflict)));
    });
}

#[test]
// activity.py: def _completion_owner_bound(record, result, run_id, status)
fn surrogate_role_and_owner_identity() {
    let mut oracle = Oracle::new();
    for name in [
        "_role_identity_only",
        "_verified_stage_call",
        "_completion_owner_bound",
    ] {
        collisions(name, |case, left, right| {
            let run = format!("r{LEFT}{case}");
            let parent = Value::string(format!("r{RIGHT}{case}"));
            let args = if name == "_completion_owner_bound" {
                let mut record = archive("r", 0.0, &"a".repeat(64));
                let result = child(&mut record, "result");
                result.set("runId", Value::string(run));
                let result = result.clone();
                vec![record, result, parent, Value::string("RESPONSE_VALIDATED")]
            } else {
                let mut args = if case % 2 == 0 {
                    vec![backend(&run), Value::string("author"), parent]
                } else {
                    let mut data = backend("r");
                    let roles = child(&mut data, "roleEvidence");
                    let reviewer = child(roles, "reviewer").clone();
                    roles.set(LEFT, reviewer);
                    vec![data, Value::string(RIGHT), Value::string("r")]
                };
                if name == "_verified_stage_call" {
                    args.push(Value::string("c".repeat(64)));
                }
                args
            };
            let raw = escaped(&Array(args), left, right);
            let json::Parsed::Value(Array(args)) = &json::loads(&raw, json::LOADS) else {
                unreachable!()
            };
            oracle.check_raw(name, &raw, projection(name, args));
        });
    }
}

// activity.py: def _project_archive(record, now)
fn malformed(i: usize, rng: &mut Rng) -> Value {
    match i {
        0 => Null,
        1 => Array(vec![]),
        2 => Bool(false),
        3 => Value::integer(0),
        4 => Float(0.5),
        5 => Value::string(""),
        _ => match noise(rng) {
            Value::Object(_) => Array(vec![noise(rng)]),
            v => v,
        },
    }
}

#[test]
// activity.py: def _project_archive(record, now)
fn non_object_projections() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    for name in [
        "_project_monitor_receipt",
        "_project_archive",
        "_completion_owner_bound",
        "_role_identity_only",
        "_verified_stage_call",
    ] {
        for i in 0..fixed_cases(name) + count() {
            let value = malformed(i, &mut rng);
            let role = Value::string("author");
            let run = Value::string("r");
            let args = match name {
                "_completion_owner_bound" => {
                    let (record, result) = match i % 3 {
                        0 => (value, Value::object(vec![])),
                        1 => (archive("r", 0.0, &"d".repeat(64)), value),
                        _ => (Value::object(vec![]), value),
                    };
                    vec![record, result, run, Value::string("RESPONSE_VALIDATED")]
                }
                "_role_identity_only" => vec![value, role, run],
                "_verified_stage_call" => vec![value, role, run, Null],
                _ => vec![value, Float(0.0)],
            };
            let result = projection(name, &args);
            oracle.check(name, args, result);
        }
    }
}

#[test]
// activity.py: def _bounded_history(runs, room)
fn malformed_history_rows() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    for i in 0..16 + count() {
        let row = malformed(i, &mut rng);
        let mut rows = vec![row.clone()];
        if i % 4 == 2 {
            rows.insert(0, Value::object(vec![("source", Array(vec![]))]));
        }
        let room = (i % 4 == 1) as isize;
        let result = activity::bounded_history(rows.clone(), room)
            .map(|(kept, dropped)| Array(vec![Array(kept), Array(dropped)]));
        oracle.check(
            "_bounded_history",
            vec![Array(rows), Value::integer(room as i128)],
            result,
        );
        let flag = activity::flagged(&row);
        oracle.check("_flagged", vec![row], flag.map(Bool));
    }
}

#[test]
// activity.py: def _run_evidence(row, digest)
fn malformed_call_usage() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    for i in 0..16 + count() {
        let digest = if i % 4 == 2 {
            Null
        } else {
            Value::string("d".repeat(64))
        };
        let mut call = Value::object(vec![]);
        if i % 4 != 3 {
            call.set("usage", malformed(i, &mut rng));
        }
        let row = Value::object(vec![
            ("runId", Value::string("r")),
            ("calls", Array(vec![call])),
        ]);
        let result = activity::run_evidence(row.clone(), &digest);
        oracle.check("_run_evidence", vec![row, digest], result);
    }
}

#[test]
// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn default_clock_before_epoch() {
    let mut oracle = Oracle::new();
    let mut rng = Rng::new();
    for i in 0..16 + count() {
        let nanos = match i {
            0 => -1_000_000_000,
            1 => -62_500_000,
            2 => 0,
            3 => 62_500_000,
            4 => -1_140_000_000,
            5 => -1,
            6 => -999_999_999,
            7 => -1_000_000_001,
            8..=15 => -(rng.pick(100_000_000) as i64) * 62_500_000,
            _ => -(rng.pick(1_000_000_000_000) as i64),
        };
        let sample = nanos as f64 / 1_000_000_000.0;
        let clock = || {
            let offset = Duration::from_nanos(nanos.unsigned_abs());
            if nanos < 0 {
                UNIX_EPOCH - offset
            } else {
                UNIX_EPOCH + offset
            }
        };
        let value = activity::collect_activity_with_clock(oracle.home(), None, &Null, &Null, clock);
        oracle.check(
            "collect_activity",
            vec![Null, Null, Float(sample), Null],
            Ok(value),
        );
    }
}

#[test]
// activity.py: def _live_rows(now)
fn surrogate_observation_identity() {
    let mut oracle = Oracle::new();
    let name = "_live_rows";
    collisions(name, |case, left, right| {
        let root = oracle.home().join(if case == 0 { LEFT } else { "router" });
        let observed = if case == 0 {
            oracle.home().join(RIGHT)
        } else {
            root.clone()
        };
        let row = |marker, index| {
            Value::object(vec![
                ("runId", Value::string(if case == 1 { marker } else { "r" })),
                (
                    "layout",
                    Value::string(if case >= 2 { marker } else { "note" }),
                ),
                ("index", Value::integer(index)),
            ])
        };
        let observation = Value::object(vec![
            ("root", path_value(&observed)),
            ("observedAt", Float(0.0)),
            ("rows", Array(vec![row(LEFT, 0), row(RIGHT, 1)])),
        ]);
        let raw = escaped(
            &Array(vec![Float(0.0), path_value(&root), observation]),
            left,
            right,
        );
        let json::Parsed::Value(Array(args)) = &json::loads(&raw, json::LOADS) else {
            unreachable!()
        };
        let live =
            activity::live_rows_text(args[1].as_pystr().unwrap(), &args[2], 0.0).map(|rows| {
                Array(
                    rows.into_iter()
                        .map(|entry| Array(vec![entry.run_id, entry.layout, entry.row]))
                        .collect(),
                )
            });
        oracle.compare(name, &raw, live, true);
    });
}

#[test]
// activity.py: def _bounded_history(runs, room)
fn surrogate_history_source_identity() {
    let mut oracle = Oracle::new();
    let name = "_bounded_history";
    collisions(name, |case, left, right| {
        let row = |index, source| {
            Value::object(vec![
                ("index", Value::integer(index)),
                ("source", Value::string(source)),
            ])
        };
        let mut rows = vec![
            row(0, "first"),
            row(1, LEFT),
            row(2, "first"),
            row(3, "first"),
            row(4, "first"),
            row(5, "first"),
            row(6, RIGHT),
        ];
        rows.swap(2 + case, 5);
        let raw = escaped(&Array(vec![Array(rows), Value::integer(6)]), left, right);
        let json::Parsed::Value(Array(args)) = &mut json::loads(&raw, json::LOADS) else {
            unreachable!()
        };
        let Array(rows) = &mut args.remove(0) else {
            unreachable!()
        };
        let result = activity::bounded_history(std::mem::take(rows), 6)
            .map(|(kept, dropped)| Array(vec![Array(kept), Array(dropped)]));
        oracle.compare(name, &raw, result, true);
    });
}
