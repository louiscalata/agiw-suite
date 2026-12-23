pub mod suite_oracle;
mod telemetry_router_fixture;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::telemetry_pipeline::pipeline;
use std::fs;
use suite_oracle::{corpus, Oracle};
use telemetry_router_fixture::{compare, initialize, router, row, sample, without, write, NOW};

// telemetry.py: def _pipeline(now, router=None)
fn check(oracle: &mut Oracle, observation: Value) {
    check_at(oracle, observation, NOW)
}

// telemetry.py: def _pipeline(now, router=None)
fn check_at(oracle: &mut Oracle, observation: Value, now: f64) {
    let mut delays = vec![];
    let result = sample(
        &oracle.home,
        &mut |seconds| delays.push(Float(seconds)),
        |context| pipeline(context, &oracle.home, now, Some(&observation)),
    );
    let case = Value::object(vec![("now", Float(now)), ("router", observation)]);
    compare(
        &case,
        result.map(|(view, source)| Array(vec![view, source, Array(delays)])),
        &oracle.ask(&case),
    );
}

// telemetry.py: def _pipeline_primary(pipeline, source, router, primary, now)
fn checkpoint(live: bool, stage: &str, recorded: Value, recovery: Value) -> Value {
    let mut primary = row("running", live);
    primary.set("recordedUnix", recorded.clone());
    primary.set(
        "_record",
        Value::object(vec![
            ("runId", s("run.A")),
            ("stage", s(stage)),
            ("startedUnix", Float(NOW - 12.75)),
            (
                "checkpoint",
                Value::object(vec![
                    ("recordedUnix", recorded),
                    (
                        "evidence",
                        Value::object(vec![("recoveryRequired", recovery)]),
                    ),
                ]),
            ),
        ]),
    );
    primary
}

#[test]
// telemetry.py: def _pipeline_primary(pipeline, source, router, primary, now)
fn checkpoints_and_listing() {
    let mut oracle = Oracle::new(include_str!("telemetry_pipeline.pyfragment"));
    check(&mut oracle, Null);
    check(&mut oracle, router(Null, vec![]));
    initialize(&oracle.home);
    check(&mut oracle, Null);
    check(&mut oracle, router(Null, vec![]));
    let mut obs = router(Null, vec![]);
    obs.set("truncated", Bool(true));
    check(&mut oracle, obs.clone());
    obs.set("error", s("listing failed"));
    check(&mut oracle, obs.clone());
    obs.set("install", Value::object(vec![("inProgress", Bool(true))]));
    check(&mut oracle, obs);
    for live in [false, true] {
        for stage in ["checks", "other", "0invalid", "bad stage", ""] {
            for age in [
                Null,
                Bool(false),
                Float(NOW + 1.0),
                Float(NOW - 300.0),
                Float(NOW - 300.0006),
            ] {
                let primary = checkpoint(live, stage, age, Bool(true));
                check(&mut oracle, router(primary.clone(), vec![primary]));
            }
        }
        for state in ["running", "waiting", "admitting"] {
            let mut listed = row(state, live);
            check(&mut oracle, router(listed.clone(), vec![listed.clone()]));
            listed.set("readable", Bool(false));
            check(&mut oracle, router(listed, vec![]));
        }
    }
    for id in ["", "bad/id", "_invalid", "a:1-b.c", &"x".repeat(81)] {
        let mut primary = row("running", true);
        primary.set("_record", Value::object(vec![("runId", s(id))]));
        check(&mut oracle, router(primary, vec![]));
    }
}

