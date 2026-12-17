use super::*;
use crate::eci_fast_check::values::subset;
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
    for row in array(machines) {
        let host = text(get(row, "host")).expect("machine host");
        let platform = text(get(row, "platform")).expect("machine platform");
        let mut entry = subset(row, "state reasonCode ageSeconds");
        entry.set("freshForSeconds", get(row, "freshForSeconds").clone());
        table.set(&format!("{platform}:{host}"), entry.clone());
        table.set(host, entry);
    }
    table
}

// server.py: def expire_run_evidence(data, now)
fn expire_runs(activity: &mut Value, now: f64) {
    let valid =
        |stamp: Option<&Value>| number(stamp).is_some_and(|at| (-1.0..=3.).contains(&(now - at)));
    let current = field_mut(activity, "currentEvidence");
    if !valid(current.get("observedAt")) {
        update(
            current,
            [
                ("complete", Bool(false)),
                ("count", Null),
                ("running", Null),
                ("queued", Null),
                ("reason", s("Run inventory stale or timestamp unavailable")),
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
    if now - NOW > 3. {
        snap.set("activityKnown", Bool(false));
    }
    snap.set("fleetState", fleet);
    snap
}

// server.py: def publish(self, data, *, partial=False)
pub fn publish(mut snap: Value, read_now: f64) -> Value {
    enforce(&mut snap);
    let machines = field_mut(&mut snap, "machines");
    machine_state::expire_machines(machines, &Float(NOW)).expect("machine expiry");
    let table = liveness(machines);
    snap.set("liveness", table);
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
    if !callers {
        snap.set("localCallers", Null);
    }
    let local = &array(get(&snap, "machines"))[0];
    let up = text(get(local, "state")) == Some("up");
    let complete = get(local, "modelsComplete") == &Bool(true);
    let busy = get(local, "busyCount").clone();
    let loaded = get(local, "loadedCount").clone();
    let activity = cli && up && complete && busy != Null;
    let mut inventory = (activity || api) && complete && loaded != Null;
    for row in rows_mut(&mut snap, "models") {
        if !up || number_in(row.get("ageSeconds"), 0., 3.).is_none() {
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
        inventory &= get(row, "representedByInstances").truthy()
            || (matches!(get(row, "loaded"), Bool(_))
                && get(row, "inventoryComplete") != &Bool(false));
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
    let point = Value::object(vec![
        ("at", Float(NOW)),
        ("active", if activity { busy } else { Null }),
        ("loaded", if inventory { loaded } else { Null }),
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
            Value::String(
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
