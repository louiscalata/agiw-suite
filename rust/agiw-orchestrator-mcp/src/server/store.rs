use super::*;
use crate::eci_fast_check::values::int;
use crate::fleet_state::{build_fleet_state, equal};
use crate::inference_collect::collector_diagnostic;
use crate::inference_stats::expire_map;
use crate::machine_state::{expire_machines, numeric, observed_at};
use crate::py_int::PyInt;
use crate::remote_machines::project_snapshot;
use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct State {
    snapshot: Option<Value>,
    history: Vec<Value>,
    events: Vec<Value>,
    previous: HashMap<PyStr, ModelState>,
    sequence: u64,
    diagnostics: Option<Value>,
}

struct ModelState {
    state: Value,
    source: Value,
    source_live: bool,
}

pub struct SnapshotStore {
    state: Mutex<State>,
    changed: Condvar,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
}

// server.py: def read(self)
pub(super) fn control_error(error: ProbeError) -> crate::model_control::ControlError {
    let class = match error.code {
        "RECURSIONERROR" => "RecursionError",
        "VALUEERROR" => "ValueError",
        "TYPEERROR" => "TypeError",
        "KEYERROR" => "KeyError",
        "ATTRIBUTEERROR" => "AttributeError",
        "OVERFLOWERROR" => "OverflowError",
        "OSERROR" => "OSError",
        code => code,
    };
    crate::model_control::ControlError::exception(class, error.message)
}

// server.py: def _read_locked(self)
pub(super) fn wall_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
}

// server.py: def publish(self, data, *, partial=False)
fn prepare_machines(data: &mut Value, now: &Value) -> Outcome<()> {
    if let Some(machines) = field_mut(data, "machines") {
        if let Array(rows) = machines {
            for machine in rows {
                record(machine)?;
                let age = get(machine, "ageSeconds");
                if get(machine, "observedAt") == &Null && finite_number(age) {
                    let stamp = match observed_at(now, age) {
                        Ok(stamp) => stamp,
                        Err("VALUEERROR" | "OVERFLOWERROR" | "OSERROR") => s(""),
                        Err(code) => return Err(snapshot_error(code)),
                    };
                    machine.set("observedAt", stamp);
                }
            }
        }
        expire_machines(machines, now).map_err(snapshot_error)?;
    }
    data.set("liveness", host_liveness(list(data, "machines"))?);
    Ok(())
}

fn expire_model(row: &mut Value) {
    withdraw_model(row);
    if let Some(metadata @ Object(_)) = field_mut(row, "metadata") {
        update(
            metadata,
            [("loadedInstances", Null), ("loadedInstanceCount", Null)],
        );
    }
    row.set("loadedInstanceIds", Null);
}

