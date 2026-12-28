use crate::eci_fast_check::values::{get, num, s};
use crate::fleet_state::text;
use crate::inference_collect::{Outcome, ProbeError};
use crate::inference_stats::{key as hash_key, record, records, required};
use crate::json::{PyStr, Value};
use crate::machine_state::{finite_number, platform_name, CLOCK_SKEW_SECONDS, FRESH_SECONDS};
use crate::mem_guard::{list, unknown_block};
use crate::mem_guard_common::{number, py_unicode};
use crate::telemetry_records::finite;
use std::collections::HashSet;
use Value::{Array, Bool, Float, Null, Object};

mod background;
mod control;
pub use control::*;
pub mod cli;
mod depth;
pub mod handler;
mod launch;
pub use launch::*;
mod peer;
pub use peer::*;
pub mod sample;
pub use sample::sample;
mod store;
pub(crate) use store::expire_models;
pub use store::SnapshotStore;

pub const FULL_SAMPLE_MAX_AGE: f64 = 3.0;

// server.py: def _read_locked(self)
fn snapshot_error(code: &'static str) -> ProbeError {
    ProbeError {
        code,
        message: PyStr::new(),
    }
}

// server.py: def enforce_snapshot_evidence(data)
fn field_mut<'a>(row: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    let Object(fields) = row else { return None };
    fields.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}

// server.py: def enforce_snapshot_evidence(data)
fn rows_mut<'a>(row: &'a mut Value, key: &str) -> &'a mut [Value] {
    match field_mut(row, key) {
        Some(Array(rows)) => rows,
        _ => &mut [],
    }
}

// server.py: def publish(self, data, *, partial=False)
fn update<const N: usize>(row: &mut Value, entries: [(&str, Value); N]) {
    for (key, value) in entries {
        row.set(key, value);
    }
}

// server.py: def host_liveness(machines)
fn select(row: &Value, keys: &[&str]) -> Value {
    Value::object(keys.iter().map(|&k| (k, get(row, k).clone())).collect())
}

// server.py: def source_current(source)
fn string<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    text(get(row, key))
}

