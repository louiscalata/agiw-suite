pub mod suite_oracle;

#[path = "snapshot_depth/background.rs"]
mod background;

#[path = "snapshot_depth/web.rs"]
mod web;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, num, s, text};
use agiw_orchestrator_mcp::inference_collect::Outcome;
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};
use agiw_orchestrator_mcp::server::SnapshotStore;
use std::time::Duration;
use suite_oracle::{corpus, Oracle};

// server.py: def publish(self, data, *, partial=False)
fn snapshot(state: &str, time: f64) -> Value {
    let model = Value::object(vec![
        ("host", s("mac")),
        ("id", s("m")),
        ("name", s("m")),
        ("source", s("lms-ps")),
        ("loaded", Bool(true)),
        ("ageSeconds", num(0)),
        ("state", s(state)),
    ]);
    let source = Value::object(vec![("id", s("lms-ps")), ("state", s("live"))]);
    let diagnostic = Value::object(vec![("stage", s(state))]);
    Value::object(vec![
        ("sampledAt", Float(time)),
        ("models", Array(vec![model])),
        ("sources", Array(vec![source])),
        ("collectorDiagnostics", Array(vec![diagnostic])),
    ])
}

// server.py: def publish(self, data, *, partial=False)
fn capture(store: &SnapshotStore, result: Outcome<()>) -> Value {
    Array(vec![
        s(result.err().map_or("accepted", |e| e.code)),
        store.latest().unwrap().unwrap(),
        store.diagnostics(),
    ])
}

// server.py: def publish(self, data, *, partial=False)
fn status(step: &Value) -> &str {
    match step {
        Array(items) => items.first().and_then(Value::as_str),
        _ => step.as_str(),
    }
    .unwrap_or("accepted")
}

// server.py: def publish(self, data, *, partial=False)
fn nesting(shape: &str, depth: usize) -> Value {
    let mut nested = Null;
    for i in 0..depth {
        nested = if shape == "dict" || (shape == "mixed" && i % 2 == 0) {
            Value::object(vec![("x", nested)])
        } else {
            Array(vec![nested])
        };
    }
    nested
}

// server.py: def publish(self, data, *, partial=False)
fn compare(
    oracle: &mut Oracle,
    shape: &str,
    depth: usize,
    field: &str,
    partial: bool,
) -> Vec<String> {
    let mut nested = nesting(shape, depth);
    let prior = snapshot("idle", 1.0);
    let mut candidate = snapshot("busy", 2.0);
    if field == "collectorDiagnostics" {
        nested = Array(vec![Value::object(vec![
            ("stage", s("busy")),
            ("detail", nested),
        ])]);
        candidate.set("inference", Value::Object(vec![]));
    }
    candidate.set(field, nested);
    let store = SnapshotStore::with_clock(|| 2.);
    store.publish(&prior, false).unwrap();
    let result = store.publish(&candidate, partial);
    let error = result.as_ref().err().map_or("RUNTIMEERROR", |e| e.code);
    let stage = if partial {
        "stream_overlay"
    } else {
        "snapshot_publish"
    };
    let published = capture(&store, result);
    let read = store.read().map_or_else(|e| s(e.code), |v| v.unwrap());
    let waited = store.wait_for_change(0, Duration::ZERO).map_or_else(
        |e| s(e.code),
        |(v, seq)| Array(vec![v.unwrap(), Value::integer(seq.into())]),
    );
    let trace = [
        ("publish", published),
        ("read", read),
        ("wait_for_change", waited),
        (
            "publish_error",
            capture(&store, store.publish_error(stage, error)),
        ),
        ("republish", capture(&store, store.publish(&prior, false))),
    ];
    let reply = oracle.ask(&Array(vec![prior, candidate, Bool(partial)]));
    let [frames, limit, expected] = array(&reply) else {
        panic!("missing oracle trace")
    };
    let expected = array(expected);
    assert_eq!(trace.len(), expected.len());
    let mut differences = Vec::new();
    for ((step, actual), python) in trace.iter().zip(expected) {
        if actual != python {
            differences.push(format!(
                "{shape} {depth} {field} partial={partial} {step} Python={} Rust={} frames={} limit={limit:?}",
                status(python), status(actual), array(frames).iter().map(text).collect::<Vec<_>>().join("/")
            ));
        }
    }
    differences
}

#[test]
// server.py: def publish(self, data, *, partial=False)
fn snapshot_depth() {
    let mut oracle = Oracle::new(include_str!("snapshot_depth.pyfragment"));
    let mut differences = Vec::new();
    for shape in ["list", "dict", "mixed"] {
        for partial in [false, true] {
            for depth in [495, 496, 497] {
                differences.extend(compare(&mut oracle, shape, depth, "x", partial));
            }
        }
    }
    for partial in [false, true] {
        for depth in 493..=496 {
            for field in ["sampledAt", "collectorDiagnostics", "macGpu"] {
                differences.extend(compare(&mut oracle, "mixed", depth, field, partial));
            }
        }
    }
    let (mut rng, cases) = corpus(24);
    for _ in 0..cases {
        let depth = 490 + rng.below(16);
        let field = rng.choice(&["macGpu", "x"]);
        differences.extend(compare(
            &mut oracle,
            "mixed",
            depth,
            field,
            rng.below(2) == 0,
        ));
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn web_depth() {
    let mut oracle = Oracle::new(concat!(
        include_str!("snapshot_requests.pyfragment"),
        include_str!("snapshot_web.pyfragment")
    ));
    web_cases(&mut oracle, web::compare);
}

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn dispatch_depth() {
    let mut oracle = Oracle::new(concat!(
        include_str!("snapshot_requests.pyfragment"),
        include_str!("snapshot_probe.pyfragment")
    ));
    web_cases(&mut oracle, web::dispatch_case);
}

// server.py: def _read_locked(self)
fn web_cases(oracle: &mut Oracle, check: fn(&mut Oracle, &str, usize, &str)) {
    let shapes = ["list", "dict", "mixed"];
    for shape in shapes {
        for depth in 489..=495 {
            check(oracle, shape, depth, "x");
        }
    }
    for depth in [491, 492, 493] {
        for field in ["inference", "collectorDiagnostics"] {
            check(oracle, "mixed", depth, field);
        }
    }
    let (mut rng, cases) = corpus(6);
    for _ in 0..cases {
        let shape = rng.choice(&shapes);
        let field = rng.choice(&["x", "inference", "collectorDiagnostics"]);
        check(oracle, shape, 489 + rng.below(7), field);
    }
}
