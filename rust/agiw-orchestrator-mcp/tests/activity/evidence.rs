use super::{count, noise, Oracle, Rng};
use agiw_orchestrator_mcp::activity;
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};

const MAX: i128 = (1 << 53) - 1;
const RUN: &str = "job-1.2:test";

// activity.py: def _age(timestamp, now)
fn cases<T>(fixed: [T; 16], mut fuzz: impl FnMut(&mut Rng) -> T) -> impl Iterator<Item = T> {
    let mut rng = Rng::new();
    fixed
        .into_iter()
        .chain((0..count()).map(move |_| fuzz(&mut rng)))
}

#[test]
// activity.py: def _age(timestamp, now)
fn timestamps_confidence_and_counts() {
    let mut oracle = Oracle::new();
    for now in [f64::NAN, -0.0, f64::INFINITY] {
        oracle.check(
            "_age",
            vec![Float(0.0), Float(now)],
            Ok(activity::age(&Float(0.0), now)),
        );
    }
    let fixed = [
        Null,
        Bool(true),
        Value::string("1"),
        Value::integer(-1),
        Value::integer(0),
        Value::integer(1),
        Value::integer(MAX),
        Value::integer(MAX + 1),
        Float(-0.0625),
        Float(-0.1875),
        Float(-0.0005),
        Float(0.25),
        Float(1.0),
        Float(1.001),
        Float(2.0),
        Float(2.001),
    ];
    for value in cases(fixed, |rng| match rng.pick(3) {
        0 => Float(rng.pick(20_001) as f64 / 1000.0 - 16.0),
        1 => Value::integer(MAX - 4 + rng.pick(9) as i128),
        _ => noise(rng),
    }) {
        let age = activity::age(&value, 0.0);
        oracle.check("_age", vec![value.clone(), Float(0.0)], Ok(age));
        let confidence = activity::confidence(&value);
        oracle.check("_confidence", vec![value.clone()], Ok(confidence));
        let integer = activity::nonnegative_int(&value).map_or(Null, Value::integer);
        oracle.check("_nonnegative_int", vec![value], Ok(integer));
    }
}

// activity.py: def _run_evidence(row, digest)
fn run_row(digest: &Value, size: usize) -> Value {
    let usage = |tokens: Value| {
        Value::object(vec![
            ("inputTokens", tokens.clone()),
            (
                "outputTokens",
                if tokens == Null {
                    Null
                } else {
                    Value::integer(0)
                },
            ),
            ("totalTokens", tokens),
        ])
    };
    let calls = (0..size)
        .map(|i| {
            let measured = i % 2 == 0;
            Value::object(vec![
                ("id", Value::string(format!("jev.intake:{RUN}"))),
                ("parentRunId", Value::string(RUN)),
                ("role", Value::string("intake")),
                ("model", Value::string("jev-1")),
                ("requestedModel", Null),
                ("servedModel", Value::string("jev-1")),
                ("status", Value::string("JUDGED")),
                ("state", Value::string("complete")),
                ("elapsedMs", Value::integer(3)),
                ("startedAt", Null),
                ("finishedAt", Null),
                (
                    "decision",
                    Value::object(vec![
                        ("choice", Null),
                        ("routeState", Null),
                        ("confidence", Null),
                    ]),
                ),
                (
                    "usage",
                    usage(if measured {
                        Value::integer(i as i128)
                    } else {
                        Null
                    }),
                ),
            ])
        })
        .collect();
    Value::object(vec![
        ("runId", Value::string(RUN)),
        ("stage", Value::string("completed")),
        ("status", Value::string("RESPONSE_VALIDATED")),
        ("hostAcceptance", Value::string("REJECTED")),
        ("activity", Value::string("completed")),
        ("client", Value::string("codex")),
        ("recordedAt", Float(10.0)),
        ("ageSeconds", Float(0.0)),
        ("routeChoice", Null),
        ("routeState", Null),
        ("routeConfidence", Null),
        ("reviewFindings", Null),
        ("reviewSummaryContradiction", Null),
        (
            "note",
            Value::string("Owner decision is separate from router status"),
        ),
        ("calls", Array(calls)),
        ("usage", usage(Null)),
        ("source", Value::string("monitor-receipt")),
        ("_routerRequestSha256", digest.clone()),
    ])
}