// server.py: def _read_locked(self)
fn withdraw_route(data: &mut Value) -> Outcome<()> {
    for component in rows_mut(data, "components") {
        record(component)?;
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
    Ok(())
}

pub(crate) fn expire_models(data: &mut Value, now: f64, elapsed: f64) -> Outcome<()> {
    let full = data.get("fullSampledAt").or_else(|| data.get("sampledAt"));
    let expired = elapsed > FULL_SAMPLE_MAX_AGE
        || number(full).is_none_or(|at| !at.is_finite() || now - at > FULL_SAMPLE_MAX_AGE);
    let liveness = get(data, "liveness").clone();
    let mut activity_expired = expired;
    let mut models_expired = expired;
    for key in ["models", "localInstanceObservations"] {
        for row in rows_mut(data, key) {
            if (expired && string(row, "host") == Some("mac"))
                || !row_is_live_after(row, &liveness, elapsed.max(0.))?
            {
                expire_model(row);
                activity_expired = true;
                models_expired |= key == "models";
            }
        }
    }
    if activity_expired {
        data.set("activityKnown", Bool(false));
    }
    if models_expired {
        withdraw_route(data)?;
    }
    Ok(())
}

// server.py: def publish(self, data, *, partial=False)
fn qualify_sources(data: &mut Value) -> Outcome<Value> {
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
        if let Some(id) = required(source, "id")?.as_pystr() {
            status.set(id, state);
        }
    }
    let liveness = get(data, "liveness").clone();
    for row in rows_mut(data, "models") {
        if !row_is_live(row, &liveness)? {
            expire_model(row);
        }
    }
    if string(&status, "local-callers") != Some("live") {
        data.set("localCallers", Null);
    }
    Ok(status)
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
fn model_total(local: Option<&Value>, count: usize) -> Outcome<Value> {
    Ok(match local {
        None => num(count),
        Some(value @ Value::Integer(_)) => {
            Value::Integer(int(value).add(&PyInt::from_i128(count as i128)).lexeme())
        }
        Some(Float(x)) => Float(x + count as f64),
        Some(Bool(x)) => num(count + usize::from(*x)),
        _ => return Err(snapshot_error("TYPEERROR")),
    })
}

// server.py: def publish(self, data, *, partial=False)
fn counts(data: &mut Value, status: &Value) -> Outcome<(Value, Value)> {
    let rows = list(data, "models");
    for row in rows {
        for key in ["host", "id", "state"] {
            required(row, key)?;
        }
    }
    let liveness = get(data, "liveness");
    let mut activity = activity_is_known(rows, status, Some(liveness))?;
    let route_evidence = activity || string(status, "lmstudio-api") == Some("live");
    let mut inventory = inventory_is_known(rows, status)?
        && rows.iter().all(|row| {
            get(row, "representedByInstances").truthy() || matches!(get(row, "loaded"), Bool(_))
        });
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
        activity = activity_is_known(&others, status, Some(liveness))?
            && string(machine, "state") == Some("up")
            && complete
            && get(machine, "busyCount") != &Null;
        inventory = inventory && complete && get(machine, "loadedCount") != &Null;
    }
    let mut busy = 0;
    let mut resident = 0;
    for row in rows {
        if (local.is_none() || string(row, "host") != Some("mac"))
            && row_is_live(row, liveness)?
            && !get(row, "representedByInstances").truthy()
        {
            resident += usize::from(get(row, "loaded") == &Bool(true));
            if activity {
                hash_key(get(row, "state"))?;
                busy += usize::from(matches!(string(row, "state"), Some("busy" | "generating")));
            }
        }
    }
    let loaded = if inventory {
        model_total(local.map(|m| get(m, "loadedCount")), resident)?
    } else {
        Null
    };
    let active = if activity {
        model_total(local.map(|m| get(m, "busyCount")), busy)?
    } else {
        Null
    };
    data.set("activityKnown", Bool(activity));
    if !inventory || !route_evidence {
        if let Some(components) = data.get("components") {
            records(components)?;
        }
        withdraw_route(data)?;
    }
    Ok((active, loaded))
}

