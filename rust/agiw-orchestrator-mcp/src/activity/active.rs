use super::{
    age, client, empty_usage, field, finite, host, missing_get, number, read_actives, require_get,
    run_evidence, string, valid_run_id, valid_stage, ActivityError, CLOCK_SKEW_SECONDS, MAX_AGE,
    RUN_EVIDENCE_MAX_AGE,
};
use crate::inference_stats::type_name;
use crate::json::Value::{self, Array, Bool, Null, Object};
use crate::machine_state::key;
use std::collections::{hash_map::Entry, HashMap};
use std::path::Path;

#[derive(Debug)]
pub struct LiveRow {
    pub run_id: Value,
    pub layout: Value,
    pub row: Value,
}

// activity.py: def _live_rows(now)
pub fn live_rows(
    root: &Path,
    observation: &Value,
    now: f64,
) -> Result<Vec<LiveRow>, ActivityError> {
    live_rows_text(
        &crate::python_str::fsdecode(root.as_os_str()),
        observation,
        now,
    )
}

// activity.py: def _live_rows(now)
pub fn live_rows_text(
    root: &crate::json::PyStr,
    observation: &Value,
    now: f64,
) -> Result<Vec<LiveRow>, ActivityError> {
    if observation.truthy() {
        require_get(observation)?;
    }
    let observed = field(observation, "observedAt");
    if field(observation, "root").as_pystr() != Some(root)
        || !number(observed).is_some_and(|stamp| {
            (-CLOCK_SKEW_SECONDS..=RUN_EVIDENCE_MAX_AGE).contains(&(now - stamp))
        })
    {
        return Ok(Vec::new());
    }
    let rows = match observation.get("rows") {
        None => return Ok(Vec::new()),
        Some(Array(rows)) => rows,
        Some(v @ (Object(_) | Value::String(_))) if !v.truthy() => return Ok(Vec::new()),
        Some(Object(_) | Value::String(_)) => return Err(missing_get(&Value::string(""))),
        Some(v) => {
            return Err(ActivityError {
                code: "TYPEERROR",
                message: format!("'{}' object is not iterable", type_name(v)),
            })
        }
    };
    let mut indices: HashMap<_, usize> = HashMap::new();
    let mut live: Vec<LiveRow> = Vec::new();
    for row in rows {
        require_get(row)?;
        let run_id = field(row, "runId");
        if !run_id.truthy() {
            continue;
        }
        let layout = field(row, "layout");
        let pair = (identity_key(run_id)?, identity_key(layout)?);
        let mut value = row.clone();
        value.set("_observedAt", observed.clone());
        match indices.entry(pair) {
            Entry::Occupied(entry) => live[*entry.get()].row = value,
            Entry::Vacant(entry) => {
                entry.insert(live.len());
                live.push(LiveRow {
                    run_id: run_id.clone(),
                    layout: layout.clone(),
                    row: value,
                });
            }
        }
    }
    Ok(live)
}

// activity.py: def _live_rows(now)
pub(super) fn identity_key(value: &Value) -> Result<crate::machine_state::Key<'_>, ActivityError> {
    key(value).map_err(|code| ActivityError {
        code,
        message: format!("unhashable type: '{}'", type_name(value)),
    })
}

// activity.py: def _observed_live(observed)
pub fn observed_live(observed: &Value) -> bool {
    field(observed, "live") == &Bool(true)
        && matches!(
            string(field(observed, "state")),
            Some("running" | "waiting" | "admitting")
        )
}

fn unverified_legacy(row: &Value) -> bool {
    string(field(row, "layout")) == Some("legacy")
        && string(field(row, "state")) == Some("unverified")
}

