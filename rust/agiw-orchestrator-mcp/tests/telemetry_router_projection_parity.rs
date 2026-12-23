pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, get, num, s, text};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null, Object};
use agiw_orchestrator_mcp::telemetry_router_projection::{self as projection, ProjectionError};
use std::collections::HashSet;
use suite_oracle::{corpus, fuzz_support::sweep_seed, soup, Oracle, XorShift64Star};

const NOW: f64 = 123456.75;

// telemetry_router_projection.py: def _pipeline_rows(observation, now)
fn capture(result: Result<Value, ProjectionError>) -> Value {
    match result {
        Ok(value) => Array(vec![value]),
        Err(err) => Array(vec![s(err.code), s(&err.message)]),
    }
}

// telemetry_router_projection.py: def _pipeline_marker(pipeline, source, primary, marker, live_ids, now)
fn compare(oracle: &mut Oracle, case: &Value) {
    let expected = oracle.ask(case);
    let mut row = get(case, "row").clone();
    let rows = array(get(case, "rows"));
    let note = get(case, "note");
    let marker = get(case, "marker");
    let live: HashSet<_> = array(get(case, "live"))
        .iter()
        .map(|id| text(id).to_owned())
        .collect();
    let (initial, source) = projection::pipeline_initial();
    let mut pipeline = get(case, "pipeline").clone();
    let mut current = get(case, "source").clone();
    let actual = [
        capture(projection::record_host(get(case, "record"))),
        capture(projection::note_projection(note)),
        capture(projection::apply_note(&mut row, note).map(|_| Null)),
        row.clone(),
        capture(projection::router_lanes(rows)),
        capture(projection::router_queued(&row).map(Bool)),
        capture(projection::pipeline_rows(case, NOW).map(Array)),
        capture(Ok(
            projection::marker_attribution(marker, &live, NOW).map_or(Null, s)
        )),
        Array(vec![initial, source]),
        capture(Ok(projection::pending_marker_facts(marker, NOW))),
        capture(
            projection::pipeline_marker(
                &mut pipeline,
                &mut current,
                get(case, "primary"),
                marker,
                &live,
                NOW,
            )
            .map(|_| Null),
        ),
        pipeline.clone(),
        current.clone(),
        capture(
            projection::mark_live_route(&mut pipeline, &mut current, get(case, "mode"))
                .map(|_| Null),
        ),
        pipeline,
        current,
    ];
    assert_eq!(actual.len(), array(&expected).len());
    for (i, (actual, expected)) in actual.iter().zip(array(&expected)).enumerate() {
        assert_eq!(actual, expected, "projection {i}, {case:?}");
    }
}

// telemetry_router_projection.py: def _apply_note(row, note)
fn note(rng: &mut XorShift64Star) -> Value {
    let mut result = Value::object(vec![
        ("phase", s(rng.choice(&["running", "waiting", "paused"]))),
        (
            "resource",
            rng.choice(&[
                s("mac-pair"),
                s("pc-route"),
                s("pc-lane-deep"),
                s("pc-lane-fast"),
                Null,
            ])
            .clone(),
        ),
        ("step", num(3)),
        ("sinceUnix", Float(NOW - 2.5)),
        (
            "untilUnix",
            rng.choice(&[
                Float(NOW + 0.25),
                Float(NOW + 0.75),
                Float(NOW - 2.0),
                Float(NOW + 0.05),
                Null,
                num(123461),
            ])
            .clone(),
        ),
        ("admission", Bool(true)),
        (
            "client",
            s(rng.choice(&["codex", "claude", "opencode", "unknown"])),
        ),
        ("operation", s("draft")),
        ("host", s(rng.choice(&["mac", "windows", "auto", "else"]))),
        ("inputSha256", s("a".repeat(64))),
    ]);
    match rng.below(24) {
        0 => Null,
        1 => Object(vec![]),
        2 => {
            result.set("resource", s(soup(rng, 4)));
            result
        }
        3 => {
            result.set("untilUnix", s("bad"));
            result
        }
        4 => {
            result.set("resource", Array(vec![]));
            result
        }
        _ => result,
    }
}