#[test]
// activity.py: def _attempt_id(run_id, digest)
fn labels_digests_and_call_coverage() {
    let mut oracle = Oracle::new();
    let fixed = [
        Null,
        Bool(false),
        Value::integer(3),
        Value::string(""),
        Value::string("_.:-"),
        Value::string("status\n"),
        Value::string("λ"),
        Value::string("a+b"),
        Value::string("bad/model"),
        Value::string("trailing "),
        Value::string("0".repeat(64)),
        Value::string("a".repeat(63)),
        Value::string("a".repeat(65)),
        Value::string("F".repeat(64)),
        Value::string("g".repeat(64)),
        Value::string("abcdef09".repeat(8)),
    ];
    let fuzz = |rng: &mut Rng| {
        let alphabet = match rng.pick(4) {
            0 => b"abc012fe".as_slice(),
            1 => b"A0z_.:-".as_slice(),
            2 => b"a.\n\x00x/y+".as_slice(),
            _ => return noise(rng),
        };
        let size = if rng.pick(2) == 0 { 64 } else { rng.pick(72) };
        Value::String(
            (0..size)
                .map(|_| char::from(alphabet[rng.pick(alphabet.len())]))
                .collect(),
        )
    };
    for (index, value) in cases(fixed, fuzz).enumerate() {
        let label = activity::label(&value);
        oracle.check("_label", vec![value.clone()], Ok(label));
        let valid = activity::hex64(&value);
        oracle.check("_hex64", vec![value.clone()], Ok(Bool(valid)));
        let id = activity::attempt_id(RUN, &value);
        oracle.check(
            "_attempt_id",
            vec![Value::string(RUN), value.clone()],
            Ok(id),
        );
        let row = run_row(if valid { &value } else { const { &Null } }, index % 9);
        let result = activity::run_evidence(row.clone(), &value);
        oracle.check("_run_evidence", vec![row, value], result);
    }
}

#[test]
// activity.py: def _binding_conflict(value, run_id, digest)
fn binding_conflicts() {
    let mut oracle = Oracle::new();
    let digest = Value::string("d".repeat(64));
    let matching = Value::object(vec![
        ("parentRunId", Value::string(RUN)),
        ("routerRequestSha256", digest.clone()),
        (
            "attemptId",
            Value::string(format!("{RUN}:{}", "d".repeat(64))),
        ),
    ]);
    let wrong = Value::object(vec![("parentRunId", Value::string("other"))]);
    let nested = |key, value| Value::object(vec![(key, value)]);
    let fixed = [
        (Null, Null),
        (Array(vec![]), digest.clone()),
        (matching.clone(), digest.clone()),
        (matching.clone(), Null),
        (wrong.clone(), digest.clone()),
        (nested("bindings", matching.clone()), digest.clone()),
        (nested("binding", wrong.clone()), digest.clone()),
        (nested("bindings", wrong.clone()), digest.clone()),
        (nested("binding", nested("binding", wrong.clone())), Null),
        (nested("attemptId", Null), Null),
        (nested("attemptId", Null), digest.clone()),
        (nested("routerRequestSha256", Bool(true)), Value::integer(1)),
        (
            nested("routerRequestSha256", Value::integer(MAX)),
            Float(MAX as f64),
        ),
        (
            nested("routerRequestSha256", Value::integer(MAX + 2)),
            Float((MAX + 2) as f64),
        ),
        (
            Value::object(vec![("binding", matching.clone()), ("bindings", wrong)]),
            digest.clone(),
        ),
        (nested("binding", Bool(true)), Null),
    ];
    for (row, hash) in cases(fixed, |rng| {
        let mut value = matching.clone();
        let key = ["parentRunId", "routerRequestSha256", "attemptId", "ignored"][rng.pick(4)];
        value.set(key, noise(rng));
        let row = match rng.pick(3) {
            0 => nested("binding", value),
            1 => nested("bindings", value),
            _ => value,
        };
        (row, digest.clone())
    }) {
        let conflict = activity::binding_conflict(&row, RUN, &hash);
        oracle.check(
            "_binding_conflict",
            vec![row, Value::string(RUN), hash],
            Ok(Bool(conflict)),
        );
    }
}