impl State {
    // server.py: def publish(self, data, *, partial=False)
    fn transitions(&mut self, data: &Value, live: bool) -> Outcome<()> {
        let mut states = HashMap::new();
        for row in list(data, "models") {
            let key = py_unicode(row.get("host")) + ":" + &py_unicode(row.get("id"));
            let current = ModelState {
                state: get(row, "state").clone(),
                source: get(row, "source").clone(),
                source_live: live,
            };
            if let Some(before) = self.previous.get(&key) {
                let activity = |model: &ModelState| -> Outcome<bool> {
                    Ok(model.source_live
                        && text(&model.source) == Some("lms-ps")
                        && known_activity(&model.state)?)
                };
                let prior_activity = activity(before)?;
                let current_activity = activity(&current)?;
                if !equal(&before.state, &current.state) || !equal(&before.source, &current.source)
                {
                    let (kind, label) = if prior_activity
                        && !current_activity
                        && !(live && text(&current.state) == Some("unloaded"))
                    {
                        ("evidence-loss", "Activity visibility lost; inventory only")
                    } else if !prior_activity
                        && current_activity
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
                            ("model", required(row, "name")?.clone()),
                            ("host", get(row, "host").clone()),
                            ("before", before.state.clone()),
                            ("state", current.state.clone()),
                            ("kind", s(kind)),
                            ("label", s(label)),
                            ("sourceBefore", before.source.clone()),
                            ("source", current.source.clone()),
                        ]),
                    );
                }
            }
            states.insert(key, current);
        }
        self.previous = states;
        self.events.truncate(50);
        Ok(())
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

    // server.py: def _read_locked(self)
    pub fn with_retained_snapshot(self, snapshot: Value) -> Self {
        self.lock().snapshot = Some(snapshot);
        self
    }

    // server.py: def read(self)
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| {
            let mut state = error.into_inner();
            self.reset(&mut state);
            state
        })
    }

    fn reset(&self, state: &mut State) {
        // Keep stream sequence numbers distinct across a failed sample.
        *state = State {
            sequence: state.sequence,
            ..State::default()
        };
        self.state.clear_poison();
        self.changed.notify_all();
    }

    pub(super) fn invalidate(&self) {
        self.reset(&mut self.lock());
    }

    // server.py: def diagnostics(self)
    pub fn diagnostics(&self) -> Value {
        self.lock()
            .diagnostics
            .clone()
            .unwrap_or_else(|| Array(vec![]))
    }

    // server.py: def publish_error(self, stage, error)
    pub fn publish_error(&self, stage: &str, code: &'static str) -> Outcome<()> {
        let mut state = self.lock();
        let previous = state.snapshot.as_ref().unwrap_or(const { &Null });
        let success = previous
            .get("fullSampledAt")
            .unwrap_or_else(|| get(previous, "sampledAt"));
        let diagnostic = collector_diagnostic(
            &s(stage),
            &snapshot_error(code),
            &Float((self.clock)()),
            success,
            wall_time,
        );
        let mut retained = Vec::new();
        if let Some(rows) = &state.diagnostics {
            if rows.truthy() && matches!(rows, Object(_) | Value::String(_)) {
                return Err(snapshot_error("TYPEERROR"));
            }
            for row in records(rows)? {
                if text(required(row, "stage")?) != Some(stage) {
                    retained.push(row.clone());
                }
            }
        }
        retained.drain(..retained.len().saturating_sub(7));
        retained.push(diagnostic);
        let diagnostics = Array(retained);
        state.diagnostics = Some(diagnostics.clone());
        state.sequence += 1;
        let sequence = Value::integer(state.sequence.into());
        if let Some(snapshot) = state.snapshot.as_mut() {
            depth::check_copy_depth(snapshot)?;
            update(
                snapshot,
                [
                    ("sequence", sequence),
                    ("collectorDiagnostics", diagnostics),
                ],
            );
        }
        self.changed.notify_all();
        Ok(())
    }

    // server.py: def publish(self, data, *, partial=False)
    pub fn publish(&self, data: &Value, partial: bool) -> Outcome<()> {
        let mut data = enforce_snapshot_evidence(data, (self.clock)())?;
        let now = required(&data, "sampledAt")?.clone();
        prepare_machines(&mut data, &now)?;
        let status = qualify_sources(&mut data)?;
        qualify_pipeline(&mut data);
        let (active, loaded) = counts(&mut data, &status)?;
        let mut state = self.lock();
        state.sequence += 1;
        let diagnostics = data
            .get("collectorDiagnostics")
            .cloned()
            .unwrap_or_else(|| Array(vec![]));
        state.diagnostics = Some(diagnostics.clone());
        state.transitions(&data, string(&status, "lms-ps") == Some("live"))?;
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
        let history = Array(state.history.clone());
        depth::check_copy_depth(&history)?;
        let events = Array(state.events.clone());
        depth::check_copy_depth(&events)?;
        update(
            &mut data,
            [
                ("sequence", Value::integer(state.sequence.into())),
                ("history", history),
                ("events", events),
                ("intervalSeconds", num(1)),
                ("collectorDiagnostics", diagnostics),
            ],
        );
        state.snapshot = Some(data);
        self.changed.notify_all();
        Ok(())
    }

    // server.py: def provide()
    pub fn latest(&self) -> Outcome<Option<Value>> {
        Ok(self.lock().snapshot.clone())
    }

    // server.py: def read(self)
    pub fn read(&self) -> Outcome<Option<Value>> {
        self.read_with_limit(depth::SAMPLE_EDGES)
    }

    // server.py: def read(self)
    pub(super) fn read_with_limit(&self, max_edges: usize) -> Outcome<Option<Value>> {
        self.read_locked(&self.lock(), max_edges)
    }

    // server.py: def _read_locked(self)
    fn read_locked(&self, state: &State, max_edges: usize) -> Outcome<Option<Value>> {
        let Some(snapshot) = state.snapshot.as_ref() else {
            return Ok(None);
        };
        depth::check_copy_depth_with_limit(snapshot, max_edges)?;
        let mut data = snapshot.clone();
        let now = (self.clock)();
        expire_run_evidence(&mut data, now)?;
        let fleet = build_fleet_state(&data, &Null, &Float(now)).map_err(|e| ProbeError {
            code: e.code,
            message: e.message.into(),
        })?;
        if let Some(inference) = field_mut(&mut data, "inference") {
            expire_map(inference, &Float(now))?;
            project_snapshot(&mut data)?;
        }
        let elapsed = now - numeric(required(&data, "sampledAt")?).map_err(snapshot_error)?;
        if let Some(machines @ Array(_)) = field_mut(&mut data, "machines") {
            let rows = records(machines)?;
            let previous: Vec<_> = rows
                .iter()
                .map(|r| (get(r, "state").clone(), get(r, "reasonCode").clone()))
                .collect();
            expire_machines(machines, &Float(now)).map_err(snapshot_error)?;
            let rows = rows_mut(&mut data, "machines");
            for (row, (prior, reason)) in rows.iter_mut().zip(previous) {
                hash_key(get(row, "reasonCode"))?;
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
            let liveness = host_liveness(rows)?;
            data.set("liveness", liveness);
        }
        expire_models(&mut data, now, elapsed)?;
        data.set("fleetState", fleet.clone());
        let diagnostics = get(&data, "collectorDiagnostics").clone();
        if let Some(inference @ Object(_)) = field_mut(&mut data, "inference") {
            update(
                inference,
                [("fleetState", fleet), ("collectorDiagnostics", diagnostics)],
            );
        }
        Ok(Some(data))
    }

    // server.py: def wait_for_change(self, last_sequence, timeout)
    pub fn wait_for_change(
        &self,
        last_sequence: u64,
        timeout: Duration,
    ) -> Outcome<(Option<Value>, u64)> {
        self.wait_for_change_with_limit(last_sequence, timeout, depth::SAMPLE_EDGES)
    }

    // server.py: def stream(self)
    pub fn wait_for_stream(&self, last_sequence: u64) -> Outcome<(Option<Value>, u64)> {
        self.wait_for_change_with_limit(last_sequence, Duration::from_secs(1), depth::HTTP_EDGES)
    }

    // server.py: def wait_for_change(self, last_sequence, timeout)
    fn wait_for_change_with_limit(
        &self,
        last_sequence: u64,
        timeout: Duration,
        max_edges: usize,
    ) -> Outcome<(Option<Value>, u64)> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |s| {
                s.snapshot.is_none() || s.sequence == last_sequence
            })
            .unwrap_or_else(|error| {
                let (mut state, timeout) = error.into_inner();
                self.reset(&mut state);
                (state, timeout)
            });
        if state.snapshot.as_ref().is_none_or(|snapshot| {
            state.sequence == last_sequence && !get(snapshot, "machines").truthy()
        }) {
            return Ok((None, last_sequence));
        }
        Ok((self.read_locked(&state, max_edges)?, state.sequence))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_inventory_withdraws_route_readiness() {
        let mut data = Value::object(vec![
            ("sampledAt", Float(100.0)),
            ("liveness", host_liveness(&[]).unwrap()),
            ("models", Array(vec![])),
            (
                "components",
                Array(vec![Value::object(vec![
                    ("id", s("nisi")),
                    ("state", s("ready")),
                    ("authorModel", s("m1")),
                    ("reviewerModel", s("m1")),
                ])]),
            ),
        ]);
        expire_models(&mut data, 160.0, 60.0).unwrap();
        let route = &list(&data, "components")[0];
        assert_eq!(string(route, "state"), Some("unknown"));
        assert_eq!(route.get("authorModel"), Some(&Null));
        assert_eq!(route.get("reviewerModel"), Some(&Null));
    }
}