// telemetry_router_projection.py: def _router_lanes(rows)
fn row(rng: &mut XorShift64Star) -> Value {
    let started = NOW - rng.below(1000) as f64 / 333.0;
    Value::object(vec![
        ("note", note(rng)),
        ("live", Bool(rng.below(4) != 0)),
        ("runId", s(format!("run-{}", rng.below(5)))),
        (
            "state",
            s(rng.choice(&["admitting", "waiting", "running", "queued"])),
        ),
        ("inputSha256", rng.choice(&[s("fixed"), Null]).clone()),
        (
            "recordedUnix",
            rng.choice(&[Float(NOW + 1.0), Null, Float(started)])
                .clone(),
        ),
        ("startedUnix", Float(started)),
        ("stage", s("preflight")),
        ("host", s("mac")),
        ("client", s("codex")),
        ("layout", s("per-run")),
        ("recoveryRequired", Bool(false)),
    ])
}

// telemetry_router_projection.py: def _record_host(record)
fn record(rng: &mut XorShift64Star) -> Value {
    let checkpoint = Value::object(vec![
        (
            "stage",
            rng.choice(&[
                s("intake_intent"),
                s("intake_response"),
                s("mac_return_intent"),
                s("mac_return_response"),
                s("final_validation_intent"),
                s("other"),
                Null,
                Array(vec![]),
            ])
            .clone(),
        ),
        (
            "evidence",
            if rng.below(5) == 0 {
                Null
            } else {
                Value::object(vec![
                    (
                        "selectedHost",
                        rng.choice(&[Null, s("windows"), s("bogus")]).clone(),
                    ),
                    ("host", rng.choice(&[Null, s("auto"), Bool(true)]).clone()),
                    (
                        "requestedHost",
                        rng.choice(&[s("mac"), s("windows"), Null]).clone(),
                    ),
                ])
            },
        ),
    ]);
    Value::object(vec![("checkpoint", checkpoint)])
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
fn marker(id: &str) -> Value {
    Value::object(vec![
        ("kind", s("codemode.nisi.pending.v1")),
        ("started_unix", Float(NOW - 2.25)),
        ("input_sha256", s("b".repeat(64))),
        ("runId", s(id)),
        ("operation", s("draft")),
    ])
}

// telemetry_router_projection.py: def _marker_attribution(marker, live_ids, now)
fn fuzzy_marker(rng: &mut XorShift64Star) -> Value {
    let prefix = rng.choice(&["root", "root.jev", "root.jev.draft", ".bad", "é"]);
    let suffix = rng.choice(&[".draft", ".answer", ".review", ".mac-return", ".pending"]);
    let mut value = marker(&format!("{prefix}{suffix}"));
    match rng.below(12) {
        0 => value.set("runId", s(soup(rng, 5))),
        1 => value.set("extra", Null),
        2 => value.set("input_sha256", s("A".repeat(64))),
        3 => value.set("operation", s("invalid")),
        4 => value.set("kind", s("unknown")),
        5 => value.set("started_unix", Bool(true)),
        6 => value.set("started_unix", Float(-1e100)),
        7 => value.set("started_unix", Float(NOW + 5.01)),
        8 => value.set("started_unix", Float(NOW + 5.0)),
        9 => {
            if let Object(fields) = &mut value {
                fields.truncate(3);
            }
        }
        _ => {}
    }
    value
}

// telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
fn case(rng: &mut XorShift64Star, pending: Value) -> Value {
    let (mut pipeline, source) = projection::pipeline_initial();
    pipeline.set("runId", s("root.jev"));
    pipeline.set(
        "status",
        s(rng.choice(&[
            "unresolved",
            "unknown",
            "recovery-required",
            "stale",
            "running",
            "queued",
            "installing",
        ])),
    );
    pipeline.set("pendingMarkerUnreadable", Bool(rng.below(4) == 0));
    pipeline.set(
        "steps",
        Array(vec![
            Value::object(vec![("state", s("blocked"))]),
            Value::object(vec![("state", s("done"))]),
        ]),
    );
    let mode = Value::object(vec![
        (
            "state",
            s(if rng.below(4) == 0 {
                "idle"
            } else {
                "processing"
            }),
        ),
        (
            "routeId",
            s(if rng.below(4) == 0 {
                "other"
            } else {
                "root.jev"
            }),
        ),
    ]);
    let rows = (0..rng.below(16)).map(|_| row(rng)).collect();
    Value::object(vec![
        ("now", Float(NOW)),
        ("record", record(rng)),
        ("note", note(rng)),
        ("row", row(rng)),
        ("rows", Array(rows)),
        (
            "primary",
            rng.choice(&[
                Null,
                Value::object(vec![("layout", s("legacy"))]),
                Value::object(vec![("layout", s("per-run"))]),
            ])
            .clone(),
        ),
        ("live", Array(vec![s("root"), s("root.jev")])),
        ("marker", pending),
        ("pipeline", pipeline),
        ("source", source),
        ("mode", mode),
    ])
}

#[test]
#[should_panic(expected = "KeyError: slice(None, 8, None)")]
// telemetry_router_projection.py: def _pipeline_rows(observation, now)
fn dictionary_rows_raise_on_slice() {
    let mut sample = case(&mut XorShift64Star::new(1), marker("root"));
    sample.set("rows", Object(vec![]));
    let expected = Oracle::new(include_str!("telemetry_router_projection.pyfragment")).ask(&sample);
    assert_eq!(
        array(&expected)[6],
        Array(vec![s("KEYERROR"), s("slice(None, 8, None)")])
    );
    let _ = projection::pipeline_rows(&sample, NOW);
}

#[test]
#[should_panic(expected = "AttributeError: 'list' object has no attribute 'get'")]
// telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
fn list_mode_has_no_get() {
    let mut sample = case(&mut XorShift64Star::new(1), marker("root"));
    sample.set("mode", Array(vec![]));
    let expected = Oracle::new(include_str!("telemetry_router_projection.pyfragment")).ask(&sample);
    assert_eq!(
        array(&expected)[13],
        Array(vec![
            s("ATTRIBUTEERROR"),
            s("'list' object has no attribute 'get'")
        ])
    );
    let mut pipeline = array(&expected)[11].clone();
    let mut source = array(&expected)[12].clone();
    let _ = projection::mark_live_route(&mut pipeline, &mut source, get(&sample, "mode"));
}

#[test]
// telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
fn live_route_identity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_projection.pyfragment"));
    let mut sample = case(&mut XorShift64Star::new(1), marker("root.draft"));
    let mut pipeline = get(&sample, "pipeline").clone();
    pipeline.set("status", s("unresolved"));
    pipeline.set("runId", Value::object(vec![("a", num(1)), ("b", num(2))]));
    sample.set("pipeline", pipeline);
    sample.set(
        "mode",
        Value::object(vec![
            ("state", s("processing")),
            (
                "routeId",
                Value::object(vec![("b", Float(2.)), ("a", Bool(true))]),
            ),
        ]),
    );
    compare(&mut oracle, &sample);
}