#[test]
// activity.py: def _intake_usage(usage)
fn intake_totals() {
    let mut oracle = Oracle::new();
    let n = Value::integer;
    let usage = |input, output, total: Option<Value>| {
        let mut value = Value::object(vec![("input_tokens", input), ("output_tokens", output)]);
        if let Some(amount) = total {
            value.set("total_tokens", amount);
        }
        value
    };
    let fixed = [
        Null,
        Array(vec![]),
        Value::object(vec![("input_tokens", n(1))]),
        usage(n(0), n(0), None),
        usage(n(2), n(3), Some(n(5))),
        usage(n(2), n(3), Some(n(6))),
        usage(n(2), n(3), Some(Null)),
        usage(n(2), n(3), Some(Float(5.0))),
        usage(n(0), n(1), Some(Bool(true))),
        usage(n(-1), n(1), None),
        usage(n(0), Bool(false), None),
        usage(Float(0.0), n(0), None),
        usage(n(MAX), n(0), None),
        usage(n(MAX - 1), n(1), Some(n(MAX))),
        usage(n(MAX), n(1), None),
        usage(n(0), n(MAX + 1), None),
    ];
    for input in cases(fixed, |rng| {
        let a = rng.pick(1000) as i128;
        let b = rng.pick(1000) as i128;
        match rng.pick(5) {
            0 => usage(n(a), n(b), None),
            1 => usage(n(a), n(b), Some(n(a + b))),
            2 => usage(n(a), n(b), Some(noise(rng))),
            3 => usage(n(MAX - a), n(b), None),
            _ => usage(noise(rng), n(b), None),
        }
    }) {
        let result = activity::intake_usage(&input);
        oracle.check("_intake_usage", vec![input], Ok(result));
    }
}

#[test]
// activity.py: def _review_consistency(stages)
fn review_order_and_evidence() {
    let mut oracle = Oracle::new();
    let text = Value::string;
    let status = "SUMMARY_REPORTS_DEFECT";
    let report = |state, rule, evidence| {
        Value::object(vec![(
            "reviewConsistency",
            Value::object(vec![
                ("status", state),
                ("rule", rule),
                ("evidence", evidence),
            ]),
        )])
    };
    let backend = |evidence| report(text(status), text("rule-1"), evidence);
    let fallback = report(
        text("SUMMARY_MAY_REPORT_DEFECT"),
        text("rule-2"),
        text("second"),
    );
    let stages = |first, second| Value::object(vec![("backend", first), ("macReturn", second)]);
    let fixed = [
        Null,
        Array(vec![]),
        Value::object(vec![]),
        stages(Null, fallback.clone()),
        stages(backend(text("first")), fallback.clone()),
        stages(report(text("OTHER"), Null, Null), fallback.clone()),
        stages(report(Array(vec![]), Null, Null), Null),
        stages(report(text(status), text("bad rule"), text("ok")), Null),
        stages(backend(Bool(false)), Null),
        stages(backend(text("")), Null),
        stages(backend(text("\n\r\t\x07\u{85}\u{2002}")), Null),
        stages(backend(text("  A\x00\x01 \x7f\x1fB   C\t  ")), Null),
        stages(backend(text("\u{a0}α\u{2028}β\u{3000}𝒜\u{feff}")), Null),
        stages(backend(Value::string("🌊".repeat(161))), Null),
        stages(
            backend(Value::string(format!("{}  x", "z".repeat(159)))),
            Null,
        ),
        stages(backend(Null), fallback.clone()),
    ];
    for input in cases(fixed, |rng| {
        let parts = ["x", "β", "\r", "\x00", "\u{85}", "\u{2001}", "🦊", "\x7f"];
        let evidence = Value::string(
            (0..rng.pick(400))
                .map(|_| parts[rng.pick(parts.len())])
                .collect::<String>(),
        );
        let state = if rng.pick(4) == 0 {
            noise(rng)
        } else {
            text(status)
        };
        stages(report(state, noise(rng), evidence), fallback.clone())
    }) {
        let result = activity::review_consistency(&input);
        oracle.check("_review_consistency", vec![input], Ok(result));
    }
}

