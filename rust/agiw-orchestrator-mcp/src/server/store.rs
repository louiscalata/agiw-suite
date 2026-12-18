use super::*;
use crate::eci_fast_check::values::int;
use crate::fleet_state::build_fleet_state;
use crate::inference_collect::{collector_diagnostic, project_snapshot, ProbeError};
use crate::inference_stats::expire_map;
use crate::machine_state::{expire_machines, utc_iso};
use crate::py_int::PyInt;
use std::collections::HashMap;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct State {
    snapshot: Option<Value>,
    history: Vec<Value>,
    events: Vec<Value>,
    previous: HashMap<PyStr, ModelState>,
    sequence: u64,
    diagnostics: Vec<Value>,
}

struct ModelState {
    state: Value,
    source: Value,
    activity: bool,
}

pub struct SnapshotStore {
    state: Mutex<State>,
    changed: Condvar,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
}

// server.py: def _read_locked(self)
pub(super) fn wall_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
}

// server.py: def publish(self, data, *, partial=False)
fn prepare_machines(data: &mut Value, now: &Value) {
    if let Some(machines @ Array(_)) = field_mut(data, "machines") {
        let Array(rows) = machines else {
            unreachable!()
        };
        for machine in rows {
            if get(machine, "observedAt") == &Null && finite_number(get(machine, "ageSeconds")) {
                let t = number(Some(now)).unwrap() - number(machine.get("ageSeconds")).unwrap();
                let iso = utc_iso(&Float(t))
                    .unwrap_or_default()
                    .replace('Z', "+00:00");
                machine.set("observedAt", s(&iso));
            }
        }
        expire_machines(machines, now).expect("machine observations");
    }
    data.set("liveness", host_liveness(list(data, "machines")));
}

// server.py: def publish(self, data, *, partial=False)
fn qualify_sources(data: &mut Value) -> Value {
    let mut status = Object(vec![]);
    for source in rows_mut(data, "sources") {
        if string(source, "state") == Some("live")
            && source
                .get("ageSeconds")
                .is_some_and(|age| !observation_is_current(age, 3.))
            && matches!(
                string(source, "id"),
                Some("lms-ps" | "lmstudio-api" | "local-callers")
            )
        {
            update(
                source,
                [
                    ("state", s("unavailable")),
                    (
                        "detail",
                        s("Current observation unknown: invalid or expired age"),
                    ),
                ],
            );
        }
        let state = if source
            .get("modelsComplete")
            .is_none_or(|v| v == &Bool(true))
        {
            get(source, "state").clone()
        } else {
            s("incomplete")
        };
        status.set(get(source, "id").as_pystr().expect("source id"), state);
    }
    let liveness = get(data, "liveness").clone();
    for row in rows_mut(data, "models") {
        if !row_is_live(row, &liveness) {
            withdraw_model(row);
            if let Some(metadata @ Object(_)) = field_mut(row, "metadata") {
                update(
                    metadata,
                    [("loadedInstances", Null), ("loadedInstanceCount", Null)],
                );
            }
            row.set("loadedInstanceIds", Null);
        }
    }
    if string(&status, "local-callers") != Some("live") {
        data.set("localCallers", Null);
    }
    status
}

// server.py: def publish(self, data, *, partial=False)
fn qualify_pipeline(data: &mut Value) {
    let legacy = list(data, "sources")
        .iter()
        .find(|row| string(row, "id") == Some("pipeline-router"))
        .is_none_or(|row| !row.contains_key("observationAgeSeconds"));
    let Some(pipeline @ Object(_)) = field_mut(data, "pipeline") else {
        return;
    };
    let age = get(pipeline, "ageSeconds");
    let expired = legacy
        && string(pipeline, "status") == Some("idle")
        && age != &Null
        && !observation_is_current(age, 3.);
    if expired
        || get(pipeline, "complete") == &Bool(false)
        || get(pipeline, "pipelinesComplete") == &Bool(false)
        || get(pipeline, "runsTruncated") == &Bool(true)
    {
        let positive = matches!(string(pipeline, "status"), Some("running" | "queued"))
            && get(pipeline, "runId").truthy();
        let detail = "Current route inventory unavailable or incomplete";
        pipeline.set("pipelinesComplete", Bool(false));
        if !positive {
            update(pipeline, [("status", s("unknown")), ("detail", s(detail))]);
        }
        if let Some(mode @ Object(_)) = field_mut(data, "onlineCodeMode") {
            mode.set("runCountsComplete", Bool(false));
            if !positive {
                update(
                    mode,
                    [
                        ("state", s("unknown")),
                        ("active", Null),
                        ("taskState", s("unknown")),
                        ("evidence", s(detail)),
                    ],
                );
            }
        }
    }
}

// server.py: def publish(self, data, *, partial=False)
fn model_total(local: Option<&Value>, count: usize) -> Value {
    match local {
        None => num(count),
        Some(Value::Integer(_)) => Value::Integer(
            int(local.unwrap())
                .add(&PyInt::from_i128(count as i128))
                .lexeme(),
        ),
        Some(Float(x)) => Float(x + count as f64),
        Some(Bool(x)) => num(count + usize::from(*x)),
        _ => panic!("invalid model count"),
    }
}

