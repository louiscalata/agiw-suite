use super::{
    activity_is_known, field_mut, memory_sample, note_suppressed, router_run_inventory, string,
    verified_direct_lmstudio_listener, verified_direct_lmstudio_port, SnapshotStore,
    FULL_SAMPLE_MAX_AGE,
};
use crate::client_models::ClientRows;
use crate::eci_fast_check::values::{get, s, without};
use crate::inference_collect::{collector_diagnostic, vram_from_reading, Outcome, ProbeError};
use crate::inference_stats::{records, required, type_name};
use crate::json::Value::{self, Array, Bool, Float, Null, Object};
use crate::live_feed::{shift_ages, LiveFeed, Sources};
use crate::local_callers::LocalCallers;
use crate::machine_state::numeric;
use std::path::Path;

pub const TICK: f64 = 0.15;
pub const FULL_INTERVAL: f64 = 1.0;

pub trait Runtime {
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn home(&self) -> &Path;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn is_set(&self) -> bool;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn wait(&mut self, seconds: f64);
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn monotonic(&self) -> f64;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn time(&self) -> f64 {
        super::store::wall_time()
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn sources(&mut self) -> &mut impl Sources;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn collect_snapshot(&mut self) -> Outcome<Value>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn capability(&mut self) -> Outcome<Value> {
        Ok(crate::model_control::capability(self.home()))
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn mac_gpu(&mut self) -> Outcome<(Value, Value)> {
        let (reading, source) = crate::gpu_probe::mac_gpu();
        Ok((reading.unwrap_or(Null), source))
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn ensure_guard(&mut self, watchdog: bool);
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn guard_sample(
        &mut self,
        gpu: &Value,
        models: Option<&[Value]>,
        pair: Option<&Value>,
        live: bool,
    ) -> Option<(Value, Value)>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn remote_config(&mut self) -> Outcome<Value>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn replaces_legacy_pc(&mut self, config: &Value) -> Outcome<bool>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn tunnel_targets(&mut self) -> Outcome<(Value, Value)>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn attach(&mut self, data: &mut Value, previous: &Value, options: &Value) -> Outcome<()>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn last_router_observation(&self) -> Value;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn collect_clients(&mut self) -> Outcome<ClientRows>;
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn auto_unload_state(&mut self) -> Outcome<Option<Value>> {
        Ok(None)
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn presence_sources(&mut self) -> Outcome<Vec<Value>> {
        Ok(Vec::new())
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn model_state(&mut self) -> Outcome<Value> {
        Ok(Null)
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn reconcile(&mut self, _operation: &Value) -> Outcome<()> {
        Err(super::snapshot_error("RUNTIMEERROR"))
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn offer(&mut self, _store: &SnapshotStore) -> Outcome<()> {
        Ok(())
    }
    // server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
    fn tick(&mut self, _data: &Value) -> Outcome<()> {
        Ok(())
    }
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn diagnostic(stage: &str, error: &ProbeError, now: f64) -> Value {
    collector_diagnostic(
        &s(stage),
        error,
        &Float(now),
        &Null,
        super::store::wall_time,
    )
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn extend(
    data: &mut Value,
    name: &'static str,
    rows: impl IntoIterator<Item = Value>,
) -> Outcome<()> {
    let Some(Array(target)) = field_mut(data, name) else {
        let wrong = required(data, name)?;
        return Err(ProbeError {
            code: "ATTRIBUTEERROR",
            message: format!("'{}' object has no attribute 'extend'", type_name(wrong)).into(),
        });
    };
    target.extend(rows);
    Ok(())
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn gather(
    runtime: &mut impl Runtime,
    callers: &mut LocalCallers<'_>,
    data: &mut Value,
    stage: &mut &'static str,
    diagnostics: Vec<Value>,
) -> Outcome<Value> {
    *data = runtime.collect_snapshot()?;
    data.set("fullSampledAt", required(data, "sampledAt")?.clone());
    data.set("collectorDiagnostics", Array(diagnostics));
    *stage = "model_control";
    data.set("modelControl", runtime.capability()?);
    *stage = "mac_gpu";
    let (gpu, source) = runtime.mac_gpu()?;
    let total = get(&gpu, "unifiedMemoryCeilingBytes");
    let mut vram = vram_from_reading(get(&gpu, "inUseBytes"), total);
    if vram == Null {
        vram = vram_from_reading(get(&gpu, "allocatedBytes"), total);
    }
    data.set("macGpu", gpu);
    let states = super::source_states(records(required(data, "sources")?)?)?;
    let models = data.get("models").map_or(Ok(&[][..]), records)?;
    let known = activity_is_known(models, &states, None)?;
    *stage = "local_callers";
    let port = verified_direct_lmstudio_port(data).map_or(Null, |p| Value::integer(p.into()));
    let listener =
        verified_direct_lmstudio_listener(data).map(|(pid, name)| [pid, Value::string(name)]);
    let (rows, caller_source) = callers.sample(
        models,
        &port,
        listener.as_ref().map(|v| v.as_slice()),
        &Bool(known),
    );
    data.set("localCallers", rows.map_or(Null, Array));
    extend(data, "sources", [source, caller_source])?;
    Ok(vram)
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn unavailable(data: &mut Value, stage: &str, error: &ProbeError, now: f64) -> Outcome<()> {
    let (id, label, detail) = match stage {
        "client_metadata" => (
            "client-metadata",
            "Client metadata",
            "Client model records unavailable",
        ),
        "presence_sources" => (
            "agiw-presence",
            "AGIW presence (share)",
            "Presence publisher state unreadable",
        ),
        _ => return Err(error.clone()),
    };
    let row = Value::object(vec![
        ("id", s(id)),
        ("label", s(label)),
        ("state", s("error")),
        ("ageSeconds", Null),
        ("detail", s(detail)),
    ]);
    extend(data, "sources", [row])?;
    extend(
        data,
        "collectorDiagnostics",
        [diagnostic(stage, error, now)],
    )
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn full(
    store: &SnapshotStore,
    runtime: &mut impl Runtime,
    callers: &mut LocalCallers<'_>,
    feed: &mut LiveFeed<'_>,
    stage: &mut &'static str,
) -> Outcome<()> {
    let mut diagnostics = Vec::new();
    let prints = feed
        .fingerprints()
        .map_err(|error| diagnostics.push(diagnostic("fingerprints", &error, runtime.time())))
        .ok();
    let mut data = Object(vec![]);
    let pending = gather(runtime, callers, &mut data, stage, diagnostics);
    if !matches!(data, Object(_)) {
        data = Object(vec![]);
    }
    let (memory, source) = memory_sample(&data, runtime.time(), |gpu, models, pair, live| {
        // A watchdog panic may interrupt a pause or resume operation.
        crate::catch_panic(|| runtime.guard_sample(gpu, models, pair, live))
            .unwrap_or_else(|_| std::process::exit(1))
    });
    let vram = pending?;
    data.set("memory", memory);
    extend(&mut data, "sources", [source])?;
    *stage = "remote_config";
    let config = runtime.remote_config()?;
    *stage = "tunnels";
    let (status, rows) = if runtime.replaces_legacy_pc(&config)? {
        (Null, Array(vec![]))
    } else {
        runtime.tunnel_targets()?
    };
    *stage = "inference";
    let options = Value::object(vec![
        ("targets", rows),
        ("tunnel", status),
        ("vram", vram),
        ("remote_config", config),
    ]);
    let previous = store.read()?.unwrap_or(Null);
    runtime.attach(&mut data, get(&previous, "inference"), &options)?;
    *stage = "activity";
    let inventory = router_run_inventory(&data, &runtime.last_router_observation())?;
    let activity = runtime.sources().collect_activity(Some(&inventory))?;
    data.set("activity", without(&activity, "sources"));
    extend(
        &mut data,
        "sources",
        records(required(&activity, "sources")?)?.iter().cloned(),
    )?;
    match runtime.collect_clients() {
        Ok((clients, sources)) => {
            data.set("clients", Array(clients));
            extend(&mut data, "sources", sources)?;
        }
        Err(error) => {
            data.set("clients", Array(vec![]));
            unavailable(&mut data, "client_metadata", &error, runtime.time())?;
        }
    }
    *stage = "auto_unload_state";
    if let Some(state) = runtime.auto_unload_state()? {
        data.set("autoUnload", state);
    }
    match runtime.presence_sources() {
        Ok(rows) => extend(&mut data, "sources", rows)?,
        Err(error) => unavailable(&mut data, "presence_sources", &error, runtime.time())?,
    }
    *stage = "snapshot_publish";
    store.publish(&data, false)?;
    *stage = "model_reconcile";
    let state = runtime.model_state()?;
    if string(&state, "settlement") == Some("unconfirmed") && !get(&state, "workerActive").truthy()
    {
        if let Err(error) = runtime.reconcile(required(&state, "operationId")?) {
            if error.code != "CONTROLERROR" {
                return Err(error);
            }
        }
    }
    if let Err(error) = runtime.offer(store) {
        if let Some(row) = note_suppressed("publisher.offer", error.code) {
            super::stderr_diagnostic(row);
        }
    }
    if let Some(prints) = prints {
        *stage = "fingerprint_baseline";
        feed.set_baseline(prints);
    }
    *stage = "auto_unload_tick";
    runtime.tick(&data)
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
fn partial(
    store: &SnapshotStore,
    runtime: &mut impl Runtime,
    feed: &mut LiveFeed<'_>,
) -> Outcome<()> {
    let (groups, prints) = feed.changed()?;
    if groups.is_empty() {
        return Ok(());
    }
    let Some(snapshot) = store.read()? else {
        return Ok(());
    };
    let last = snapshot
        .get("fullSampledAt")
        .map_or(Ok(0.), numeric)
        .map_err(super::snapshot_error)?;
    if runtime.time() - last <= FULL_SAMPLE_MAX_AGE {
        let now = Float(runtime.time());
        let (mut data, delta) =
            feed.overlay_with_delta(&snapshot, &groups, now, runtime.sources())?;
        if let Some(shared_fleet) =
            field_mut(&mut data, "inference").and_then(|doc| field_mut(doc, "fleetState"))
        {
            let twice_aged = shift_ages(shared_fleet, &delta)?.clone();
            data.set("fleetState", twice_aged);
        }
        store.publish(&data, true)?;
        feed.set_baseline(prints);
    }
    Ok(())
}

// server.py: def sample(store, stop, feed=None, tick=0.15, full_interval=1.0, guard=None, auto_unloader=None, publisher=None, model_controller=None)
pub fn sample(
    store: &SnapshotStore,
    runtime: &mut impl Runtime,
    feed: Option<&mut LiveFeed<'_>>,
    tick: f64,
    full_interval: f64,
) -> Outcome<()> {
    let home = runtime.home().to_owned();
    let mut default_feed = LiveFeed::new(move || Ok(crate::live_feed::paths(&home)));
    let feed = match feed {
        Some(custom) => custom,
        None => &mut default_feed,
    };
    let mut callers = LocalCallers::default();
    let mut initialized = false;
    let mut next_full = 0.;
    while !runtime.is_set() {
        let step = crate::catch_panic(|| -> Outcome<()> {
            if !initialized {
                runtime.ensure_guard(false);
                initialized = true;
            }
            let started = runtime.monotonic();
            let mut stage = "stream_overlay";
            let result = if started < next_full {
                partial(store, runtime, feed)
            } else {
                next_full = started + full_interval;
                stage = "collect_snapshot";
                full(store, runtime, &mut callers, feed, &mut stage)
            };
            if let Err(error) = result {
                store.publish_error(stage, error.code)?;
            }
            Ok(())
        });
        if let Ok(Err(error)) = step {
            return Err(error);
        }
        let delay = crate::catch_panic(|| tick.min(next_full - runtime.monotonic()).max(0.02));
        if step.is_err() || delay.is_err() {
            store.invalidate();
            callers = LocalCallers::default();
        }
        runtime.wait(delay.unwrap_or(tick.max(0.02)));
    }
    Ok(())
}