// online_code_repair.py: def read_only_diagnosis(action, snapshot=None, *, now=None)
pub fn read_only_diagnosis(action: Option<&str>, snapshot: &Value, now: f64) -> Value {
    let sampled = snapshot
        .get("fullSampledAt")
        .unwrap_or_else(|| get(snapshot, "sampledAt"));
    let sampled = if finite(sampled) {
        sampled.clone()
    } else {
        Null
    };
    let age = number(Some(&sampled))
        .filter(|_| finite(&Float(now)))
        .map(|t| now - t);
    let reason = match age {
        None => Some("not_observed"),
        Some(x) if x < 0. => Some("clock_skew"),
        Some(x) if x > FULL_SAMPLE_MAX_AGE => Some("stale"),
        _ => None,
    };
    let mut machines = Vec::new();
    let mut observations = Vec::new();
    for row in list(snapshot, "machines")
        .iter()
        .filter(|r| matches!(r, Object(_)))
    {
        let mut machine = Object(Vec::new());
        for k in [
            "id",
            "host",
            "platform",
            "state",
            "reasonCode",
            "lastState",
            "lastReasonCode",
        ] {
            if let Some(value) = row.get(k) {
                machine.set(k, value.clone());
            }
        }
        if let Some(reason) = reason {
            if reason != "not_observed" {
                for (key, last) in [("state", "lastState"), ("reasonCode", "lastReasonCode")] {
                    if !machine.contains_key(last) {
                        if let Some(v) = row.get(key) {
                            machine.set(last, v.clone());
                        }
                    }
                }
            }
            update(
                &mut machine,
                [("state", s("unknown")), ("reasonCode", s(reason))],
            );
        }
        let platform = string(&machine, "platform")
            .filter(|p| matches!(*p, "mac" | "windows" | "linux"))
            .unwrap_or("machine");
        let state = string(&machine, "state")
            .filter(|p| matches!(*p, "up" | "down" | "unknown"))
            .unwrap_or("unknown");
        let code = string(&machine, "reasonCode")
            .filter(|p| {
                (1..=64).contains(&p.len())
                    && p.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
            .unwrap_or("unknown");
        observations.push(format!("{platform}: {state} ({code})"));
        machines.push(machine);
    }
    let diagnosis = if observations.is_empty() {
        "Owner actions are locked while L2 is closed. No cached machine observations are available; readiness is unknown.".to_string()
    } else {
        format!(
            "Owner actions are locked while L2 is closed. Cached observations: {}.",
            observations.join("; ")
        )
    };
    let next="Complete and verify the L2 handover, then explicitly start the monitor with --l2-open before requesting this action again.";
    Value::object(vec![
        ("status", s("needs-action")),
        ("reasonCode", s("l2_closed")),
        ("readOnly", Bool(true)),
        ("message", s(format!("{diagnosis} {next}"))),
        ("diagnosis", s(&diagnosis)),
        ("nextStep", s(next)),
        ("machines", Array(machines)),
        ("sampledAt", sampled),
        ("ageSeconds", age.map_or(Null, Float)),
        ("steps", Array(vec![])),
        ("operationId", num(0)),
        ("action", action.map_or(Null, s)),
    ])
}

// server.py: def cached_readiness(snapshot, now)
pub fn cached_readiness(snapshot: &Value, now: f64) -> Outcome<Value> {
    let diagnosis = read_only_diagnosis(None, snapshot, now);
    let age = get(&diagnosis, "ageSeconds");
    let fresh = observation_is_current(age, FULL_SAMPLE_MAX_AGE);
    if fresh {
        hash_key(get(get(snapshot, "onlineCodeMode"), "setupState"))?;
    }
    let setup = string(get(snapshot, "onlineCodeMode"), "setupState")
        .filter(|state| {
            fresh
                && matches!(
                    *state,
                    "fresh" | "expired" | "absent" | "invalid" | "unknown"
                )
        })
        .unwrap_or("unknown");
    let code = if fresh {
        "cached_observations"
    } else if age == &Null {
        "not_observed"
    } else if number(Some(age)).is_some_and(|x| x < 0.) {
        "clock_skew"
    } else {
        "stale"
    };
    Ok(Value::object(vec![
        ("action",s("readiness-status")),("readOnly",Bool(true)),("status",s(if fresh{"observed"}else{"unknown"})),
        ("reasonCode",s(code)),("sampledAt",get(&diagnosis,"sampledAt").clone()),("ageSeconds",age.clone()),
        ("setupState",s(setup)),("inferenceReadiness",s("unknown")),("machines",get(&diagnosis,"machines").clone()),
        ("message",s("Cached status only. No readiness command or model inference was run; no receipt was written."))
    ]))
}

// server.py: def mac_online_code_controls_enabled()
pub fn mac_online_code_controls_enabled() -> bool {
    cfg!(target_os = "macos")
        && agiw_posix_sys::getuid() != 0
        && agiw_posix_sys::getuid() == agiw_posix_sys::server::effective_uid()
}

// server.py: def memory_sample(guard, data)
fn source_states(sources: &[Value]) -> Outcome<Value> {
    let mut states = Object(vec![]);
    for source in sources {
        let id = required(source, "id")?;
        hash_key(id)?;
        if let Some(id) = id.as_pystr() {
            states.set(id, get(source, "state").clone());
        }
    }
    Ok(states)
}

// server.py: def inventory_is_known(rows, source_status)
pub fn inventory_is_known(rows: &[Value], source_status: &Value) -> Outcome<bool> {
    if !["lms-ps", "lmstudio-api"]
        .iter()
        .any(|id| string(source_status, id) == Some("live"))
    {
        return Ok(false);
    }
    for row in rows {
        record(row)?;
        if row.get("host").is_none_or(|h| text(h) == Some("mac"))
            && !get(row, "representedByInstances").truthy()
            && (!matches!(get(row, "loaded"), Bool(_))
                || get(row, "inventoryComplete") == &Bool(false)
                || !observation_is_current(get(row, "ageSeconds"), 3.))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

// server.py: def observation_is_current(age, maximum=3)
pub fn observation_is_current(age: &Value, maximum: f64) -> bool {
    number(Some(age)).is_some_and(|x| x.is_finite() && (0.0..=maximum).contains(&x))
}

// server.py: def host_liveness(machines)
pub fn host_liveness(machines: &[Value]) -> Outcome<Value> {
    let mut table = Object(vec![]);
    for (host, seconds) in FRESH_SECONDS {
        table.set(
            host,
            Value::object(vec![("freshForSeconds", Float(seconds))]),
        );
    }
    let mut seen = HashSet::new();
    for machine in machines {
        record(machine)?;
        let (Some(platform), Some(host)) = (
            platform_name(get(machine, "platform")),
            get(machine, "host").as_pystr(),
        ) else {
            continue;
        };
        let mut entry = select(machine, &["state", "reasonCode", "ageSeconds"]);
        let Some((_, limit)) = FRESH_SECONDS.into_iter().find(|(p, _)| *p == platform) else {
            continue;
        };
        let limit = machine
            .get("freshForSeconds")
            .filter(|value| {
                string(machine, "trust") != Some("local")
                    && number(Some(value)).is_some_and(|n| n.is_finite() && n > 0.)
            })
            .cloned()
            .unwrap_or(Float(limit));
        entry.set("freshForSeconds", limit);
        table.set(PyStr::from(platform) + ":" + host, entry.clone());
        table.set(
            host,
            if seen.insert(host) {
                entry
            } else {
                Value::object(vec![
                    ("state", s("unknown")),
                    ("reasonCode", s("identity_mismatch")),
                    ("freshForSeconds", Null),
                ])
            },
        );
    }
    for machine in machines {
        let Some(host) = get(machine, "host").as_pystr() else {
            continue;
        };
        if string(machine, "observationSource") != Some("registry") {
            continue;
        }
        let mut entry = select(
            machine,
            &["state", "reasonCode", "ageSeconds", "freshForSeconds"],
        );
        update(
            &mut entry,
            [
                ("observationSource", s("registry")),
                ("inventoryScope", s("configured-lanes")),
            ],
        );
        table.set(host, entry.clone());
        table.set(PyStr::from("remote:") + host, entry.clone());
        if string(machine, "replaces") == Some("legacy-pc") {
            table.set("windows", entry.clone());
            table.set("pc", entry);
        }
    }
    Ok(table)
}

// server.py: def row_is_live(row, liveness)
pub fn row_is_live(row: &Value, liveness: &Value) -> Outcome<bool> {
    row_is_live_after(row, liveness, 0.)
}

fn row_is_live_after(row: &Value, liveness: &Value, elapsed: f64) -> Outcome<bool> {
    let entry = if get(row, "platform").truthy() {
        get(
            liveness,
            &(py_unicode(row.get("platform")) + ":" + &py_unicode(row.get("host"))),
        )
    } else if let Some(host) = get(row, "host").as_pystr() {
        get(liveness, host)
    } else {
        hash_key(get(row, "host"))?;
        return Ok(false);
    };
    Ok(string(entry, "inventoryScope") != Some("configured-lanes")
        && number(entry.get("freshForSeconds")).is_some_and(|limit| {
            limit.is_finite()
                && number(row.get("ageSeconds"))
                    .is_some_and(|age| age >= 0. && age + elapsed <= limit)
        })
        && entry.get("state").is_none_or(|v| text(v) == Some("up")))
}

// server.py: def activity_is_known(rows, source_status, liveness=None)
pub fn activity_is_known(
    rows: &[Value],
    source_status: &Value,
    liveness: Option<&Value>,
) -> Outcome<bool> {
    if string(source_status, "lms-ps") != Some("live") || !inventory_is_known(rows, source_status)?
    {
        return Ok(false);
    }
    for row in rows {
        if !get(row, "representedByInstances").truthy() && !matches!(get(row, "loaded"), Bool(_)) {
            return Ok(false);
        }
    }
    let default;
    let liveness = match liveness {
        Some(v) => v,
        None => {
            default = host_liveness(&[])?;
            &default
        }
    };
    for row in rows
        .iter()
        .filter(|r| get(r, "loaded") == &Bool(true) && !get(r, "representedByInstances").truthy())
    {
        let host = get(row, "host");
        let known = if text(host) == Some("mac") {
            string(row, "source") == Some("lms-ps")
        } else {
            hash_key(host)?;
            host.as_pystr()
                .is_some_and(|h| string(get(liveness, h), "state") == Some("up"))
        };
        if !known || !known_activity(get(row, "state"))? || !row_is_live(row, liveness)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// server.py: def activity_is_known(rows, source_status, liveness=None)
fn known_activity(state: &Value) -> Outcome<bool> {
    hash_key(state)?;
    Ok(matches!(text(state), Some("generating" | "busy" | "idle")))
}

// server.py: def source_current(source)
pub fn source_current(source: &Value) -> bool {
    let age = source
        .get("observationAgeSeconds")
        .or_else(|| source.get("ageSeconds"));
    let limit = if string(source, "id") == Some("windows-worker") {
        60.
    } else {
        30.
    };
    matches!(string(source, "state"), Some("live" | "recorded"))
        && age.is_none_or(|a| observation_is_current(a, limit))
        && get(source, "complete") != &Bool(false)
        && get(source, "truncated") != &Bool(true)
}

// server.py: def windows_telemetry_current(sources)
pub fn windows_telemetry_current(sources: &Value) -> bool {
    let Object(entries) = sources else {
        return false;
    };
    source_current(get(sources, "windows-telemetry"))
        || entries.iter().any(|(id, row)| {
            let Some(host) = id
                .as_str()
                .and_then(|s| s.strip_prefix("windows:"))
                .and_then(|x| x.strip_suffix("-telemetry"))
            else {
                return false;
            };
            (1..=63).contains(&host.len())
                && host.as_bytes()[0].is_ascii_alphanumeric()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && string(row, "platform") == Some("windows")
                && source_current(row)
        })
}

// server.py: def enforce_snapshot_evidence(data)
fn withdraw_model(row: &mut Value) {
    update(
        row,
        [("loaded", Null), ("state", s("unknown")), ("queued", Null)],
    );
}

// server.py: def enforce_snapshot_evidence(data)
pub fn enforce_snapshot_evidence(data: &Value, now: f64) -> Outcome<Value> {
    depth::check_copy_depth(data)?;
    record(data)?;
    let mut sources = Object(vec![]);
    for row in data.get("sources").map_or(Ok(&[][..]), records)? {
        if let Some(id) = row.get("id") {
            hash_key(id)?;
            if let Some(id) = id.as_pystr() {
                sources.set(id, row.clone());
            }
        }
    }
    for row in data.get("models").map_or(Ok(&[][..]), records)? {
        record(row)?;
    }
    let mut data = data.clone();
    let known = |id: &str| source_current(get(&sources, id));
    let activity = known("lms-ps");
    let inventory = activity || known("lmstudio-api");
    for row in rows_mut(&mut data, "models") {
        if string(row, "host") != Some("mac") {
            continue;
        }
        if !inventory
            || !matches!(get(row, "loaded"), Bool(_))
            || !observation_is_current(get(row, "ageSeconds"), 3.)
        {
            withdraw_model(row);
        }
        if !activity {
            let state = match get(row, "loaded") {
                Bool(true) => "loaded",
                Bool(false) => "unloaded",
                _ => "unknown",
            };
            update(row, [("state", s(state)), ("queued", Null)]);
        }
    }
    if data.contains_key("pipeline") && !known("pipeline-router") {
        data.set(
            "pipeline",
            Value::object(vec![
                ("status", s("unknown")),
                ("runId", Null),
                ("pipelines", Array(vec![])),
                ("reason", s("Route observation unavailable or incomplete")),
            ]),
        );
    }
    if data.contains_key("macGpu") && !known("mac-gpu") {
        data.set("macGpu", Null);
    }
    if data.contains_key("memory") && !known("mem-guard") {
        data.set("memory", unknown_block(now, "memory probes failed"));
    }
    if data.contains_key("windowsLive") && !windows_telemetry_current(&sources) {
        data.set("windowsLive", Null);
    }
    if data.contains_key("windowsWorker") && !known("windows-worker") {
        data.set(
            "windowsWorker",
            Value::object(vec![
                ("state", s("unknown")),
                ("ageSeconds", Null),
                ("detail", s("Worker observation unavailable or incomplete")),
            ]),
        );
    }
    if !known("local-callers") {
        data.set("localCallers", Null);
    }
    if !known("windows-jobs") {
        if let Some(jobs @ Object(_)) = field_mut(&mut data, "windowsJobs") {
            jobs.set(
                "availability",
                Value::object(vec![
                    ("state", s("unknown")),
                    ("reason", s("Job source unavailable or incomplete")),
                ]),
            );
            jobs.set("liveAvailable", Bool(false));
        }
    }
    for row in rows_mut(&mut data, "sources") {
        record(row)?;
        if string(row, "state") == Some("live") && !source_current(row) {
            row.set("state", s("unavailable"));
        }
    }
    Ok(data)
}

// server.py: def router_run_inventory(data)
pub fn router_run_inventory(data: &Value, observation: &Value) -> Outcome<Value> {
    let pipeline = get(data, "pipeline");
    let source = list(data, "sources")
        .iter()
        .find(|r| string(r, "id") == Some("pipeline-router"));
    let mut running = 0;
    let mut queued = 0;
    let mut unresolved = 0;
    for row in list(pipeline, "pipelines") {
        record(row)?;
        if get(row, "live") != &Bool(true) {
            unresolved += 1;
        } else {
            match string(row, "status") {
                Some("running") => running += 1,
                Some("waiting" | "admitting") => queued += 1,
                _ => {}
            }
        }
    }
    Ok(Value::object(vec![
        ("observedAt", get(observation, "observedAt").clone()),
        (
            "complete",
            Bool(
                get(pipeline, "pipelinesComplete") == &Bool(true)
                    && source.is_some_and(source_current),
            ),
        ),
        (
            "counts",
            Value::object(vec![
                ("running", num(running)),
                ("queued", num(queued)),
                ("unresolved", num(unresolved)),
            ]),
        ),
    ]))
}

// server.py: def expire_run_evidence(data, now)
fn incomplete(current: &mut Value, reason: Value) {
    update(
        current,
        [
            ("complete", Bool(false)),
            ("count", Null),
            ("running", Null),
            ("queued", Null),
            ("reason", reason),
        ],
    );
}

// server.py: def expire_run_evidence(data, now)
pub fn expire_run_evidence(data: &mut Value, now: f64) -> Outcome<()> {
    let Some(activity @ Object(_)) = field_mut(data, "activity") else {
        return Ok(());
    };
    let fresh = |v: &Value| -> Outcome<bool> {
        if !matches!(v, Value::Integer(_) | Float(_)) {
            return Ok(false);
        }
        let time = crate::machine_state::numeric(v).map_err(snapshot_error)?;
        Ok(time.is_finite() && (-CLOCK_SKEW_SECONDS..=FULL_SAMPLE_MAX_AGE).contains(&(now - time)))
    };
    let mut current = match get(activity, "currentEvidence") {
        v @ Object(_) => v.clone(),
        _ => Object(vec![]),
    };
    let observed = get(&current, "observedAt");
    if !fresh(observed)? {
        let reason = if observed == &Null
            && get(&current, "complete") == &Bool(false)
            && get(&current, "reason").truthy()
        {
            get(&current, "reason").clone()
        } else {
            s("Run inventory stale or timestamp unavailable")
        };
        incomplete(&mut current, reason);
    }
    activity.set("currentEvidence", Null);
    if !fresh(get(activity, "sampledAt"))? {
        activity.set("complete", Bool(false));
    }
    for key in ["runs", "current"] {
        if !matches!(
            activity.get(key),
            None | Some(Array(_) | Object(_) | Value::String(_))
        ) {
            return Err(snapshot_error("TYPEERROR"));
        }
    }
    for key in ["runs", "current"] {
        for row in rows_mut(activity, key) {
            if matches!(string(row, "activity"), Some("running" | "queued"))
                && !fresh(get(row, "livenessObservedAt"))?
            {
                update(row, [("activity", s("unknown")), ("status", s("stale"))]);
                incomplete(
                    &mut current,
                    s("Current run liveness expired or its original timestamp is unavailable"),
                );
            }
        }
    }
    activity.set("currentEvidence", current);
    Ok(())
}
