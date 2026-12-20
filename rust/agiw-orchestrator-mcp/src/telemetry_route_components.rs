use crate::eci_fast_check::values::{get, s};
use crate::eci_tuning::ordered;
use crate::inference_stats::{items_match, record, required, type_name, StatsError};
use crate::json::PyStr;
use crate::json::Value::{self, Bool, Float, Null, Object};
use crate::mem_guard_common::py_unicode;
use crate::py_int::PyInt;
use crate::telemetry_router_projection::{hashable, ProjectionError};
use std::cmp::Ordering;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const DEFAULT_ROUTE_MODEL: &str = "google/gemma-4-26b-a4b-qat";

pub struct RouteContext<'a> {
    pub jev_opt_in: &'a Path,
    pub uid: u32,
    pub inventory_complete: bool,
    pub models_complete: bool,
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn loaded_pair(models: &Value) -> Result<Vec<&Value>, ProjectionError> {
    let Object(rows) = models else {
        return Err(StatsError::AttributeError(format!(
            "'{}' object has no attribute 'values'",
            type_name(models)
        ))
        .into());
    };
    let mut loaded = Vec::new();
    for (_, row) in rows {
        record(row)?;
        if get(row, "loaded") != &Bool(true) || get(row, "representedByInstances").truthy() {
            continue;
        }
        let key = row.get("modelKey").filter(|key| key.truthy());
        if py_unicode(key.or_else(|| row.get("id")))
            .to_lowercase()
            .contains("embed")
        {
            continue;
        }
        let model = match key {
            Some(key) => key,
            None => required(row, "id")?,
        };
        hashable(model)?;
        loaded.push(model);
    }
    let mut pair: Vec<&Value> = Vec::new();
    for model in loaded {
        if pair.iter().any(|item| items_match(item, model)) {
            continue;
        }
        let mut position = pair.len();
        for (i, item) in pair.iter().enumerate() {
            let comparison = ordered(model, item, "<").map_err(|err| {
                StatsError::TypeError(err.message.as_str().unwrap_or_default().to_owned())
            })?;
            if model.as_str() == Some(DEFAULT_ROUTE_MODEL)
                || (item.as_str() != Some(DEFAULT_ROUTE_MODEL)
                    && comparison == Some(Ordering::Less))
            {
                position = i;
                break;
            }
        }
        pair.insert(position, model);
        pair.truncate(2);
    }
    Ok(pair)
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
fn nisi_component(
    pipeline: &Value,
    pins: &Value,
    loaded: &[&Value],
    complete: bool,
) -> Result<Value, StatsError> {
    record(pipeline)?;
    let mut component = Value::object(vec![("id", s("nisi")), ("label", s("Nisi route adapter"))]);
    let attributed = get(pipeline, "pendingMarkerAttributedTo");
    let (state, detail) = if attributed.truthy() {
        (
            "in-use",
            s(PyStr::from("Nisi call in flight for live route ") + &py_unicode(Some(attributed))),
        )
    } else if get(pipeline, "pendingMarkerObserved").truthy()
        || get(pipeline, "pendingMarkerUnreadable").truthy()
    {
        (
            "unresolved",
            s("Nisi pending marker present; the owner must recover it"),
        )
    } else {
        record(pins)?;
        let binding = get(pins, "hostBinding").as_str();
        if get(pins, "runtimeIntegrity").as_str() == Some("VERIFIED") && binding == Some("VERIFIED")
        {
            match loaded {
                _ if !complete => ("unknown", s("v0.2 pins verified; loaded models unknown")),
                [] => ("partial", s("v0.2 pins verified; no local model is loaded")),
                [model] => (
                    "partial",
                    s(PyStr::from("v0.2 pins verified; only ")
                        + &py_unicode(Some(model))
                        + " is loaded, so Mac edit routes need a second model"),
                ),
                [author, reviewer, ..] => {
                    let name = py_unicode(Some(author));
                    let detail = PyStr::from("v0.2 pins verified; edit pair ")
                        + &name
                        + " (author) + "
                        + &py_unicode(Some(reviewer))
                        + " (reviewer); chat "
                        + &name;
                    component.set("state", s("ready"));
                    component.set("detail", s(detail));
                    component.set("authorModel", (*author).clone());
                    component.set("reviewerModel", (*reviewer).clone());
                    return Ok(component);
                }
            }
        } else if binding == Some("DRIFT") {
            (
                "needs-action",
                s("Nisi Inference host binding drifted since activation"),
            )
        } else {
            ("unknown", s("Nisi Inference runtime evidence unavailable"))
        }
    };
    component.set("state", s(state));
    component.set("detail", detail);
    Ok(component)
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
pub fn route_components(
    context: &RouteContext<'_>,
    pipeline: &Value,
    nisi_v02: &Value,
    models_by_id: &Value,
    judgment: (Option<f64>, Option<String>),
) -> Result<Vec<Value>, ProjectionError> {
    route_components_with(context, pipeline, nisi_v02, models_by_id, || judgment)
}

// telemetry.py: def _route_components(pipeline, nisi_v02, models_by_id, now, inventory_complete=False, *, models_complete=True)
pub(crate) fn route_components_with(
    context: &RouteContext<'_>,
    pipeline: &Value,
    nisi_v02: &Value,
    models_by_id: &Value,
    judgment: impl FnOnce() -> (Option<f64>, Option<String>),
) -> Result<Vec<Value>, ProjectionError> {
    let loaded = loaded_pair(models_by_id)?;
    let nisi = nisi_component(
        pipeline,
        nisi_v02,
        &loaded,
        context.inventory_complete && context.models_complete,
    )?;
    let configured = std::fs::symlink_metadata(context.jev_opt_in)
        .is_ok_and(|info| info.is_file() && info.uid() == context.uid && info.mode() & 0o077 == 0);
    let (state, description) = if configured {
        ("configured", "Opted in (key file present, not read)")
    } else {
        ("unavailable", "No private Jev opt-in file")
    };
    let (age, model) = judgment();
    let mut detail = description.to_owned();
    if let Some(seconds) = age {
        if !seconds.is_finite() {
            return Err(
                StatsError::ValueError("cannot convert float NaN to integer".into()).into(),
            );
        }
        let remainder = seconds % 60.0;
        let quotient = (seconds - remainder) / 60.0 - f64::from(remainder < 0.0);
        let minutes = PyInt::from_f64(quotient.round()).lexeme();
        detail.push_str(&format!("; last judged a route {minutes} min ago"));
        if let Some(model) = model.filter(|name| !name.is_empty()) {
            detail.push_str(&format!(" ({model})"));
        }
    } else {
        detail.push_str("; no archived Jev judgment yet");
    }
    let jev = Value::object(vec![
        ("id", s("jev")),
        ("label", s("Jev")),
        ("state", s(state)),
        ("detail", s(detail)),
        ("lastJudgedAgeSeconds", age.map_or(Null, Float)),
    ]);
    Ok(vec![nisi, jev])
}
