pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::pair_status;
use agiw_orchestrator_mcp::telemetry_pair;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use suite_oracle::{corpus, Oracle};

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn step(clock: f64, now: Option<f64>, refresh: bool, files: &str, status: &str) -> Value {
    Value::object(vec![
        ("clock", Value::Float(clock)),
        (
            "now",
            match now {
                Some(value) => Value::Float(value),
                None => Value::Null,
            },
        ),
        ("refresh", Value::Bool(refresh)),
        ("files", Value::string(files)),
        ("status", Value::string(status)),
    ])
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn script(steps: Vec<Value>) -> Value {
    Value::object(vec![("steps", Value::Array(steps))])
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn flag(value: &Value) -> bool {
    match value {
        Value::String(text) => text.as_str() == Some("raise"),
        _ => panic!("bad flag"),
    }
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn number(value: &Value) -> f64 {
    match value {
        Value::Float(item) => *item,
        _ => panic!("bad float"),
    }
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn execute(case: &Value) -> Value {
    let Value::Array(steps) = case.get("steps").expect("steps") else {
        panic!("steps");
    };
    let cache = telemetry_pair::PairCache::new();
    let calls = Rc::new(Cell::new(0_i64));
    let serial = Rc::new(Cell::new(None));
    let mut answers = Vec::with_capacity(steps.len());
    for item in steps {
        let clock = number(item.get("clock").expect("clock"));
        let now = match item.get("now").expect("now") {
            Value::Null => None,
            Value::Float(value) => Some(*value),
            _ => panic!("now"),
        };
        let Value::Bool(refresh) = *item.get("refresh").expect("refresh") else {
            panic!("refresh");
        };
        let files_raise = flag(item.get("files").expect("files"));
        let status_raise = flag(item.get("status").expect("status"));
        let calls_files = Rc::clone(&calls);
        let serial_files = Rc::clone(&serial);
        let read_files = move || {
            let count = calls_files.get() + 1;
            calls_files.set(count);
            if files_raise {
                serial_files.set(None);
                Err(pair_status::Error {
                    code: "RuntimeError",
                    message: "files".to_owned(),
                })
            } else {
                serial_files.set(Some(count));
                Ok(pair_status::Readings {
                    status: "ok",
                    files: BTreeMap::new(),
                })
            }
        };
        let serial_status = Rc::clone(&serial);
        let read_status = move |stamp: Option<f64>, readings: &pair_status::Readings| {
            if status_raise {
                Err(pair_status::Error {
                    code: "RuntimeError",
                    message: "status".to_owned(),
                })
            } else {
                Ok(Value::object(vec![
                    (
                        "now",
                        match stamp {
                            Some(value) => Value::Float(value),
                            None => Value::Null,
                        },
                    ),
                    ("state", Value::string(readings.status)),
                    (
                        "serial",
                        match serial_status.get() {
                            Some(value) => Value::integer(i128::from(value)),
                            None => Value::Null,
                        },
                    ),
                ]))
            }
        };
        let result =
            telemetry_pair::pair_snapshot(&cache, clock, now, refresh, &read_files, &read_status);
        answers.push(Value::Array(vec![
            result.unwrap_or(Value::Null),
            Value::integer(i128::from(calls.get())),
        ]));
    }
    Value::Array(answers)
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn compare(oracle: &mut Oracle, case: &Value) {
    let expected = oracle.ask(case);
    let actual = execute(case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT),
        "{}",
        json::dumps(case, json::DUMPS_COMPACT)
    );
}

#[test]
// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn pair_snapshot_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_pair.pyfragment"));
    let fixed = [
        script(vec![step(0.0, None, false, "ok", "ok")]),
        script(vec![step(1.0, Some(100.5), true, "ok", "ok")]),
        script(vec![step(1.0, None, true, "ok", "ok")]),
        script(vec![
            step(10.0, Some(1.0), true, "ok", "ok"),
            step(14.9, Some(2.0), true, "raise", "ok"),
        ]),
        script(vec![
            step(10.0, Some(1.0), true, "ok", "ok"),
            step(15.0, Some(2.5), true, "ok", "ok"),
        ]),
        script(vec![
            step(0.0, None, true, "raise", "ok"),
            step(1.0, Some(3.5), false, "ok", "ok"),
            step(5.0, Some(4.0), true, "ok", "ok"),
        ]),
        script(vec![step(0.0, Some(1.0), true, "ok", "raise")]),
        script(vec![
            step(0.0, Some(1.0), true, "ok", "ok"),
            step(1.0, None, false, "ok", "raise"),
        ]),
        script(vec![
            step(10.0, Some(1.0), true, "ok", "ok"),
            step(3.0, Some(9.0), true, "raise", "raise"),
        ]),
        script(vec![
            step(0.0, Some(1.0), true, "raise", "raise"),
            step(5.0, None, true, "ok", "ok"),
            step(9.0, Some(8.0), true, "ok", "ok"),
        ]),
    ];
    for case in &fixed {
        compare(&mut oracle, case);
    }
    let (mut rng, count) = corpus(64);
    let clocks = [0.0, 4.0, 4.9, 5.0, 5.1, 9.9, 10.0, 15.0, -1.0, 20.0];
    let nows = [None, Some(0.0), Some(1.5), Some(-3.0), Some(100.5)];
    let modes = ["ok", "raise"];
    for _ in 0..count {
        let width = 1 + rng.below(8);
        let mut steps = Vec::with_capacity(width);
        for _ in 0..width {
            steps.push(step(
                *rng.choice(&clocks),
                *rng.choice(&nows),
                rng.below(2) == 1,
                rng.choice(&modes),
                rng.choice(&modes),
            ));
        }
        compare(&mut oracle, &script(steps));
    }
}

#[test]
// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn older_refresh_does_not_overwrite_a_newer_one() {
    fn readings(status: &'static str) -> pair_status::Readings {
        pair_status::Readings {
            status,
            files: BTreeMap::new(),
        }
    }
    fn read_status(
        _: Option<f64>,
        loaded: &pair_status::Readings,
    ) -> Result<Value, pair_status::Error> {
        Ok(Value::string(loaded.status))
    }
    let cache = Rc::new(telemetry_pair::PairCache::new());
    let inner = Rc::clone(&cache);
    // The older refresh is still reading while a newer one starts and finishes.
    let older = move || {
        let newer = telemetry_pair::pair_snapshot(
            &inner,
            1.0,
            None,
            true,
            &|| Ok(readings("newer")),
            &read_status,
        );
        assert_eq!(newer, Some(Value::string("newer")));
        Ok(readings("older"))
    };
    let answer = telemetry_pair::pair_snapshot(&cache, 0.0, None, true, &older, &read_status);
    assert_eq!(answer, Some(Value::string("newer")));
}