// activity.py: def _active_rows(sampled)
fn active_row(
    record: &Value,
    layout: &Value,
    bound: &Value,
    sampled: f64,
    extra: bool,
    changing: bool,
) -> Value {
    let live = observed_live(bound);
    let note = string(layout) == Some("note");
    let recorded = if note {
        field(field(record, "note"), "sinceUnix")
    } else if extra {
        let stamp = field(record, "recordedUnix");
        if finite(stamp) {
            stamp
        } else {
            field(record, "startedUnix")
        }
    } else {
        field(field(record, "checkpoint"), "recordedUnix")
    };
    let stage = string(field(record, "stage"))
        .filter(|s| !note && valid_stage(s))
        .map_or(Null, Value::string);
    let mut elapsed = age(recorded, sampled);
    let (status, activity) = if live {
        if !extra && elapsed == Null && recorded == &Null {
            elapsed = age(field(bound, "startedUnix"), sampled);
        }
        let state = string(field(bound, "state")).expect("live state");
        (
            state,
            if state == "running" {
                "running"
            } else {
                "queued"
            },
        )
    } else if unverified_legacy(bound) {
        ("unverified", "unknown")
    } else if changing {
        ("changing", "unknown")
    } else if field(record, "_unreadable").truthy() {
        ("unreadable", "unknown")
    } else if number(&elapsed).is_none_or(|v| v > MAX_AGE) {
        ("stale", "unknown")
    } else {
        ("unresolved", "unknown")
    };
    let row = Value::object(vec![
        ("runId", field(record, "runId").clone()),
        ("stage", stage),
        ("status", Value::string(status)),
        (
            "recordedAt",
            if finite(recorded) {
                recorded.clone()
            } else {
                Null
            },
        ),
        ("ageSeconds", elapsed),
        ("activity", Value::string(activity)),
        ("layout", layout.clone()),
        (
            "livenessObservedAt",
            if live {
                field(bound, "_observedAt").clone()
            } else {
                Null
            },
        ),
        ("client", client(field(bound, "client"))),
        ("host", host(field(bound, "host"))),
        ("calls", Array(Vec::new())),
        ("usage", empty_usage()),
    ]);
    run_evidence(row, field(record, "inputSha256")).expect("active row has no calls")
}

// activity.py: def _active_rows(sampled)
pub fn active_rows(
    root: &Path,
    observation: &Value,
    sampled: f64,
) -> Result<(Vec<Value>, bool, &'static str), ActivityError> {
    active_rows_with_observation(root, || observation, sampled)
}

// activity.py: def _active_rows(sampled)
pub(crate) fn active_rows_with_observation<T: std::borrow::Borrow<Value>>(
    root: &Path,
    observation: impl FnOnce() -> T,
    sampled: f64,
) -> Result<(Vec<Value>, bool, &'static str), ActivityError> {
    let (records, problem, listing) = read_actives(root);
    let live = live_rows(root, observation().borrow(), sampled)?;
    let mut rows = Vec::new();
    for record in &records {
        let layout = field(record, "_layout");
        let observed = live
            .iter()
            .find(|o| &o.run_id == field(record, "runId") && &o.layout == layout)
            .map(|o| &o.row)
            .unwrap_or(const { &Null });
        let changing = !field(observed, "live").truthy()
            && string(field(observed, "state")) == Some("changing");
        let bound = if !field(record, "_unreadable").truthy()
            && observed.get("inputSha256") == record.get("inputSha256")
        {
            observed
        } else {
            &Null
        };
        rows.push(active_row(record, layout, bound, sampled, false, changing));
    }
    for entry in &live {
        let observed = &entry.row;
        let layout = &entry.layout;
        let Some(run_id) = string(&entry.run_id).filter(|s| valid_run_id(s)) else {
            continue;
        };
        if !(observed_live(observed) || unverified_legacy(observed))
            || records
                .iter()
                .any(|r| r.get("runId") == observed.get("runId") && field(r, "_layout") == layout)
        {
            continue;
        }
        let exists = match string(layout) {
            Some("note") => true,
            Some("legacy") => {
                super::read_retry(&root.join("active.json"))
                    .1
                    .is_some_and(|legacy| {
                        legacy.get("runId") == observed.get("runId")
                            && legacy.get("inputSha256") == observed.get("inputSha256")
                            && crate::telemetry::valid_active_route(&legacy, false).is_some()
                    })
            }
            Some("per-run") => root
                .join("active")
                .join(format!("{run_id}.json"))
                .symlink_metadata()
                .is_ok(),
            _ => false,
        };
        if exists {
            rows.push(active_row(observed, layout, observed, sampled, true, false));
        }
    }
    let priority = |r: &Value| {
        (
            string(field(r, "activity")) != Some("unknown"),
            number(field(r, "recordedAt")).unwrap_or(0.0),
        )
    };
    rows.sort_by(|a, b| priority(b).partial_cmp(&priority(a)).expect("finite time"));
    Ok((rows, problem, listing))
}

#[test]
// activity.py: def _live_rows(now)
fn observation_matches_surrogateescaped_root() {
    use crate::json::{loads, Parsed, LOADS};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let raw = r#"{"root":"router-\udcff","observedAt":1,"rows":[{"runId":"r"}]}"#;
    let Parsed::Value(observation) = loads(raw, LOADS) else {
        unreachable!();
    };
    for (name, count) in [(b"router-\xff", 1), (b"router-\xfe", 0)] {
        let path = Path::new(OsStr::from_bytes(name));
        assert_eq!(live_rows(path, &observation, 1.0).unwrap().len(), count);
    }
}