#[test]
// telemetry.py: def _pipeline(now, router=None)
fn marker_and_retry() {
    let mut oracle = Oracle::new(include_str!("telemetry_pipeline.pyfragment"));
    initialize(&oracle.home);
    let path = oracle.home.join(".local/state/codemode-nisi/pending.json");
    let mut marker = Value::object(vec![
        ("kind", s("codemode.nisi.pending.v1")),
        ("input_sha256", s("a".repeat(64))),
        ("started_unix", Float(NOW - 60.5)),
    ]);
    let mut obs = router(row("running", true), vec![row("running", true)]);
    write(&path, &json::dumps(&marker, json::DUMPS_COMPACT));
    check(&mut oracle, obs.clone());
    let mut legacy = row("running", false);
    legacy.set("layout", s("legacy"));
    let legacy = router(legacy, vec![]);
    check(&mut oracle, legacy.clone());
    // A legacy primary without a record stays unknown. Also exercise a live checkpoint.
    let mut live = checkpoint(true, "checks", Float(NOW - 1.0), Bool(false));
    live.set("layout", s("legacy"));
    let live = router(live.clone(), vec![live]);
    check(&mut oracle, live.clone());
    let mut extra = marker.clone();
    extra.set("extra", Value::integer(1));
    let mut bad_digest = marker.clone();
    bad_digest.set("input_sha256", s("A".repeat(64)));
    for malformed in [Object(vec![]), extra, bad_digest] {
        write(&path, &json::dumps(&malformed, json::DUMPS_COMPACT));
        check(&mut oracle, legacy.clone());
        check(&mut oracle, live.clone());
    }
    for id in ["run.A.review", "run.A.jev.review", "other.draft"] {
        marker.set("runId", s(id));
        marker.set("operation", s("review"));
        write(&path, &json::dumps(&marker, json::DUMPS_COMPACT));
        check(&mut oracle, obs.clone());
        check(&mut oracle, router(Null, vec![]));
        check(
            &mut oracle,
            router(row("waiting", true), vec![row("waiting", true)]),
        );
    }
    marker.set("started_unix", Float(-1.0e308));
    write(&path, &json::dumps(&marker, json::DUMPS_COMPACT));
    check_at(&mut oracle, router(Null, vec![]), 1.0e308);
    let (mut rng, count) = corpus(32);
    for _ in 0..count {
        marker.set("started_unix", Float(NOW + 10.0 - rng.below(24) as f64));
        marker.set(
            "runId",
            s(["run.A.draft", "run.A.mac-return", "run.Ax.answer", "run.A"][rng.below(4)]),
        );
        marker.set(
            "operation",
            [s("draft"), s("review"), Null, s("other")][rng.below(4)].clone(),
        );
        write(&path, &json::dumps(&marker, json::DUMPS_COMPACT));
        check(&mut oracle, obs.clone());
    }
    fs::hard_link(&path, oracle.home.join("second-link")).unwrap();
    check(&mut oracle, obs.clone());
    fs::remove_file(&path).unwrap();
    for raw in ["{", "[]", "{}", &" ".repeat(4097)] {
        write(&path, raw);
        check(&mut oracle, obs.clone());
    }
    obs.set("rows", Array(vec![row("running", true); 9]));
    check(&mut oracle, obs);
}

#[test]
// telemetry.py: def _pipeline(now, router=None)
fn malformed_and_fuzzed_rows() {
    let mut oracle = Oracle::new(include_str!("telemetry_pipeline.pyfragment"));
    initialize(&oracle.home);
    for bad in [
        s("bad"),
        Value::integer(4),
        Array(vec![]),
        Object(vec![]),
        Null,
    ] {
        let mut obs = router(bad.clone(), vec![]);
        check(&mut oracle, obs.clone());
        obs.set("rows", bad.clone());
        check(&mut oracle, obs);
        check(&mut oracle, router(Null, vec![bad.clone()]));
        let mut queued = row("waiting", true);
        queued.set("note", bad);
        check(&mut oracle, router(queued.clone(), vec![]));
        check(&mut oracle, router(queued.clone(), vec![queued]));
    }
    let mut malformed = row("waiting", true);
    malformed.set("note", s("bad"));
    check(&mut oracle, router(Null, vec![malformed.clone(), Null]));
    check(
        &mut oracle,
        router(Null, vec![without(malformed, "recordedUnix")]),
    );
    let (mut rng, count) = corpus(96);
    let fields = [
        "valid",
        "note",
        "runId",
        "layout",
        "state",
        "live",
        "recordedUnix",
        "_record",
        "host",
        "stage",
    ];
    for _ in 0..count {
        let age = rng.below(500_000) as f64 / 1000.0 - 10.0;
        let mut primary = checkpoint(
            rng.below(2) == 0,
            ["checks", "unknown", "backend_draft"][rng.below(3)],
            Float(NOW - age),
            [Bool(true), Bool(false), Value::integer(1)][rng.below(3)].clone(),
        );
        let field = fields[rng.below(fields.len())];
        match rng.below(7) {
            0 => primary = without(primary, field),
            1 => primary.set(field, Array(vec![Null])),
            2 => primary.set(field, Null),
            3 => primary.set("state", s("waiting")),
            4 => primary.set("valid", Bool(false)),
            _ => (),
        }
        let rows = vec![primary.clone(); rng.below(11)];
        let mut obs = router(primary, rows);
        match rng.below(10) {
            0 => obs.set("truncated", s("yes")),
            1 => obs = without(obs, "primary"),
            2 => obs.set("install", Array(vec![])),
            _ => (),
        }
        check(&mut oracle, obs);
    }
}