// telemetry_router_projection.py: def _anonymous_legacy_marker(marker, now)
fn check_legacy_markers(oracle: &mut Oracle, mut sample: Value) {
    const BELOW_EXACT_RANGE: i128 = -(1_i128 << 53);
    let anonymous = get(&sample, "marker").clone();
    for (key, value) in [
        ("extra", num(1)),
        ("kind", s("other")),
        ("input_sha256", s("B".repeat(64))),
        ("input_sha256", s("a".repeat(63))),
        ("input_sha256", s("g".repeat(64))),
        ("input_sha256", num(0)),
        ("input_sha256", Null),
        ("input_sha256", s("0123456789abcdef".repeat(4))),
        ("started_unix", Float(NOW + 5.0)),
        ("started_unix", Float(NOW + 5.01)),
        ("started_unix", Bool(true)),
        ("started_unix", Float(f64::NAN)),
        ("started_unix", Value::integer(BELOW_EXACT_RANGE)),
        ("started_unix", Value::integer(BELOW_EXACT_RANGE + 1)),
        ("started_unix", Float(BELOW_EXACT_RANGE as f64)),
    ] {
        let mut pending = anonymous.clone();
        pending.set(key, value);
        sample.set("marker", pending);
        compare(oracle, &sample);
    }
    for (key, value) in [
        ("extra", num(1)),
        ("runId", s("other.draft")),
        ("input_sha256", s("B".repeat(64))),
        ("operation", s("invalid")),
    ] {
        let mut pending = marker("root.jev.draft");
        pending.set(key, value);
        sample.set("marker", pending);
        compare(oracle, &sample);
    }
    sample.set("marker", Object(vec![]));
    compare(oracle, &sample);

    // Only a valid anonymous marker requires a non-null primary's layout.
    sample.set("pipeline", projection::pipeline_initial().0);
    sample.set("live", Array(vec![]));
    let per_run = Value::object(vec![("layout", s("per-run"))]);
    for (primary, pending) in [
        (Null, anonymous.clone()),
        (per_run, anonymous.clone()),
        (Object(vec![]), Object(vec![])),
        (Object(vec![]), anonymous),
    ] {
        sample.set("primary", primary);
        sample.set("marker", pending);
        compare(oracle, &sample);
    }
}

