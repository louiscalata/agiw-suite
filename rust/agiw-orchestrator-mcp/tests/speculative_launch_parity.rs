mod fuzz_support;
mod observer_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::model_control::{ControlError, DraftRunner, Outcome};
use agiw_orchestrator_mcp::speculative_launch as launch;
use fuzz_support::{soup, XorShift64Star};
use std::sync::{Arc, Mutex};
use Value::{Array, Bool, Float, Null};

const CONFIGS: [&str; 9] = [
    r#"{"enabled":true,"backend":"llama.cpp","modelPath":"file","modelKey":"key","nMax":"32\ud800"}"#,
    "null",
    "[]",
    "{}",
    r#"{"enabled":false,"backend":"lmstudio-dflash"}"#,
    r#"{"enabled":true,"backend":"llama.cpp","modelPath":"file","modelKey":"key","type":"draft-dflash","nMax":32,"nMin":1,"deviceDraft":"cpu","threadsDraft":4,"gpuLayersDraft":0}"#,
    r#"{"enabled":true,"backend":"lmstudio-dflash","modelPath":"file","modelKey":"key","type":"draft-simple"}"#,
    r#"{"enabled":true,"backend":"lmstudio-dflash","modelPath":"file"}"#,
    r#"{"enabled":true,"backend":"lmstudio-dflash"}"#,
];
const ACTIONS: [&str; 4] = ["load", "unload", "", "other"];
const RUNNERS: [&str; 3] = ["", "fail", "ok"];

// speculative_launch.py: def load_with_optional_draft(action, model_id, effective_config, *, run_plain, run_dflash=None)
fn result(value: Outcome<Value>) -> Value {
    match value {
        Ok(value) => Array(vec![s("ok"), value]),
        Err(error) => Array(vec![s(error.code()), Value::string(error.message)]),
    }
}

// speculative_launch.py: def load_with_optional_draft(action, model_id, effective_config, *, run_plain, run_dflash=None)
fn case(
    action: &str,
    model: &str,
    config: Value,
    runner: &str,
    fail_plain: bool,
) -> (Value, Value) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let plain = |action: &str, model: &str| {
        calls
            .lock()
            .unwrap()
            .push(Array(vec![s("plain"), s(action), s(model)]));
        if fail_plain {
            Err(ControlError::exception("RuntimeError", "plain failed"))
        } else {
            Ok(())
        }
    };
    let draft_calls = Arc::clone(&calls);
    let fail_draft = runner == "fail";
    let draft = move |action: &str, model: &str, fields: &Value| {
        draft_calls.lock().unwrap().push(Array(vec![
            s("draft"),
            s(action),
            s(model),
            fields.clone(),
        ]));
        if fail_draft {
            Err(ControlError::exception("ValueError", "draft failed"))
        } else {
            Ok(())
        }
    };
    let run = (!runner.is_empty()).then_some(&draft as &DraftRunner);
    let plan = launch::load_with_optional_draft(action, model, &config, plain, run)
        .map(|(mode, reason)| Array(vec![s(mode), reason.map_or(Null, s)]));
    let output = Array(vec![
        result(launch::llama_cpp_draft_args(&config)),
        result(launch::lmstudio_dflash_load_fields(&config)),
        result(plan),
        Array(calls.lock().unwrap().clone()),
        config.clone(),
    ]);
    (
        Array(vec![
            s(action),
            s(model),
            config,
            s(runner),
            Bool(fail_plain),
        ]),
        output,
    )
}

// speculative_launch.py: def llama_cpp_draft_args(effective_config)
fn fuzz_config(rng: &mut XorShift64Star) -> Value {
    let mut config = Value::object(vec![
        (
            "enabled",
            rng.choice(&[Bool(true), Bool(true), Bool(false), Value::integer(1), Null])
                .clone(),
        ),
        (
            "backend",
            s(rng.choice(&[
                "llama.cpp",
                "lmstudio-dflash",
                "llama.cpp",
                "lmstudio-dflash",
                "other",
            ])),
        ),
        (
            "type",
            s(rng.choice(&["draft-simple", "draft-dflash", "other"])),
        ),
    ]);
    for key in [
        "modelKey",
        "modelPath",
        "nMax",
        "nMin",
        "type",
        "deviceDraft",
        "gpuLayersDraft",
        "threadsDraft",
    ] {
        if rng.below(2) == 0 {
            continue;
        }
        let text = Value::string(soup(rng, 5));
        let value = rng
            .choice(&[
                text,
                Null,
                Bool(false),
                Array(vec![s("nested")]),
                Float(-0.0),
                Value::integer(0),
                Value::integer(18),
            ])
            .clone();
        config.set(key, value);
    }
    config
}

#[test]
// speculative_launch.py: def load_with_optional_draft(action, model_id, effective_config, *, run_plain, run_dflash=None)
fn flags_fields_and_callback_order_match_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_C103, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse::<usize>().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    for text in CONFIGS {
        let Parsed::Value(config) = json::loads(text, json::LOADS) else {
            panic!("fixture")
        };
        for action in ACTIONS {
            for runner in RUNNERS {
                for fail in [false, true] {
                    cases.push(case(action, "model", config.clone(), runner, fail));
                }
            }
        }
    }
    for _ in 0..count {
        let config = fuzz_config(&mut rng);
        let model = soup(&mut rng, 5);
        let action = if rng.below(3) == 0 {
            *rng.choice(&ACTIONS)
        } else {
            "load"
        };
        cases.push(case(
            action,
            &model,
            config,
            rng.choice(&RUNNERS),
            rng.below(2) == 0,
        ));
    }
    observer_oracle::compare(include_str!("speculative_launch.pyfragment"), &cases);
}
