use crate::eci_fast_check::values::{get, s};
use crate::json::Value;
use crate::mem_guard_common::py_unicode;
use crate::model_control::{draft_fields, DraftRunner, Outcome};
use crate::speculative_config::{resolve_speculative_plan, Plan};
use Value::{Array, Null};

// speculative_launch.py: def llama_cpp_draft_args(effective_config)
pub fn llama_cpp_draft_args(effective_config: &Value) -> Outcome<Value> {
    let (mode, _) = resolve_speculative_plan(effective_config, &Null, &Null, &Null)?;
    if mode != "speculative" || get(effective_config, "backend") != &s("llama.cpp") {
        return Ok(Array(vec![]));
    }
    let mut args = Vec::new();
    if let Some(model) = ["modelPath", "modelKey"]
        .into_iter()
        .map(|key| get(effective_config, key))
        .find(|value| value.truthy())
    {
        args.extend([s("--spec-draft-model"), model.clone()]);
    }
    for (key, flag, stringify) in [
        ("nMax", "--spec-draft-n-max", true),
        ("nMin", "--spec-draft-n-min", true),
        ("type", "--spec-type", false),
        ("deviceDraft", "--spec-draft-device", false),
        ("gpuLayersDraft", "--spec-draft-ngl", true),
    ] {
        let value = get(effective_config, key);
        if value != &Null {
            args.push(s(flag));
            args.push(if stringify {
                Value::string(py_unicode(Some(value)))
            } else {
                value.clone()
            });
        }
    }
    Ok(Array(args))
}

// speculative_launch.py: def lmstudio_dflash_load_fields(effective_config)
pub fn lmstudio_dflash_load_fields(effective_config: &Value) -> Outcome<Value> {
    let (mode, _) = resolve_speculative_plan(effective_config, &Null, &Null, &Null)?;
    if mode == "speculative" && get(effective_config, "backend") == &s("lmstudio-dflash") {
        Ok(draft_fields(effective_config))
    } else {
        Ok(Array(vec![]))
    }
}

// speculative_launch.py: def load_with_optional_draft(action, model_id, effective_config, *, run_plain, run_dflash=None)
pub fn load_with_optional_draft(
    action: &str,
    model_id: &str,
    effective_config: &Value,
    run_plain: impl FnOnce(&str, &str) -> Outcome<()>,
    run_dflash: Option<&DraftRunner>,
) -> Outcome<Plan> {
    if action == "load" {
        let fields = lmstudio_dflash_load_fields(effective_config)?;
        if fields.truthy() {
            if run_dflash.is_some_and(|run| run(action, model_id, &fields).is_ok()) {
                return Ok(("dflash", None));
            }
            run_plain(action, model_id)?;
            return Ok(("plain", Some("load_failure")));
        }
    }
    run_plain(action, model_id)?;
    Ok(("plain", None))
}
