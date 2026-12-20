pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::telemetry_route_components::{route_components, RouteContext};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use suite_oracle::{corpus, Oracle};

const DEFAULT: &str = "google/gemma-4-26b-a4b-qat";

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn model(id: Value) -> Value {
    Value::object(vec![("id", id), ("loaded", Bool(true))])
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn models(rows: Vec<Value>) -> Value {
    Object(
        rows.into_iter()
            .enumerate()
            .map(|(index, row)| (index.to_string().into(), row))
            .collect(),
    )
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn verified() -> Value {
    Value::object(vec![
        ("runtimeIntegrity", s("VERIFIED")),
        ("hostBinding", s("VERIFIED")),
    ])
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn check(
    oracle: &mut Oracle,
    pipeline: Value,
    pins: Value,
    models: Value,
    complete: (bool, bool),
    judgment: (Option<f64>, Option<&str>),
) {
    let context = RouteContext {
        jev_opt_in: &oracle.home.join("opt-in"),
        uid: oracle.home.metadata().unwrap().uid(),
        inventory_complete: complete.0,
        models_complete: complete.1,
    };
    let actual = match route_components(
        &context,
        &pipeline,
        &pins,
        &models,
        (judgment.0, judgment.1.map(str::to_owned)),
    ) {
        Ok(result) => Value::object(vec![("ok", Array(result))]),
        Err(err) => Value::object(vec![("raised", s(err.code))]),
    };
    let case = Value::object(vec![
        ("pipeline", pipeline),
        ("pins", pins),
        ("models", models),
        ("inventoryComplete", Bool(complete.0)),
        ("modelsComplete", Bool(complete.1)),
        ("age", judgment.0.map_or(Null, Float)),
        ("model", judgment.1.map_or(Null, s)),
    ]);
    let expected = oracle.ask(&case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
        "{case:?}"
    );
}

#[test]
// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn opt_in_and_models() {
    let mut oracle = Oracle::new(include_str!("telemetry_route_components.pyfragment"));
    let path = oracle.home.join("opt-in");
    let sample = |oracle: &mut Oracle| {
        check(
            oracle,
            Object(vec![]),
            verified(),
            models(vec![model(s("z")), model(s("A")), model(s(DEFAULT))]),
            (true, true),
            (Some(120.0), Some("reviewer")),
        );
    };
    sample(&mut oracle);
    fs::write(&path, "").unwrap();
    for mode in [0o600, 0o640, 0o000] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        sample(&mut oracle);
    }
    let target = oracle.home.join("fixture");
    fs::rename(&path, &target).unwrap();
    symlink(&target, &path).unwrap();
    sample(&mut oracle);
    let mut instance = model(s("id"));
    instance.set("modelKey", s("alpha"));
    let mut represented = model(s("beta"));
    represented.set("representedByInstances", Bool(true));
    for rows in [
        vec![],
        vec![
            model(s("EmBeDDing")),
            represented,
            instance,
            model(s("alpha")),
        ],
        vec![model(s("z")), model(s("b")), model(s("a"))],
        vec![model(s("z")), model(s(DEFAULT))],
        vec![
            model(Value::integer(2)),
            model(Bool(true)),
            model(Float(1.0)),
        ],
        vec![model(Null), model(Null)],
        vec![model(s("a")), model(Null)],
    ] {
        for complete in [(true, true), (false, true), (true, false)] {
            check(
                &mut oracle,
                Object(vec![]),
                verified(),
                models(rows.clone()),
                complete,
                (None, None),
            );
        }
    }
}

#[test]
// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn priority_and_bad_rows() {
    let mut oracle = Oracle::new(include_str!("telemetry_route_components.pyfragment"));
    let mut pending = Value::object(vec![("pendingMarkerUnreadable", Bool(true))]);
    for key in ["pendingMarkerObserved", "pendingMarkerAttributedTo"] {
        pending.set(key, s("run.A"));
        check(
            &mut oracle,
            pending.clone(),
            Null,
            Object(vec![]),
            (true, true),
            (Some(59.999), None),
        );
    }
    let missing = Value::object(vec![("loaded", Bool(true))]);
    for bad in [s("row"), Value::integer(7), Array(vec![]), Null] {
        for rows in [
            vec![bad.clone(), missing.clone()],
            vec![missing.clone(), bad.clone()],
            vec![model(s("a")), model(Null), bad.clone()],
            vec![model(Array(vec![])), bad.clone()],
        ] {
            check(
                &mut oracle,
                pending.clone(),
                Null,
                models(rows),
                (true, true),
                (None, None),
            );
        }
        check(
            &mut oracle,
            pending.clone(),
            verified(),
            bad,
            (true, true),
            (None, None),
        );
    }
}

#[test]
// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn fuzz_components() {
    let mut oracle = Oracle::new(include_str!("telemetry_route_components.pyfragment"));
    let (mut rng, count) = corpus(96);
    let names = ["z", "A", "alpha", "EMBED", DEFAULT, "δ", ""];
    for _ in 0..count {
        let mut rows = vec![];
        for _ in 0..rng.below(8) {
            let mut row = model(s(names[rng.below(names.len())]));
            match rng.below(10) {
                0 => row.set("representedByInstances", s("yes")),
                1 => row.set("loaded", Value::integer(1)),
                2 => row.set("modelKey", s(names[rng.below(names.len())])),
                3 => row.set("loaded", Bool(false)),
                4 => row.set("id", Null),
                5 => row = s("bad"),
                _ => (),
            }
            rows.push(row);
        }
        let pipeline = match rng.below(6) {
            0 => Value::object(vec![("pendingMarkerUnreadable", Bool(true))]),
            1 => Value::object(vec![("pendingMarkerAttributedTo", s("run.A"))]),
            2 => Value::object(vec![("pendingMarkerObserved", Bool(true))]),
            _ => Object(vec![]),
        };
        let pins = match rng.below(5) {
            0 => Value::object(vec![("hostBinding", s("DRIFT"))]),
            1 => Object(vec![]),
            _ => verified(),
        };
        check(
            &mut oracle,
            pipeline,
            pins,
            models(rows),
            (rng.below(3) != 0, rng.below(3) != 0),
            (
                Some(rng.below(360_000) as f64 / 1000.0),
                [None, Some(""), Some("model")][rng.below(3)],
            ),
        );
    }
}
