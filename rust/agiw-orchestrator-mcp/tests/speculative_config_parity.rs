mod fuzz_support;
mod observer_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{get, s};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::model_control::Outcome;
use agiw_orchestrator_mcp::speculative_config as config;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

const FIXED: [&str; 43] = [
    "null",
    "true",
    "42",
    "1.25",
    "[]",
    r#""abc""#,
    "[7]",
    "[[1]]",
    r#"[["enabled",true],["enabled",false]]"#,
    "[[{},4]]",
    "[[1,true],[true,2],[1.0,3],[null,0]]",
    "{}",
    r#"{"enabled":null}"#,
    r#"{"enabled":1}"#,
    r#"{"enabled":true}"#,
    r#"{"enabled":true,"backend":"llama.cpp"}"#,
    r#"{"enabled":true,"backend":"llama.cpp","modelKey":"a","modelPath":"b"}"#,
    r#"{"enabled":true,"backend":"llama.cpp","modelPath":"b"}"#,
    r#"{"enabled":true,"backend":"lmstudio-dflash","type":"draft-simple","modelKey":"a","nMax":32,"nMin":1,"deviceDraft":"cpu","threadsDraft":1,"gpuLayersDraft":0,"fallback":"plain"}"#,
    r#"{"backend":[]}"#,
    r#"{"backend":"other"}"#,
    r#"{"type":{}}"#,
    r#"{"type":false}"#,
    r#"{"modelKey":""}"#,
    r#"{"modelPath":false}"#,
    r#"{"nMax":33}"#,
    r#"{"nMin":true}"#,
    r#"{"nMin":0}"#,
    r#"{"nMin":1.0}"#,
    r#"{"nMin":2,"nMax":1}"#,
    r#"{"deviceDraft":1}"#,
    r#"{"threadsDraft":0}"#,
    r#"{"threadsDraft":99999999999999999999999999999999999999999999999}"#,
    r#"{"gpuLayersDraft":-1}"#,
    r#"{"fallback":"other"}"#,
    r#"{"enabled":false,"nMax":"16"}"#,
    r#"{"invalid":true,"missing'":null}"#,
    r#"{"modelPath":null,"fallback":null}"#,
    r#"{"type":"draft-dflash","gpuLayersDraft":null}"#,
    r#"{"deviceDraft":" ","modelKey":"\n"}"#,
    r#"["\ud800x"]"#,
    r#"["\udfff"]"#,
    r#"{"\ud800":1}"#,
];

// speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
fn result(value: Outcome<Value>) -> Value {
    match value {
        Ok(value) => Array(vec![s("ok"), value]),
        Err(error) => Array(vec![s(error.code()), Value::string(error.message)]),
    }
}

// speculative_config.py: def resolve_lane_speculative(machine, lane)
fn case(input: Value) -> (Value, Value) {
    let Array(values) = &input else {
        unreachable!()
    };
    let [spec, id, lane_id, machine, lane, present, compatible, error] = values.as_slice() else {
        unreachable!()
    };
    let fields = config::validate_speculative_fields(spec, id, lane_id).map(
        |(enabled, backend, key, path)| {
            Array(vec![
                Bool(enabled),
                backend.clone(),
                key.clone(),
                path.clone(),
            ])
        },
    );
    let effective =
        config::effective_speculative(get(machine, "speculative"), get(lane, "speculative"));
    let plan = config::resolve_speculative_plan(spec, present, compatible, error)
        .map(|(mode, reason)| Array(vec![s(mode), reason.map_or(Null, s)]));
    let answers = Array(vec![
        result(Err(config::invalid_spec(id, "x", spec, "invalid", lane_id))),
        result(
            config::validate_enum_field(
                spec,
                id,
                lane_id,
                "backend",
                &["lmstudio-dflash", "llama.cpp"],
            )
            .cloned(),
        ),
        result(config::validate_nonempty_string(spec, id, lane_id, "modelKey").cloned()),
        result(
            config::validate_bounded_int(spec, id, lane_id, "nMin", 1, 32)
                .map(|v| v.map_or(Null, Value::integer)),
        ),
        result(fields),
        result(config::validate_speculative(spec, id, lane_id).cloned()),
        result(Ok(effective.clone())),
        result(config::normalize_speculative(spec)),
        result(config::resolve_lane_speculative(machine, lane)),
        result(plan),
        spec.clone(),
    ]);
    (input, answers)
}

// speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
fn fuzz_spec(rng: &mut XorShift64Star) -> Value {
    let mut value = Value::object(vec![
        ("enabled", Bool(rng.below(4) != 0)),
        ("backend", s(rng.choice(&["llama.cpp", "lmstudio-dflash"]))),
        ("modelKey", s("draft")),
    ]);
    for _ in 0..rng.below(5) {
        let field = *rng.choice(&[
            "enabled",
            "backend",
            "type",
            "modelKey",
            "modelPath",
            "nMax",
            "nMin",
            "deviceDraft",
            "threadsDraft",
            "gpuLayersDraft",
            "fallback",
            "unknown",
        ]);
        let item = rng
            .choice(&[
                Null,
                Bool(false),
                Bool(true),
                Float(1.0),
                Value::integer(-1),
                Value::integer(0),
                Value::integer(1),
                Value::integer(32),
                Value::integer(33),
                s(""),
                Array(vec![s("z")]),
                Value::object(vec![("a", Null)]),
                s("draft-simple"),
                s("plain"),
            ])
            .clone();
        if rng.below(3) == 0 {
            value.set(field, Value::string(soup(rng, 4)));
        } else {
            value.set(field, item);
        }
    }
    value
}

#[test]
// speculative_config.py: def validate_speculative(spec, machine_id, lane_id=None)
fn configuration_matches_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    for index in 0..FIXED.len() + count {
        let spec = if let Some(text) = FIXED.get(index) {
            let Parsed::Value(value) = json::loads(text, json::LOADS) else {
                panic!("fixture")
            };
            value
        } else {
            fuzz_spec(&mut rng)
        };
        let id = Value::string(soup(&mut rng, 4));
        let lane_id = if rng.below(2) == 0 {
            Null
        } else {
            Value::string(soup(&mut rng, 5))
        };
        let machine = Value::object(vec![("speculative", fuzz_spec(&mut rng))]);
        let lane = rng
            .choice(&[
                Null,
                s("lane"),
                Value::object(vec![]),
                Value::object(vec![("speculative", spec.clone())]),
            ])
            .clone();
        let mut check = || {
            rng.choice(&[Null, Bool(false), Bool(true), Value::integer(0), s("error")])
                .clone()
        };
        cases.push(case(Array(vec![
            spec,
            id,
            lane_id,
            machine,
            lane,
            check(),
            check(),
            check(),
        ])));
    }
    observer_oracle::compare(include_str!("speculative_config.pyfragment"), &cases);
}