// server.py: def publish(self, data, *, partial=False)
fn counts(data: &mut Value, status: &Value) -> (Value, Value) {
    let rows = list(data, "models");
    let liveness = get(data, "liveness");
    let mut activity = activity_is_known(rows, status, Some(liveness));
    let mut inventory = (activity || string(status, "lmstudio-api") == Some("live"))
        && inventory_is_known(rows, status);
    let local = list(data, "machines")
        .iter()
        .find(|row| string(row, "host") == Some("mac") && string(row, "platform") == Some("mac"));
    if let Some(machine) = local {
        let others: Vec<_> = rows
            .iter()
            .filter(|row| string(row, "host") != Some("mac"))
            .cloned()
            .collect();
        let complete = get(machine, "modelsComplete") == &Bool(true);
        activity = activity_is_known(&others, status, Some(liveness))
            && string(machine, "state") == Some("up")
            && complete
            && get(machine, "busyCount") != &Null;
        inventory = inventory && complete && get(machine, "loadedCount") != &Null;
    }
    let mut busy = 0;
    let mut resident = 0;
    for row in rows {
        if (local.is_none() || string(row, "host") != Some("mac"))
            && row_is_live(row, liveness)
            && !get(row, "representedByInstances").truthy()
        {
            resident += usize::from(get(row, "loaded") == &Bool(true));
            busy += usize::from(matches!(string(row, "state"), Some("busy" | "generating")));
        }
    }
    let active = if activity {
        model_total(local.map(|m| get(m, "busyCount")), busy)
    } else {
        Null
    };
    let loaded = if inventory {
        model_total(local.map(|m| get(m, "loadedCount")), resident)
    } else {
        Null
    };
    data.set("activityKnown", Bool(activity));
    if !inventory {
        for component in rows_mut(data, "components") {
            if string(component, "id") == Some("nisi")
                && matches!(string(component, "state"), Some("ready" | "partial"))
            {
                update(
                    component,
                    [
                        ("state", s("unknown")),
                        (
                            "detail",
                            s("Current model inventory is incomplete; route readiness unknown"),
                        ),
                        ("authorModel", Null),
                        ("reviewerModel", Null),
                    ],
                );
            }
        }
    }
    (active, loaded)
}

impl State {
    // server.py: def publish(self, data, *, partial=False)
    fn transitions(&mut self, data: &Value, live: bool) {
        let mut states = HashMap::new();
        for row in list(data, "models") {
            let key = py_unicode(row.get("host")) + ":" + &py_unicode(row.get("id"));
            let current = ModelState {
                state: get(row, "state").clone(),
                source: get(row, "source").clone(),
                activity: live
                    && string(row, "source") == Some("lms-ps")
                    && matches!(string(row, "state"), Some("generating" | "busy" | "idle")),
            };
            if let Some(before) = self.previous.get(&key) {
                if before.state != current.state || before.source != current.source {
                    let (kind, label) = if before.activity
                        && !current.activity
                        && !(live && text(&current.state) == Some("unloaded"))
                    {
                        ("evidence-loss", "Activity visibility lost; inventory only")
                    } else if !before.activity
                        && current.activity
                        && !(live && text(&before.state) == Some("unloaded"))
                    {
                        ("evidence-recovered", "Runtime activity reporting resumed")
                    } else {
                        ("state-change", "Observed runtime state changed")
                    };
                    self.events.insert(
                        0,
                        Value::object(vec![
                            ("at", get(data, "sampledAt").clone()),
                            ("model", get(row, "name").clone()),
                            ("host", get(row, "host").clone()),
                            ("before", before.state.clone()),
                            ("state", current.state.clone()),
                            ("kind", s(kind)),
                            ("label", s(label)),
                            ("sourceBefore", before.source.clone()),
                            ("source", current.source.clone()),
                        ]),
                    );
                    self.events.truncate(50);
                }
            }
            states.insert(key, current);
        }
        self.previous = states;
    }
}

impl Default for SnapshotStore {
    // server.py: def __init__(self)
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotStore {
    // server.py: def __init__(self)
    pub fn new() -> Self {
        Self::with_clock(wall_time)
    }

    // server.py: def __init__(self)
    pub fn with_clock(clock: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
            clock: Box::new(clock),
        }
    }

    // server.py: def diagnostics(self)
    pub fn diagnostics(&self) -> Value {
        Array(self.state.lock().unwrap().diagnostics.clone())
    }

