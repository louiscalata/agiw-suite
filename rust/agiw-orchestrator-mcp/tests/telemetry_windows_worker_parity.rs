pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_windows_probe::{ProbeObserved, ProbeSignal};
use agiw_orchestrator_mcp::telemetry_windows_worker::{
    windows_worker_poll, windows_worker_projection, windows_worker_refresh,
    windows_worker_start_failed, RefreshOutcome,
};
use suite_oracle::{corpus, Oracle, XorShift64Star};

struct Seen {
    source_error: bool,
    source_recorded: bool,
    source_unavailable: bool,
    advertised: bool,
    unknown: bool,
    degraded: bool,
    stopped: bool,
    started_true: bool,
    started_false: bool,
    plural: bool,
    singular: bool,
    lanes_error: bool,
    gpus: bool,
    age_zero_advertised: bool,
}

struct RefreshCall {
    cache: Value,
    outcome: Value,
    rust_outcome: RefreshOutcome,
    monotonic: f64,
    wall: f64,
}

struct WorkerCase {
    cache: Value,
    cancel: bool,
    hold: bool,
    monotonic: f64,
    now: f64,
    fail: bool,
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn encode_cache(cache: &Value) -> Value {
    let Value::Object(pairs) = cache else {
        return cache.clone();
    };
    let mut out = Value::Object(Vec::new());
    for (key, value) in pairs {
        if key == "checkedMonotonic" {
            if let Value::Float(number) = value {
                if number.is_infinite() && number.is_sign_negative() {
                    out.set(key.clone(), Value::string("-inf"));
                    continue;
                }
            }
        }
        out.set(key.clone(), encode_cache(value));
    }
    out
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn same(left: &Value, right: &Value) {
    assert_eq!(
        json::dumps(left, json::DUMPS_COMPACT),
        json::dumps(right, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn compare_refresh(oracle: &mut Oracle, call: RefreshCall) {
    let payload = Value::object(vec![
        ("op", Value::string("refresh")),
        ("cache", encode_cache(&call.cache)),
        ("outcome", call.outcome),
        ("monotonic", Value::Float(call.monotonic)),
        ("wall", Value::Float(call.wall)),
    ]);
    let answer = oracle.ask(&payload);
    let mut cache = call.cache;
    windows_worker_refresh(&mut cache, call.rust_outcome, call.monotonic, call.wall);
    same(&encode_cache(&cache), &answer);
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn compare_worker(oracle: &mut Oracle, case: WorkerCase, seen: &mut Seen) {
    let payload = Value::object(vec![
        ("op", Value::string("worker")),
        ("cache", encode_cache(&case.cache)),
        ("cancel", Value::Bool(case.cancel)),
        ("hold", Value::Bool(case.hold)),
        ("monotonic", Value::Float(case.monotonic)),
        ("now", Value::Float(case.now)),
        (
            "start",
            Value::string(if case.fail { "fail" } else { "ok" }),
        ),
    ]);
    let answer = oracle.ask(&payload);
    let mut cache = case.cache;
    let poll = windows_worker_poll(&mut cache, case.cancel, case.hold, case.monotonic);
    if poll.start_probe && case.fail {
        windows_worker_start_failed(&mut cache);
    }
    let (worker, source) = windows_worker_projection(&cache, case.hold, case.now);
    let rust = Value::object(vec![
        ("worker", worker),
        ("source", source),
        ("cache", encode_cache(&cache)),
        ("started", Value::Bool(poll.start_probe)),
    ]);
    same(&rust, &answer);
    note(seen, &answer);
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn note(seen: &mut Seen, answer: &Value) {
    let Some(source) = answer.get("source") else {
        return;
    };
    match source.get("state").and_then(Value::as_str) {
        Some("error") => seen.source_error = true,
        Some("recorded") => seen.source_recorded = true,
        Some("unavailable") => seen.source_unavailable = true,
        _ => {}
    }
    let Some(worker) = answer.get("worker") else {
        return;
    };
    match worker.get("state").and_then(Value::as_str) {
        Some("advertised") => seen.advertised = true,
        Some("unknown") => seen.unknown = true,
        Some("degraded") => seen.degraded = true,
        Some("stopped") => seen.stopped = true,
        _ => {}
    }
    if worker.get("state").and_then(Value::as_str) == Some("advertised") {
        if let Some(Value::Float(age)) = worker.get("ageSeconds") {
            if *age == 0.0 {
                seen.age_zero_advertised = true;
            }
        }
    }
    match answer.get("started") {
        Some(Value::Bool(true)) => seen.started_true = true,
        Some(Value::Bool(false)) => seen.started_false = true,
        _ => {}
    }
    let detail = worker.get("detail").and_then(Value::as_str).unwrap_or("");
    if detail.contains("stuck SharedChami readers") {
        seen.plural = true;
    }
    if detail.contains("1 stuck SharedChami reader:") {
        seen.singular = true;
    }
    if let Some(lanes_error) = worker.get("lanesError") {
        if !matches!(lanes_error, Value::Null) {
            seen.lanes_error = true;
        }
    }
    if let Some(gpus) = worker.get("gpus") {
        if !matches!(gpus, Value::Null) {
            seen.gpus = true;
        }
    }
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn guard(seen: &Seen) {
    assert!(seen.source_error);
    assert!(seen.source_recorded);
    assert!(seen.source_unavailable);
    assert!(seen.advertised);
    assert!(seen.unknown);
    assert!(seen.degraded);
    assert!(seen.stopped);
    assert!(seen.started_true);
    assert!(seen.started_false);
    assert!(seen.plural);
    assert!(seen.singular);
    assert!(seen.lanes_error);
    assert!(seen.gpus);
    assert!(seen.age_zero_advertised);
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn stock(checked: Value, heartbeat: Value, retry: Option<f64>) -> Value {
    let mut cache = Value::object(vec![
        ("checkedMonotonic", checked),
        ("heartbeatUnix", heartbeat),
        (
            "modelsAdvertised",
            Value::Array(vec![Value::string("lane-a")]),
        ),
        ("modelCount", Value::integer(2)),
        ("probeRunning", Value::Bool(false)),
        ("probeError", Value::Bool(false)),
        ("probePaused", Value::Bool(false)),
        ("probeBusy", Value::Bool(false)),
    ]);
    if let Some(retry) = retry {
        cache.set("retryAfterMonotonic", Value::Float(retry));
    }
    cache
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn models(names: &[&str]) -> Value {
    Value::Array(names.iter().copied().map(Value::string).collect())
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn observed_some(
    heartbeat: f64,
    names: &[&str],
    count: usize,
    lanes: Option<Value>,
    hardware: Option<Value>,
) -> (Value, RefreshOutcome) {
    let hardware_value = hardware.unwrap_or(Value::Null);
    let tuple = vec![
        Value::Float(heartbeat),
        models(names),
        Value::integer(count as i128),
        lanes.clone().unwrap_or(Value::Null),
        hardware_value.clone(),
    ];
    let outcome = Value::object(vec![
        ("kind", Value::string("observed")),
        ("value", Value::Array(tuple)),
    ]);
    let rust_outcome = RefreshOutcome::Observed(Some(ProbeObserved {
        heartbeat_unix: heartbeat,
        models_advertised: names.iter().copied().map(str::to_string).collect(),
        model_count: count,
        lanes,
        hardware: hardware_value,
    }));
    (outcome, rust_outcome)
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn condition_outcome(
    name: &'static str,
    age: f64,
    lanes: Value,
    hardware: Option<Value>,
) -> (Value, RefreshOutcome) {
    let hardware_value = hardware.unwrap_or(Value::Null);
    let outcome = Value::object(vec![
        ("kind", Value::string("condition")),
        ("name", Value::string(name)),
        ("age", Value::Float(age)),
        ("lanes", lanes.clone()),
        ("hardware", hardware_value.clone()),
    ]);
    let rust_lanes = if matches!(lanes, Value::Null) {
        None
    } else {
        Some(lanes)
    };
    let rust_outcome = RefreshOutcome::Signal(ProbeSignal::Condition {
        kind: name,
        age,
        lanes: rust_lanes,
        hardware: hardware_value,
    });
    (outcome, rust_outcome)
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn lane_map() -> Value {
    Value::object(vec![(
        "alpha",
        Value::object(vec![("ready", Value::Bool(true))]),
    )])
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn hardware_gpus() -> Value {
    Value::object(vec![
        ("workerVersion", Value::string("1.2")),
        (
            "gpus",
            Value::Array(vec![Value::object(vec![("name", Value::string("g0"))])]),
        ),
    ])
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn hardware_empty_gpus() -> Value {
    Value::object(vec![
        ("workerVersion", Value::string("1.2")),
        ("gpus", Value::Array(vec![])),
    ])
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn run_fixed_refresh(oracle: &mut Oracle) {
    let (outcome, rust_outcome) = observed_some(
        940.0,
        &["alpha", "beta"],
        2,
        Some(lane_map()),
        Some(hardware_gpus()),
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: Value::object(vec![]),
            outcome,
            rust_outcome,
            monotonic: 10.0,
            wall: 1000.0,
        },
    );
    let (outcome, rust_outcome) = observed_some(900.0, &[], 0, None, None);
    let mut prior = stock(
        Value::Float(f64::NEG_INFINITY),
        Value::Float(1.0),
        Some(0.0),
    );
    prior.set(
        "hardware",
        Value::object(vec![("workerVersion", Value::string("old"))]),
    );
    prior.set("probePaused", Value::Bool(true));
    prior.set("stuckReaders", Value::integer(4));
    compare_refresh(
        oracle,
        RefreshCall {
            cache: prior,
            outcome,
            rust_outcome,
            monotonic: 20.0,
            wall: 1000.0,
        },
    );
    let (outcome, rust_outcome) = observed_some(
        910.0,
        &["only"],
        1,
        Some(Value::object(vec![])),
        Some(Value::object(vec![])),
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(Value::Float(0.0), Value::Null, Some(0.0)),
            outcome,
            rust_outcome,
            monotonic: 30.0,
            wall: 1000.0,
        },
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(
                Value::Float(f64::NEG_INFINITY),
                Value::Float(12.0),
                Some(4.0),
            ),
            outcome: Value::object(vec![
                ("kind", Value::string("observed")),
                ("value", Value::Null),
            ]),
            rust_outcome: RefreshOutcome::Observed(None),
            monotonic: 10.0,
            wall: 1000.0,
        },
    );
    let (outcome, rust_outcome) =
        condition_outcome("degraded", 5.0, lane_map(), Some(hardware_gpus()));
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(Value::Float(0.0), Value::Null, Some(0.0)),
            outcome,
            rust_outcome,
            monotonic: 40.0,
            wall: 1000.0,
        },
    );
    let (outcome, rust_outcome) = condition_outcome("stopped", 8.0, Value::Null, None);
    compare_refresh(
        oracle,
        RefreshCall {
            cache: Value::object(vec![]),
            outcome,
            rust_outcome,
            monotonic: 40.0,
            wall: 2000.0,
        },
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(Value::Float(1.0), Value::Float(2.0), Some(3.0)),
            outcome: Value::object(vec![
                ("kind", Value::string("paused")),
                ("mode", Value::string("int")),
                ("reason", Value::integer(3)),
            ]),
            rust_outcome: RefreshOutcome::Signal(ProbeSignal::Paused(Some(3))),
            monotonic: 50.0,
            wall: 1000.0,
        },
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(Value::Float(1.0), Value::Float(2.0), Some(3.0)),
            outcome: Value::object(vec![
                ("kind", Value::string("paused")),
                ("mode", Value::string("none")),
            ]),
            rust_outcome: RefreshOutcome::Signal(ProbeSignal::Paused(None)),
            monotonic: 50.0,
            wall: 1000.0,
        },
    );
    compare_refresh(
        oracle,
        RefreshCall {
            cache: stock(Value::Float(1.0), Value::Null, Some(0.0)),
            outcome: Value::object(vec![
                ("kind", Value::string("paused")),
                ("mode", Value::string("null")),
            ]),
            rust_outcome: RefreshOutcome::Signal(ProbeSignal::Paused(None)),
            monotonic: 50.0,
            wall: 1000.0,
        },
    );
    let mut busy_cache = stock(Value::Float(0.0), Value::Float(8.0), Some(0.0));
    busy_cache.set("probeRunning", Value::Bool(true));
    busy_cache.set("probeError", Value::Bool(true));
    compare_refresh(
        oracle,
        RefreshCall {
            cache: busy_cache,
            outcome: Value::object(vec![("kind", Value::string("busy"))]),
            rust_outcome: RefreshOutcome::Busy,
            monotonic: 15.0,
            wall: 1000.0,
        },
    );
    let mut failed_cache = stock(Value::Float(0.0), Value::Float(8.0), Some(1.0));
    failed_cache.set("probePaused", Value::Bool(true));
    failed_cache.set("probeBusy", Value::Bool(true));
    failed_cache.set("stuckReaders", Value::integer(2));
    compare_refresh(
        oracle,
        RefreshCall {
            cache: failed_cache,
            outcome: Value::object(vec![("kind", Value::string("failed"))]),
            rust_outcome: RefreshOutcome::Failed,
            monotonic: 25.0,
            wall: 1000.0,
        },
    );
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn run_fixed_worker(oracle: &mut Oracle, seen: &mut Seen) {
    let now = 1000.0;
    let mono = 100.0;
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(f64::NEG_INFINITY), Value::Null, Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(f64::NEG_INFINITY), Value::Null, Some(0.0)),
            cancel: false,
            hold: true,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut running = stock(Value::Float(0.0), Value::Null, Some(0.0));
    running.set("probeRunning", Value::Bool(true));
    compare_worker(
        oracle,
        WorkerCase {
            cache: running,
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(91.0), Value::Null, Some(0.0)),
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(0.0), Value::Null, Some(160.0)),
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(f64::NEG_INFINITY), Value::Null, None),
            cancel: false,
            hold: false,
            monotonic: -1.0,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(0.0), Value::Null, None),
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(90.0), Value::Null, Some(100.0)),
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(f64::NEG_INFINITY), Value::Null, Some(0.0)),
            cancel: false,
            hold: false,
            monotonic: mono,
            now,
            fail: true,
        },
        seen,
    );
    let fresh = 990.0;
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::integer(980), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::Float(990.5), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::Float(1001.0), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::Float(now), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::integer(now as i128), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::Float(940.0), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    compare_worker(
        oracle,
        WorkerCase {
            cache: stock(Value::Float(mono), Value::Float(939.0), Some(0.0)),
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut paused = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    paused.set("probePaused", Value::Bool(true));
    paused.set("stuckReaders", Value::integer(1));
    compare_worker(
        oracle,
        WorkerCase {
            cache: paused,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut paused_plural = stock(Value::Float(mono), Value::Null, Some(0.0));
    paused_plural.set("probePaused", Value::Bool(true));
    paused_plural.set("stuckReaders", Value::integer(2));
    compare_worker(
        oracle,
        WorkerCase {
            cache: paused_plural,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut available_busy = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    available_busy.set("probeBusy", Value::Bool(true));
    compare_worker(
        oracle,
        WorkerCase {
            cache: available_busy,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut available_error = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    available_error.set("probeError", Value::Bool(true));
    compare_worker(
        oracle,
        WorkerCase {
            cache: available_error,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut clean = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    clean.set("lanes", Value::object(vec![]));
    clean.set("hardware", hardware_gpus());
    compare_worker(
        oracle,
        WorkerCase {
            cache: clean,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut lanes_present = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    lanes_present.set("lanes", lane_map());
    compare_worker(
        oracle,
        WorkerCase {
            cache: lanes_present,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut empty_hw = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    empty_hw.set("hardware", Value::object(vec![]));
    compare_worker(
        oracle,
        WorkerCase {
            cache: empty_hw,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut version_only = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    version_only.set("hardware", hardware_empty_gpus());
    compare_worker(
        oracle,
        WorkerCase {
            cache: version_only,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut stale_busy = stock(Value::Float(mono), Value::Null, Some(0.0));
    stale_busy.set("probeBusy", Value::Bool(true));
    compare_worker(
        oracle,
        WorkerCase {
            cache: stale_busy,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut stale_error = stock(Value::Float(mono), Value::Float(100.0), Some(0.0));
    stale_error.set("probeError", Value::Bool(true));
    compare_worker(
        oracle,
        WorkerCase {
            cache: stale_error,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut degraded = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    degraded.set("workerCondition", Value::string("degraded"));
    degraded.set("lanes", lane_map());
    compare_worker(
        oracle,
        WorkerCase {
            cache: degraded,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut stopped = stock(Value::Float(mono), Value::Float(940.0), Some(0.0));
    stopped.set("workerCondition", Value::string("stopped"));
    compare_worker(
        oracle,
        WorkerCase {
            cache: stopped,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    let mut other = stock(Value::Float(mono), Value::Float(fresh), Some(0.0));
    other.set("workerCondition", Value::string("other"));
    compare_worker(
        oracle,
        WorkerCase {
            cache: other,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
    for kind in ["degraded", "stopped", "other"] {
        let mut stale = stock(Value::Float(mono), Value::Float(100.0), Some(0.0));
        stale.set("workerCondition", Value::string(kind));
        compare_worker(
            oracle,
            WorkerCase {
                cache: stale,
                cancel: true,
                hold: false,
                monotonic: mono,
                now,
                fail: false,
            },
            seen,
        );
    }
    let stuck_values = [
        Value::integer(0),
        Value::integer(10000),
        Value::integer(10001),
        Value::integer(-1),
        Value::Bool(true),
        Value::Null,
    ];
    for stuck in stuck_values {
        let mut paused_stuck = stock(Value::Float(mono), Value::Float(200.0), Some(0.0));
        paused_stuck.set("probePaused", Value::Bool(true));
        paused_stuck.set("stuckReaders", stuck);
        compare_worker(
            oracle,
            WorkerCase {
                cache: paused_stuck,
                cancel: true,
                hold: false,
                monotonic: mono,
                now,
                fail: false,
            },
            seen,
        );
    }
    let mut not_paused = stock(Value::Float(mono), Value::Null, Some(0.0));
    not_paused.set("stuckReaders", Value::integer(2));
    compare_worker(
        oracle,
        WorkerCase {
            cache: not_paused,
            cancel: true,
            hold: false,
            monotonic: mono,
            now,
            fail: false,
        },
        seen,
    );
}

// telemetry.py: def _windows_worker_refresh(cache: dict[str, Any]) -> None
fn fuzz_refresh(oracle: &mut Oracle, rng: &mut XorShift64Star) {
    let monotonic = (rng.below(8) as f64) * 10.0;
    let wall = 1000.0 + (rng.below(4) as f64) * 20.0;
    let mut cache = if rng.below(3) == 0 {
        Value::object(vec![])
    } else {
        stock(
            if rng.below(2) == 0 {
                Value::Float(f64::NEG_INFINITY)
            } else {
                Value::Float(monotonic - 40.0)
            },
            Value::Float(wall - 12.0),
            Some(0.0),
        )
    };
    if rng.below(2) == 0 && matches!(cache, Value::Object(_)) {
        cache.set("probePaused", Value::Bool(true));
        cache.set("stuckReaders", Value::integer(6));
    }
    let pick = rng.below(7);
    let (outcome, rust_outcome) = match pick {
        0 => observed_some(
            wall - 4.0,
            if rng.below(2) == 0 { &["a"] } else { &[] },
            rng.below(3),
            if rng.below(2) == 0 {
                Some(lane_map())
            } else {
                None
            },
            if rng.below(2) == 0 {
                Some(hardware_gpus())
            } else {
                None
            },
        ),
        1 => (
            Value::object(vec![
                ("kind", Value::string("observed")),
                ("value", Value::Null),
            ]),
            RefreshOutcome::Observed(None),
        ),
        2 => condition_outcome(
            "degraded",
            4.0,
            if rng.below(2) == 0 {
                lane_map()
            } else {
                Value::Null
            },
            if rng.below(2) == 0 {
                Some(hardware_empty_gpus())
            } else {
                None
            },
        ),
        3 => condition_outcome("stopped", 6.0, Value::Null, None),
        4 => {
            let reason = rng.below(5);
            if rng.below(2) == 0 {
                (
                    Value::object(vec![
                        ("kind", Value::string("paused")),
                        ("mode", Value::string("int")),
                        ("reason", Value::integer(reason as i128)),
                    ]),
                    RefreshOutcome::Signal(ProbeSignal::Paused(Some(reason))),
                )
            } else {
                (
                    Value::object(vec![
                        ("kind", Value::string("paused")),
                        ("mode", Value::string("none")),
                    ]),
                    RefreshOutcome::Signal(ProbeSignal::Paused(None)),
                )
            }
        }
        5 => (
            Value::object(vec![("kind", Value::string("busy"))]),
            RefreshOutcome::Busy,
        ),
        _ => (
            Value::object(vec![("kind", Value::string("failed"))]),
            RefreshOutcome::Failed,
        ),
    };
    compare_refresh(
        oracle,
        RefreshCall {
            cache,
            outcome,
            rust_outcome,
            monotonic,
            wall,
        },
    );
}

// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn fuzz_worker(oracle: &mut Oracle, rng: &mut XorShift64Star, seen: &mut Seen) {
    let now = 1000.0 + (rng.below(5) as f64) * 10.0;
    let monotonic = (rng.below(12) as f64) * 10.0 - 10.0;
    let heartbeats = [
        Value::Null,
        Value::integer(980),
        Value::Float(now - 60.0),
        Value::Float(now - 61.0),
        Value::Float(now + 1.0),
        Value::Float(now - 5.5),
    ];
    let heartbeat = heartbeats[rng.below(heartbeats.len())].clone();
    let retry = if rng.below(5) == 0 {
        None
    } else if rng.below(3) == 0 {
        Some(monotonic + 30.0)
    } else {
        Some(0.0)
    };
    let checked = if rng.below(4) == 0 {
        Value::Float(f64::NEG_INFINITY)
    } else if rng.below(2) == 0 {
        Value::Float(monotonic - 9.0)
    } else {
        Value::Float(monotonic - 40.0)
    };
    let mut cache = stock(checked, heartbeat, retry);
    if rng.below(4) == 0 {
        cache.set("probeRunning", Value::Bool(true));
    }
    if rng.below(4) == 0 {
        cache.set("probeError", Value::Bool(true));
    }
    if rng.below(3) == 0 {
        cache.set("probePaused", Value::Bool(true));
    }
    if rng.below(4) == 0 {
        cache.set("probeBusy", Value::Bool(true));
    }
    let stuck_values = [
        Value::integer(0),
        Value::integer(1),
        Value::integer(2),
        Value::integer(10000),
        Value::integer(10001),
        Value::integer(-1),
        Value::Bool(true),
        Value::Null,
    ];
    cache.set(
        "stuckReaders",
        stuck_values[rng.below(stuck_values.len())].clone(),
    );
    match rng.below(4) {
        0 => {}
        1 => cache.set("lanes", Value::object(vec![])),
        2 => cache.set("lanes", lane_map()),
        _ => cache.set("lanes", Value::Null),
    }
    match rng.below(5) {
        0 => {}
        1 => cache.set("hardware", Value::object(vec![])),
        2 => cache.set("hardware", hardware_empty_gpus()),
        3 => cache.set("hardware", hardware_gpus()),
        _ => cache.set("hardware", Value::string("nope")),
    }
    let conditions = ["degraded", "stopped", "other"];
    if rng.below(2) == 0 {
        cache.set(
            "workerCondition",
            Value::string(conditions[rng.below(conditions.len())]),
        );
    } else if rng.below(3) == 0 {
        cache.set("workerCondition", Value::integer(1));
    }
    compare_worker(
        oracle,
        WorkerCase {
            cache,
            cancel: rng.below(3) == 0,
            hold: rng.below(4) == 0,
            monotonic,
            now,
            fail: rng.below(2) == 0,
        },
        seen,
    );
}

#[test]
// telemetry.py: def _windows_worker(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn windows_worker_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_worker.pyfragment"));
    let mut seen = Seen {
        source_error: false,
        source_recorded: false,
        source_unavailable: false,
        advertised: false,
        unknown: false,
        degraded: false,
        stopped: false,
        started_true: false,
        started_false: false,
        plural: false,
        singular: false,
        lanes_error: false,
        gpus: false,
        age_zero_advertised: false,
    };
    run_fixed_refresh(&mut oracle);
    run_fixed_worker(&mut oracle, &mut seen);
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        if rng.below(2) == 0 {
            fuzz_refresh(&mut oracle, &mut rng);
        } else {
            fuzz_worker(&mut oracle, &mut rng, &mut seen);
        }
    }
    guard(&seen);
}

#[test]
fn monitor_records_negative_heartbeats() {
    for state in ["degraded", "stopped"] {
        let mut cache = stock(Value::Float(0.), Value::Float(99.), None);
        cache.set("workerCondition", Value::string(state));
        let (worker, source) = windows_worker_projection(&cache, false, 100.);
        assert_eq!(worker.get("state"), Some(&Value::string(state)));
        assert_eq!(source.get("state"), Some(&Value::string("recorded")));
    }
}