#[test]
// telemetry_router_projection.py: def _pipeline_marker(pipeline, source, primary, marker, live_ids, now)
fn router_projection_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_projection.pyfragment"));
    let (mut rng, count) = corpus(256);
    for id in [
        "root.draft",
        "root.review",
        "root.answer",
        "root.mac-return",
        "root.jev.review",
        "root.jev.draft.review",
        "rootx.answer",
        "root",
        &"a".repeat(128),
        &"a".repeat(129),
        "root.jev.review\n",
        "root.jev..review",
    ] {
        let mut sample = case(&mut rng, marker(id));
        let mut held = row(&mut rng);
        held.set("live", Bool(true));
        held.set(
            "note",
            Value::object(vec![
                ("phase", s("running")),
                ("resource", s("pc-lane-fast")),
            ]),
        );
        sample.set(
            "rows",
            Array(
                (0..14)
                    .map(|i| {
                        let mut item = held.clone();
                        item.set("runId", s(format!("held-{i}")));
                        item
                    })
                    .collect(),
            ),
        );
        compare(&mut oracle, &sample);
    }
    for layout in ["legacy", "per-run"] {
        for unreadable in [false, true] {
            for kind in ["anonymous", "foreign", "owned"] {
                let mut pending = marker("root.jev.draft");
                if kind == "anonymous" {
                    let Object(fields) = &mut pending else {
                        unreachable!()
                    };
                    fields.truncate(3);
                } else if kind == "foreign" {
                    pending.set("runId", s("root.other.draft"));
                }
                let mut sample = case(&mut rng, pending);
                let mut pipeline = get(&sample, "pipeline").clone();
                pipeline.set("status", s("unresolved"));
                pipeline.set("pendingMarkerUnreadable", Bool(unreadable));
                sample.set("pipeline", pipeline);
                sample.set(
                    "mode",
                    Value::object(vec![("state", s("processing")), ("routeId", s("root.jev"))]),
                );
                sample.set("primary", Value::object(vec![("layout", s(layout))]));
                compare(&mut oracle, &sample);
                if layout == "legacy" && !unreadable && kind == "anonymous" {
                    check_legacy_markers(&mut oracle, sample);
                }
            }
        }
    }
    for _ in 0..count {
        let pending = fuzzy_marker(&mut rng);
        compare(&mut oracle, &case(&mut rng, pending));
    }
}

#[test]
// telemetry_router_projection.py: def _mark_live_route(pipeline, source, mode)
fn attribution_preserves_codepoints() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_projection.pyfragment"));
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        let mut sample = case(&mut XorShift64Star::new(1 ^ sweep), Value::object(vec![]));
        let mut pipeline = get(&sample, "pipeline").clone();
        pipeline.set("status", s("unresolved"));
        pipeline.set(
            "pendingMarkerAttributedTo",
            s([0xd800]
                .into_iter()
                .collect::<agiw_orchestrator_mcp::json::PyStr>()),
        );
        sample.set("pipeline", pipeline);
        sample.set(
            "mode",
            Value::object(vec![("state", s("processing")), ("routeId", s("root.jev"))]),
        );
        compare(&mut oracle, &sample);
    }
}