    // server.py: def publish_error(self, stage, error)
    pub fn publish_error(&self, stage: &str, code: &'static str) {
        let mut state = self.state.lock().unwrap();
        let previous = state.snapshot.as_ref().unwrap_or(&Null);
        let success = previous
            .get("fullSampledAt")
            .unwrap_or_else(|| get(previous, "sampledAt"));
        let diagnostic = collector_diagnostic(
            &s(stage),
            &ProbeError {
                code,
                message: PyStr::new(),
            },
            &Float((self.clock)()),
            success,
            wall_time,
        );
        state
            .diagnostics
            .retain(|row| string(row, "stage") != Some(stage));
        let drop_count = state.diagnostics.len().saturating_sub(7);
        state.diagnostics.drain(..drop_count);
        state.diagnostics.push(diagnostic);
        state.sequence += 1;
        let sequence = Value::integer(state.sequence.into());
        let diagnostics = Array(state.diagnostics.clone());
        if let Some(snapshot) = state.snapshot.as_mut() {
            update(
                snapshot,
                [
                    ("sequence", sequence),
                    ("collectorDiagnostics", diagnostics),
                ],
            );
        }
        self.changed.notify_all();
    }

    // server.py: def publish(self, data, *, partial=False)
    pub fn publish(&self, data: &Value, partial: bool) {
        let mut data = enforce_snapshot_evidence(data, (self.clock)());
        let now = data.get("sampledAt").expect("sample timestamp").clone();
        prepare_machines(&mut data, &now);
        let status = qualify_sources(&mut data);
        qualify_pipeline(&mut data);
        let (active, loaded) = counts(&mut data, &status);
        let mut state = self.state.lock().unwrap();
        state.sequence += 1;
        state.diagnostics = list(&data, "collectorDiagnostics").to_vec();
        state.transitions(&data, string(&status, "lms-ps") == Some("live"));
        if !partial {
            state.history.push(Value::object(vec![
                ("at", now),
                ("active", active),
                ("loaded", loaded),
            ]));
            if state.history.len() > 90 {
                state.history.remove(0);
            }
        }
        update(
            &mut data,
            [
                ("sequence", Value::integer(state.sequence.into())),
                ("history", Array(state.history.clone())),
                ("events", Array(state.events.clone())),
                ("intervalSeconds", num(1)),
                ("collectorDiagnostics", Array(state.diagnostics.clone())),
            ],
        );
        state.snapshot = Some(data);
        self.changed.notify_all();
    }

    // server.py: def provide()
    pub fn latest(&self) -> Option<Value> {
        self.state.lock().unwrap().snapshot.clone()
    }

    // server.py: def read(self)
    pub fn read(&self) -> Option<Value> {
        self.read_locked(&self.state.lock().unwrap())
    }

    // server.py: def _read_locked(self)
    fn read_locked(&self, state: &State) -> Option<Value> {
        let mut data = state.snapshot.clone()?;
        let now = (self.clock)();
        expire_run_evidence(&mut data, now);
        let fleet = build_fleet_state(&data, &Null, &Float(now)).expect("fleet snapshot");
        if let Some(inference) = field_mut(&mut data, "inference") {
            expire_map(inference, &Float(now)).expect("inference inventory");
            let nodes = list(inference, "nodes").to_vec();
            project_snapshot(&mut data, &nodes).expect("registry projection");
        }
        if let Some(machines @ Array(_)) = field_mut(&mut data, "machines") {
            let Array(rows) = &*machines else {
                unreachable!()
            };
            let previous: Vec<_> = rows
                .iter()
                .map(|r| (get(r, "state").clone(), get(r, "reasonCode").clone()))
                .collect();
            expire_machines(machines, &Float(now)).expect("machine observations");
            let Array(rows) = machines else {
                unreachable!()
            };
            for (row, (prior, reason)) in rows.iter_mut().zip(previous) {
                if matches!(string(row, "reasonCode"), Some("stale" | "clock_skew"))
                    && (get(row, "state") != &prior || get(row, "reasonCode") != &reason)
                {
                    if !row.contains_key("lastState") {
                        row.set("lastState", prior);
                    }
                    if !row.contains_key("lastReasonCode") {
                        row.set("lastReasonCode", reason);
                    }
                }
            }
            let liveness = host_liveness(rows);
            data.set("liveness", liveness);
        }
        if now - number(data.get("sampledAt")).unwrap() > FULL_SAMPLE_MAX_AGE {
            data.set("activityKnown", Bool(false));
        }
        data.set("fleetState", fleet.clone());
        let diagnostics = get(&data, "collectorDiagnostics").clone();
        if let Some(inference @ Object(_)) = field_mut(&mut data, "inference") {
            update(
                inference,
                [("fleetState", fleet), ("collectorDiagnostics", diagnostics)],
            );
        }
        Some(data)
    }

    // server.py: def wait_for_change(self, last_sequence, timeout)
    pub fn wait_for_change(&self, last_sequence: u64, timeout: Duration) -> (Option<Value>, u64) {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), timeout, |s| {
                s.snapshot.is_none() || s.sequence == last_sequence
            })
            .unwrap();
        if state.snapshot.as_ref().is_none_or(|snapshot| {
            state.sequence == last_sequence && !get(snapshot, "machines").truthy()
        }) {
            return (None, last_sequence);
        }
        (self.read_locked(&state), state.sequence)
    }
}
