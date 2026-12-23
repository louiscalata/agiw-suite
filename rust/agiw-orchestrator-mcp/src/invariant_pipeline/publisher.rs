use super::*;
use crate::mem_guard_common::number_in;

// server.py: def source_current(source)
fn current(source: &Value) -> bool {
    let limit = if text(get(source, "id")) == Some("windows-worker") {
        60.
    } else {
        30.
    };
    let age = source
        .get("observationAgeSeconds")
        .or_else(|| source.get("ageSeconds"));
    matches!(text(get(source, "state")), Some("live" | "recorded"))
        && (age.is_none() || number_in(age, 0., limit).is_some())
        && get(source, "complete") != &Bool(false)
        && get(source, "truncated") != &Bool(true)
}

// server.py: def enforce_snapshot_evidence(data)
fn enforce(snap: &mut Value) {
    let sources = array(get(snap, "sources"));
    let known = |key| {
        sources
            .iter()
            .any(|r| text(get(r, "id")) == Some(key) && current(r))
    };
    let windows = sources
        .iter()
        .any(|r| text(get(r, "platform")) == Some("windows") && current(r));
    let (cli, api, router, worker, callers, jobs) = (
        known("lms-ps"),
        known("lmstudio-api"),
        known("pipeline-router"),
        known("windows-worker"),
        known("local-callers"),
        known("windows-jobs"),
    );
    for row in rows_mut(snap, "models") {
        if text(get(row, "host")) != Some("mac") {
            continue;
        }
        if !(cli || api)
            || !matches!(get(row, "loaded"), Bool(_))
            || number_in(row.get("ageSeconds"), 0., 3.).is_none()
        {
            update(
                row,
                [("loaded", Null), ("state", s("unknown")), ("queued", Null)],
            );
        }
        if !cli {
            let state = match get(row, "loaded") {
                Bool(true) => "loaded",
                Bool(false) => "unloaded",
                _ => "unknown",
            };
            update(row, [("state", s(state)), ("queued", Null)]);
        }
    }
    if !router {
        snap.set(
            "pipeline",
            Value::object(vec![
                ("status", s("unknown")),
                ("runId", Null),
                ("pipelines", Array(vec![])),
                ("reason", s("Route observation unavailable or incomplete")),
            ]),
        );
    }
    if !windows {
        snap.set("windowsLive", Null);
    }
    if !worker {
        snap.set(
            "windowsWorker",
            Value::object(vec![
                ("state", s("unknown")),
                ("ageSeconds", Null),
                ("detail", s("Worker observation unavailable or incomplete")),
            ]),
        );
    }
    if !callers {
        snap.set("localCallers", Null);
    }
    if !jobs {
        let availability = Value::object(vec![
            ("state", s("unknown")),
            ("reason", s("Job source unavailable or incomplete")),
        ]);
        update(
            field_mut(snap, "windowsJobs"),
            [
                ("availability", availability),
                ("liveAvailable", Bool(false)),
            ],
        );
    }
    for row in rows_mut(snap, "sources") {
        if text(get(row, "state")) == Some("live") && !current(row) {
            row.set("state", s("unavailable"));
        }
    }
}

// server.py: def host_liveness(machines)
fn liveness(machines: &Value) -> Value {
    let mut table = Value::object(
        machine_state::FRESH_SECONDS
            .into_iter()
            .map(|(platform, limit)| {
                (
                    platform,
                    Value::object(vec![("freshForSeconds", Float(limit))]),
                )
            })
            .collect(),
    );
    let mut seen = std::collections::HashSet::new();
    for row in array(machines) {
        let (Some(host), Some(platform)) = (
            text(get(row, "host")),
            machine_state::platform_name(get(row, "platform")),
        ) else {
            continue;
        };
        let (_, limit) = machine_state::FRESH_SECONDS
            .into_iter()
            .find(|(name, _)| *name == platform)
            .expect("known machine platform");
        let mut entry = Value::object(vec![
            ("state", get(row, "state").clone()),
            ("reasonCode", get(row, "reasonCode").clone()),
            ("ageSeconds", get(row, "ageSeconds").clone()),
            ("freshForSeconds", Float(limit)),
        ]);
        table.set(format!("{platform}:{host}"), entry.clone());
        if !seen.insert(host) {
            entry = Value::object(vec![
                ("state", s("unknown")),
                ("reasonCode", s("identity_mismatch")),
                ("freshForSeconds", Null),
            ]);
        }
        table.set(host, entry);
    }
    table
}