#[test]
// activity.py: def current_run_evidence(evidence, now)
fn inventory_freshness_and_completeness() {
    let mut oracle = Oracle::new();
    let n = Value::integer;
    let sample = |timestamp, complete, running, queued, unresolved| {
        Value::object(vec![
            ("observedAt", timestamp),
            ("complete", complete),
            (
                "counts",
                Value::object(vec![
                    ("running", running),
                    ("queued", queued),
                    ("unresolved", unresolved),
                ]),
            ),
        ])
    };
    let fresh = |running, queued| sample(n(100), Bool(true), running, queued, n(0));
    let at = |stamp| sample(stamp, Bool(true), n(3), n(2), n(0));
    let fixed = [
        Null,
        Value::object(vec![("observedAt", n(100))]),
        at(Bool(true)),
        at(n(97)),
        at(Float(96.99999)),
        at(n(101)),
        at(Float(101.00001)),
        fresh(n(0), n(0)),
        fresh(n(MAX), n(0)),
        fresh(n(MAX), n(1)),
        fresh(n(-1), n(1)),
        fresh(n(0), Float(0.0)),
        sample(n(100), Bool(false), n(1), n(2), n(0)),
        sample(n(100), n(1), n(1), n(2), n(0)),
        sample(n(100), Bool(true), n(1), n(2), n(1)),
        sample(n(100), Bool(true), n(1), n(2), Bool(false)),
    ];
    for input in cases(fixed, |rng| {
        let running = n(rng.pick(100) as i128);
        let queued = n(rng.pick(100) as i128);
        match rng.pick(6) {
            0 => fresh(running, queued),
            1 => at(Float(96.0 + rng.pick(6000) as f64 / 1000.0)),
            2 => at(noise(rng)),
            3 => fresh(noise(rng), queued),
            4 => sample(n(100), noise(rng), running, queued, n(0)),
            _ => sample(n(100), Bool(true), running, queued, noise(rng)),
        }
    }) {
        let result = activity::current_run_evidence(&input, 100.0);
        oracle.check(
            "current_run_evidence",
            vec![input, Float(100.0)],
            Ok(result),
        );
    }
}

#[test]
// activity.py: def _observed_live(observed)
fn verified_liveness() {
    let mut oracle = Oracle::new();
    let observed = |live, state| Value::object(vec![("live", live), ("state", state)]);
    let state = |name| observed(Bool(true), Value::string(name));
    let running = Value::string("running");
    let fixed = [
        Null,
        Value::object(vec![]),
        Value::object(vec![("live", Bool(true))]),
        Value::object(vec![("state", running.clone())]),
        state("running"),
        state("waiting"),
        state("admitting"),
        state("queued"),
        state("changing"),
        state("RUNNING"),
        state("running\n"),
        observed(Bool(false), running.clone()),
        observed(Value::integer(1), running.clone()),
        observed(Null, running),
        observed(Bool(true), Null),
        observed(Bool(true), Array(vec![])),
    ];
    for input in cases(fixed, |rng| {
        let phase = ["running", "waiting", "admitting", "unknown"][rng.pick(4)];
        match rng.pick(3) {
            0 => state(phase),
            1 => observed(noise(rng), Value::string(phase)),
            _ => observed(Bool(true), noise(rng)),
        }
    }) {
        let result = activity::observed_live(&input);
        oracle.check("_observed_live", vec![input], Ok(Bool(result)));
    }
}