// server.py: def row_is_live(row, liveness)
fn row_is_live(row: &Value, table: &Value) -> bool {
    let host = text(get(row, "host")).expect("model host");
    let entry = match text(get(row, "platform")) {
        Some(platform) if !platform.is_empty() => get(table, &format!("{platform}:{host}")),
        _ => get(table, host),
    };
    number(entry.get("freshForSeconds")).is_some_and(|limit| {
        limit.is_finite() && number_in(row.get("ageSeconds"), 0., limit).is_some()
    }) && entry
        .get("state")
        .is_none_or(|state| text(state) == Some("up"))
        && text(get(entry, "inventoryScope")) != Some("configured-lanes")
}

// server.py: def publish(self, data, *, partial=False)
fn model_counts(snap: &Value, cli: bool, api: bool) -> (Value, Value) {
    let table = get(snap, "liveness");
    let local = array(get(snap, "machines")).iter().find(|machine| {
        text(get(machine, "host")) == Some("mac") && text(get(machine, "platform")) == Some("mac")
    });
    let mut inventory = cli || api;
    let mut activity = cli;
    let mut peer_activity = cli;
    let (mut active, mut loaded) = (0, 0);
    for row in array(get(snap, "models")) {
        if get(row, "representedByInstances").truthy() {
            continue;
        }
        let host = text(get(row, "host")).expect("model host");
        let mac = host == "mac";
        let live = row_is_live(row, table);
        let state = text(get(row, "state"));
        let busy = matches!(state, Some("busy" | "generating"));
        let resident = get(row, "loaded");
        let source_known = if mac {
            inventory &= matches!(resident, Bool(_))
                && get(row, "inventoryComplete") != &Bool(false)
                && number_in(row.get("ageSeconds"), 0., 3.).is_some();
            text(get(row, "source")) == Some("lms-ps")
        } else {
            text(get(get(table, host), "state")) == Some("up")
        };
        let known = resident == &Bool(false)
            || (resident == &Bool(true) && source_known && live && (busy || state == Some("idle")));
        activity &= known;
        if !mac {
            peer_activity &= known;
        }
        if live && (!mac || local.is_none()) {
            active += usize::from(busy);
            loaded += usize::from(resident == &Bool(true));
        }
    }
    activity &= inventory;
    inventory &= activity || api;
    if let Some(local) = local {
        let complete = get(local, "modelsComplete") == &Bool(true);
        let total = |key, count, known| {
            let value = get(local, key);
            if known && complete && value != &Null {
                crate::python_sum::sum([value, &num(count)]).expect("model count")
            } else {
                Null
            }
        };
        let up = text(get(local, "state")) == Some("up");
        return (
            total("busyCount", active, peer_activity && up),
            total("loadedCount", loaded, inventory),
        );
    }
    (
        if activity { num(active) } else { Null },
        if inventory { num(loaded) } else { Null },
    )
}

// server.py: def expire_run_evidence(data, now)
fn expire_runs(activity: &mut Value, now: f64) {
    let valid =
        |stamp: Option<&Value>| number(stamp).is_some_and(|at| (-1.0..=3.).contains(&(now - at)));
    let current = field_mut(activity, "currentEvidence");
    if !valid(current.get("observedAt")) {
        // A producer that never observed the inventory says why; keep its reason.
        let reason = if get(current, "observedAt") == &Null
            && get(current, "complete") == &Bool(false)
            && get(current, "reason").truthy()
        {
            get(current, "reason").clone()
        } else {
            s("Run inventory stale or timestamp unavailable")
        };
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
    if !valid(activity.get("sampledAt")) {
        activity.set("complete", Bool(false));
    }
}

// server.py: def _read_locked(self)
fn read(mut snap: Value, now: f64) -> Value {
    if snap.contains_key("activity") {
        expire_runs(field_mut(&mut snap, "activity"), now);
    }
    let fleet =
        crate::fleet_state::build_fleet_state(&snap, &Null, &Float(now)).expect("fixture fleet");
    let machines = field_mut(&mut snap, "machines");
    let prior = array(machines)
        .iter()
        .map(|m| (get(m, "state").clone(), get(m, "reasonCode").clone()))
        .collect::<Vec<_>>();
    machine_state::expire_machines(machines, &Float(now)).expect("machine expiry");
    let Array(rows) = machines else {
        unreachable!()
    };
    for (row, (state, reason)) in rows.iter_mut().zip(prior) {
        if matches!(text(get(row, "reasonCode")), Some("stale" | "clock_skew"))
            && (get(row, "state") != &state || get(row, "reasonCode") != &reason)
        {
            update(row, [("lastState", state), ("lastReasonCode", reason)]);
        }
    }
    snap.set("liveness", liveness(get(&snap, "machines")));
    if now - number(snap.get("sampledAt")).expect("sample time") > 3. {
        snap.set("activityKnown", Bool(false));
    }
    snap.set("fleetState", fleet);
    snap
}

// server.py: def publish(self, data, *, partial=False)
pub fn publish(mut snap: Value, read_now: f64) -> Value {
    enforce(&mut snap);
    let sampled_at = snap.get("sampledAt").expect("sample time").clone();
    for machine in rows_mut(&mut snap, "machines") {
        if get(machine, "observedAt") == &Null {
            if let Some(age) = number(machine.get("ageSeconds")).filter(|v| v.is_finite()) {
                let at = number(Some(&sampled_at)).expect("sample time") - age;
                machine.set("observedAt", Value::string(try_iso(at).unwrap_or_default()));
            }
        }
    }
    let machines = field_mut(&mut snap, "machines");
    machine_state::expire_machines(machines, &sampled_at).expect("machine expiry");
    let table = liveness(machines);
    let sources = rows_mut(&mut snap, "sources");
    for row in sources.iter_mut() {
        if matches!(
            text(get(row, "id")),
            Some("lms-ps" | "lmstudio-api" | "local-callers")
        ) && text(get(row, "state")) == Some("live")
            && number_in(row.get("ageSeconds"), 0., 3.).is_none()
        {
            update(
                row,
                [
                    ("state", s("unavailable")),
                    (
                        "detail",
                        s("Current observation unknown: invalid or expired age"),
                    ),
                ],
            );
        }
    }
    let live = |key| {
        sources.iter().any(|r| {
            text(get(r, "id")) == Some(key)
                && text(get(r, "state")) == Some("live")
                && get(r, "modelsComplete") != &Bool(false)
        })
    };
    let (cli, api, callers) = (live("lms-ps"), live("lmstudio-api"), live("local-callers"));
    for row in rows_mut(&mut snap, "models") {
        if !row_is_live(row, &table) {
            update(
                row,
                [("loaded", Null), ("state", s("unknown")), ("queued", Null)],
            );
            if matches!(row.get("metadata"), Some(Object(_))) {
                update(
                    field_mut(row, "metadata"),
                    [("loadedInstances", Null), ("loadedInstanceCount", Null)],
                );
            }
            row.set("loadedInstanceIds", Null);
        }
    }
    snap.set("liveness", table);
    if !callers {
        snap.set("localCallers", Null);
    }
    let pipe = field_mut(&mut snap, "pipeline");
    if get(pipe, "pipelinesComplete") == &Bool(false) || get(pipe, "runsTruncated") == &Bool(true) {
        pipe.set("pipelinesComplete", Bool(false));
        let positive = matches!(text(get(pipe, "status")), Some("running" | "queued"))
            && get(pipe, "runId").truthy();
        let detail = "Current route inventory unavailable or incomplete";
        if !positive {
            update(pipe, [("status", s("unknown")), ("detail", s(detail))]);
        }
        let online = field_mut(&mut snap, "onlineCodeMode");
        online.set("runCountsComplete", Bool(false));
        if !positive {
            update(
                online,
                [
                    ("state", s("unknown")),
                    ("active", Null),
                    ("taskState", s("unknown")),
                    ("evidence", s(detail)),
                ],
            );
        }
    }
    let (active, loaded) = model_counts(&snap, cli, api);
    let activity = active != Null;
    let point = Value::object(vec![
        ("at", sampled_at),
        ("active", active),
        ("loaded", loaded),
    ]);
    update(
        &mut snap,
        [
            ("activityKnown", Bool(activity)),
            ("sequence", num(1)),
            ("history", Array(vec![point])),
            ("events", Array(vec![])),
            ("intervalSeconds", num(1)),
            ("collectorDiagnostics", Array(vec![])),
        ],
    );
    read(snap, read_now)
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
pub(super) fn presence(snap: &Value) -> Result<Value, &'static str> {
    let local = &array(get(snap, "machines"))[0];
    if text(get(local, "state")) != Some("up") || get(local, "modelsComplete") != &Bool(true) {
        return Err("Mac model inventory incomplete");
    }
    let live = |key| {
        array(get(snap, "sources"))
            .iter()
            .any(|row| text(get(row, "id")) == Some(key) && text(get(row, "state")) == Some("live"))
    };
    let known = get(snap, "activityKnown") == &Bool(true);
    let api = live("lmstudio-api");
    let cli = live("lms-ps");
    if !known && !api && !cli {
        return Err(
            "Mac model inventory unknown (LM Studio inventory and activity both unavailable)",
        );
    }
    let mut models = vec![];
    let mut complete = true;
    for row in array(get(snap, "models")) {
        let loaded = match get(row, "loaded") {
            Bool(value) => *value,
            _ => return Err("Mac model loaded state unknown"),
        };
        complete &= get(row, "inventoryComplete") != &Bool(false);
        let state = match text(get(row, "state")) {
            Some(v @ ("generating" | "busy" | "queued" | "idle")) if known && loaded => v,
            _ => "unknown",
        };
        models.push(Value::object(vec![
            ("id", get(row, "id").clone()),
            ("aliases", Array(vec![])),
            ("host", s("mac")),
            ("loadedState", s(if loaded { "loaded" } else { "inactive" })),
            ("activity", s(state)),
            ("slotsBusy", Null),
            ("slotsTotal", Null),
        ]));
    }
    let mut doc = Value::object(vec![
        ("schemaVersion", num(1)),
        ("kind", s("agiw-peer")),
        ("host", s("fixture-mac")),
        ("platform", s("mac")),
        ("edition", s("mac")),
        ("version", Null),
        (
            "observedAt",
            Value::string(
                machine_state::utc_iso_milliseconds(&Float(NOW)).expect("fixture timestamp"),
            ),
        ),
        ("observedUnix", Float(NOW)),
        ("health", s(if known { "ok" } else { "degraded" })),
        ("models", Array(models)),
    ]);
    if api && complete {
        doc.set("modelsTotal", num(array(get(&doc, "models")).len()));
    }
    let components = Array(vec![
        Value::object(vec![
            ("id", s("nisi")),
            ("label", s("Nisi route adapter")),
            ("state", s("unknown")),
            ("detail", s("Nisi Inference state not known on this Mac")),
        ]),
        Value::object(vec![
            ("id", s("jev")),
            ("label", s("Jev")),
            ("state", s("unavailable")),
            ("detail", s("No Jev opt-in on this Mac")),
            ("lastJudgedAgeSeconds", Null),
        ]),
    ]);
    update(
        &mut doc,
        [
            ("loadedListComplete", Bool(complete && (api || cli))),
            ("gpus", Array(vec![])),
            (
                "memory",
                Value::object(vec![("level", Null), ("availablePercent", Null)]),
            ),
            (
                "dashboard",
                Value::object(vec![("bind", s("loopback")), ("port", Null)]),
            ),
            (
                "reads",
                Array(vec![s("agiw-peers"), s("windows-status.json")]),
            ),
            ("components", components),
        ],
    );
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{loads, Parsed, LOADS};

    fn parse(text: &str) -> Value {
        match loads(text, LOADS) {
            Parsed::Value(value) => value,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    // server.py: def expire_run_evidence(data, now)
    fn expiry_keeps_the_producer_reason() {
        let mut activity = parse(
            r#"{"currentEvidence":{"observedAt":null,"complete":false,"reason":"producer supplied"}}"#,
        );
        expire_runs(&mut activity, 100.0);
        assert_eq!(
            get(get(&activity, "currentEvidence"), "reason"),
            &s("producer supplied")
        );
    }
}
