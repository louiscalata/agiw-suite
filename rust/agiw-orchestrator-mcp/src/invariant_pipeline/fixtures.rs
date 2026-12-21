use super::*;
use crate::activity;
use crate::invariant_dimensions::{activity_sample, directory, prepare_activity, write_file};
use crate::telemetry_records::age;
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

// invariant_pipeline.py: def activity_fixture(root, mode=None)
pub fn activity_fixture(root: &Path, mode: Option<&str>) -> Value {
    let home = root.join(format!(
        "activity-{}",
        mode.filter(|m| MODES.contains(m)).unwrap_or("None")
    ));
    let journal = home.join(".local/state/codemode-router");
    let archive = journal.join("archive");
    directory(&journal.join("active"));
    if mode != Some("missing") {
        prepare_activity(&home);
        let result = Value::object(vec![
            ("kind", s("codemode.router.v1")),
            ("runId", s("archive-fixture")),
            ("status", s("RESPONSE_VALIDATED")),
        ]);
        let offset = match mode {
            Some("stale") => -600.,
            Some("future") => 600.,
            _ => -1.,
        };
        let record = Value::object(vec![
            ("runId", s("archive-fixture")),
            ("finishedUnix", Float(NOW + offset)),
            ("result", result),
        ]);
        let body = if mode == Some("malformed") {
            "{bad".into()
        } else {
            json::dumps(&record, json::DUMPS_COMPACT)
        };
        write_file(&archive.join("archive-fixture.json"), &body, 1.);
        if mode == Some("partial") {
            write_file(&archive.join("broken.json"), "{}", 0.);
        }
        if matches!(mode, Some("hidden" | "unreadable")) {
            fs::set_permissions(&archive, fs::Permissions::from_mode(0o755)).expect("archive mode");
        }
    }
    let mut result = activity_sample(&home, vec![], 0, 0);
    if mode == Some("capped") {
        let listing = activity::listing(vec![], true);
        rows_mut(&mut result, "sources")[2] = activity::history_source(
            "router-archive",
            "Recent completed routes",
            Some(&listing),
            &[],
        );
        update(
            &mut result,
            [
                ("runs", Array(vec![])),
                ("historyKeys", Array(vec![])),
                ("complete", Bool(false)),
                (
                    "historyBound",
                    activity::history_bound(&[&listing], &[], NOW, false),
                ),
            ],
        );
    }
    if mode == Some("stale") {
        result.set("sampledAt", Float(NOW - 600.));
    }
    result
}

// invariant_pipeline.py: def worker(mode=None, root=None)
pub fn worker(mode: Option<&str>, root: &Path) -> (Value, Value) {
    let cmd = root.join("worker-fixture");
    if !cmd.exists() {
        write_file(&cmd, "fixture only; never executed", 0.);
        fs::set_permissions(&cmd, fs::Permissions::from_mode(0o700)).expect("worker mode");
    }
    let heartbeat = match mode {
        Some("missing" | "unreadable" | "hidden" | "malformed" | "partial" | "capped") => None,
        Some("stale") => Some(NOW - 600.),
        Some("future") => Some(NOW + 600.),
        _ => Some(NOW),
    };
    let elapsed = heartbeat.and_then(|when| age(&Float(when), NOW));
    let advertised = elapsed.is_some_and(|t| t <= 60.);
    let (state, detail) = if advertised {
        (
            "recorded",
            "Recent registered Windows worker heartbeat; inventory only, inference unknown",
        )
    } else if heartbeat.is_some() {
        ("unavailable", "Windows worker heartbeat not yet verified")
    } else {
        (
            "error",
            "Windows worker probe inconclusive; heartbeat availability unknown",
        )
    };
    let row = Value::object(vec![
        (
            "state",
            s(if advertised { "advertised" } else { "unknown" }),
        ),
        ("ageSeconds", elapsed.map_or(Null, Float)),
        (
            "modelsAdvertised",
            Array(if advertised { vec![s(MODEL)] } else { vec![] }),
        ),
        ("modelCount", if advertised { num(1) } else { Null }),
        ("detail", s(detail)),
        ("stuckReaders", num(0)),
        ("lanes", Null),
        ("lanesError", Null),
        ("workerVersion", Null),
        ("gpus", Null),
    ]);
    let source = Value::object(vec![
        ("id", s("windows-worker")),
        ("label", s("Windows worker")),
        ("state", s(state)),
        ("ageSeconds", elapsed.map_or(Null, Float)),
        ("detail", s(detail)),
    ]);
    (row, source)
}

// telemetry_router_projection.py: def _pipeline_initial()
pub fn pipeline_initial() -> Value {
    let steps = [
        ("intake", "Intake"),
        ("preflight", "Preflight"),
        ("backend_draft", "Author"),
        ("backend_answer", "Author"),
        ("backend_review", "Review"),
        ("validation", "Validation"),
        ("checks", "Checks"),
        ("mac_return", "Return"),
        ("final_validation", "Final validation"),
    ];
    Value::object(vec![
        ("runId", Null),
        ("status", s("unknown")),
        ("stage", Null),
        ("recoveryRequired", Bool(false)),
        ("pendingMarkerObserved", Bool(false)),
        ("ageSeconds", Null),
        ("pendingMarkerAgeSeconds", Null),
        ("pendingMarkerOwner", Null),
        ("pendingMarkerAttributedTo", Null),
        ("pendingMarkerForeign", Bool(false)),
        ("pendingMarkerUnreadable", Bool(false)),
        ("queuePhase", Null),
        ("queueResource", Null),
        (
            "steps",
            Array(
                steps
                    .into_iter()
                    .map(|(id, label)| {
                        Value::object(vec![
                            ("id", s(id)),
                            ("label", s(label)),
                            ("state", s("pending")),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "usage",
            Value::object(vec![
                ("inputTokens", Null),
                ("outputTokens", Null),
                ("totalTokens", Null),
            ]),
        ),
        ("authorModel", Null),
        ("reviewerModel", Null),
        ("pipelines", Array(vec![])),
    ])
}

// invariant_pipeline.py: def router_fixture(root, mode=None)
fn router_records(path: &Path, mode: Option<&str>) -> (Vec<Value>, Vec<File>) {
    for name in ["active", "notes", "locks", "archive", "checkpoints"] {
        directory(&path.join(name));
    }
    write_file(&path.join("owner.lock"), "", 0.);
    let mut locks = vec![];
    let offset = match mode {
        Some("stale") => -600.,
        Some("future") => 600.,
        _ => -1.,
    };
    let mut record = Value::object(vec![
        ("schemaVersion", num(1)),
        ("runId", s("fixture-route")),
        ("inputSha256", Value::string("a".repeat(64))),
        ("startedUnix", Float(NOW + offset)),
        ("stage", s("started")),
        ("checkpoint", Null),
    ]);
    if mode == Some("projection-cap") {
        for i in 0..9 {
            let id = format!("live-{i}");
            let lock = File::options()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(path.join(format!("locks/{id}.lock")))
                .expect("fixture lock");
            lock.try_lock().expect("new fixture lock");
            let info = lock.metadata().expect("fixture metadata");
            record.set("runId", s(&id));
            record.set(
                "runLock",
                Value::object(vec![
                    ("dev", Value::integer(info.dev().into())),
                    ("ino", Value::integer(info.ino().into())),
                ]),
            );
            write_file(
                &path.join(format!("active/{id}.json")),
                &json::dumps(&record, json::DUMPS_COMPACT),
                9. - f64::from(i),
            );
            locks.push(lock);
        }
    } else if matches!(mode, Some("malformed" | "partial" | "stale" | "future")) {
        let body = match mode {
            Some("malformed") => "{broken".into(),
            Some("partial") => "{}".into(),
            _ => json::dumps(&record, json::DUMPS_COMPACT),
        };
        write_file(&path.join("active.json"), &body, 1.);
    }
    let mut names = activity::per_run_names(path)
        .0
        .into_iter()
        .map(|(_, path)| path)
        .collect::<Vec<_>>();
    if path.join("active.json").exists() {
        names.push(path.join("active.json"));
    }
    let records = names
        .into_iter()
        .map(|name| {
            let (_, record) = activity::read_retry(&name);
            record
                .filter(|v| telemetry::valid_active_route(v, !locks.is_empty()).is_some())
                .unwrap_or(Null)
        })
        .collect();
    (records, locks)
}

// invariant_pipeline.py: def router_fixture(root, mode=None)
pub fn router_fixture(root: &Path, mode: Option<&str>) -> ((Value, Value), Value) {
    let mode = mode.filter(|m| MODES.contains(m) || *m == "projection-cap");
    let path = root.join(format!("router-{}", mode.unwrap_or("None")));
    let (records, locks) = router_records(&path, mode);
    let live = !locks.is_empty();
    let primary = records.first().unwrap_or(const { &Null });
    let run = get(primary, "runId");
    let timed = run.truthy() && !live;
    let truncated = mode == Some("capped") || records.len() > 8;
    let idle = mode.is_none();
    let mut pipe = pipeline_initial();
    let mut pipelines = vec![];
    let mut runs = vec![];
    for record in records.iter().take(8) {
        let state = if live {
            "running"
        } else if record.truthy() {
            "unresolved"
        } else {
            "unreadable"
        };
        let common = [
            ("stage", get(record, "stage").clone()),
            ("host", Null),
            ("client", Null),
            ("live", Bool(live)),
            ("layout", s(if live { "per-run" } else { "legacy" })),
        ];
        let mut row = Value::object(vec![
            ("runId", get(record, "runId").clone()),
            ("status", s(state)),
        ]);
        update(&mut row, common.clone());
        update(
            &mut row,
            [
                ("recoveryRequired", Bool(false)),
                (
                    "ageSeconds",
                    age(get(record, "startedUnix"), NOW).map_or(Null, Float),
                ),
                ("resource", Null),
                ("secondsLeft", Null),
            ],
        );
        pipelines.push(row);
        let mut active = Value::object(vec![
            ("runId", get(record, "runId").clone()),
            ("state", s(state)),
        ]);
        update(&mut active, common);
        update(
            &mut active,
            [
                ("processVerified", Bool(false)),
                ("recoveryRequired", Bool(false)),
                ("lockHeld", Bool(false)),
                ("collision", Bool(false)),
            ],
        );
        runs.push(active);
    }
    let holders = if live {
        runs.iter().map(|r| get(r, "runId").clone()).collect()
    } else {
        vec![]
    };
    let elapsed = if live { Float(1.) } else { Null };
    update(
        &mut pipe,
        [
            ("runId", run.clone()),
            ("stage", get(primary, "stage").clone()),
            ("ageSeconds", elapsed.clone()),
            (
                "status",
                s(if idle {
                    "idle"
                } else if live {
                    "running"
                } else if timed {
                    "stale"
                } else {
                    "unknown"
                }),
            ),
            ("pipelines", Array(pipelines)),
            ("pipelinesComplete", Bool(idle)),
            ("runsTruncated", Bool(truncated)),
        ],
    );
    if live {
        pipe.set("liveOwnerVerified", Bool(true));
    }
    if timed {
        for step in rows_mut(&mut pipe, "steps") {
            step.set("state", s("unknown"));
        }
    }
    let (state, detail) = match mode {
        None => (
            "live",
            "No unresolved route record in initialized router journal",
        ),
        Some("missing") => (
            "unavailable",
            "Router journal absent or uninitialized; current route state cannot be verified",
        ),
        Some("projection-cap") => (
            "live",
            "Live route; its run lock (legacy: owner lock and work process) was verified",
        ),
        Some("stale" | "future") => (
            "stale",
            "Recorded router checkpoint; live execution is unverified",
        ),
        _ => ("error", "Router state invalid or unreadable"),
    };
    let mut source = Value::object(vec![
        ("id", s("pipeline-router")),
        ("label", s("Pipeline")),
        ("state", s(state)),
        ("ageSeconds", elapsed),
        ("detail", s(detail)),
    ]);
    if state == "live" {
        source.set("observationAgeSeconds", Float(0.));
    }
    let evidence = match mode {
        None => s("Initialized router journal has no active route or recorded recent readiness check"),
        Some("missing") => s("Router journal unavailable; online code mode activity unknown"),
        Some("unreadable" | "hidden") => s("Router run directories are unsafe or unreadable"),
        Some("malformed" | "partial") => s("Router active record invalid or unreadable"),
        Some("capped") => s("Router inventory incomplete; current route counts unknown"),
        Some("stale") => s("Router route record is stale (last checkpoint 600s ago); no process holds the router owner lock; live work unverified"),
        Some("future") => s("Router route record is stale or has invalid timing; live work unverified"),
        Some("projection-cap") => Value::string(format!("Router run {} is live; its run lock is held; the holding process could not be attributed; chat binding unavailable",
            text(run).expect("live id")
        )),
        _ => unreachable!()
    };
    let lanes = Value::object(
        ["mac-pair", "pc-route", "pc-deep", "pc-fast"]
            .into_iter()
            .map(|lane| {
                (
                    lane,
                    Value::object(vec![
                        ("capacity", num(if lane == "pc-fast" { 2 } else { 1 })),
                        ("holders", Array(vec![])),
                        ("waiting", Array(vec![])),
                    ]),
                )
            })
            .collect(),
    );
    let admission = Value::object(vec![
        ("policy", s("single")),
        ("source", s("legacy-router")),
        ("drainState", s("not-applicable")),
        ("draining", Bool(false)),
        ("sharedHolders", Array(holders)),
        ("callerOverride", Null),
    ]);
    let install = Value::object(vec![
        ("state", s("absent")),
        ("generation", Null),
        ("barrier", Bool(false)),
        ("inProgress", Bool(false)),
        ("ownerLockBound", Null),
    ]);
    let counts = Value::object(vec![
        ("running", num(locks.len())),
        ("queued", num(0)),
        ("unresolved", num(records.len() - locks.len())),
    ]);
    let online = Value::object(vec![
        (
            "state",
            s(if idle {
                "inactive"
            } else if live {
                "processing"
            } else {
                "unknown"
            }),
        ),
        ("active", if idle || live { Bool(live) } else { Null }),
        ("blinking", Bool(live)),
        ("client", Null),
        ("chatId", Null),
        ("routeId", run.clone()),
        (
            "taskState",
            s(if idle {
                "idle"
            } else if live {
                "processing"
            } else if timed {
                "unfinished"
            } else {
                "unknown"
            }),
        ),
        ("setupState", s("absent")),
        ("setupAgeSeconds", Null),
        ("evidence", evidence),
        ("observedAt", Value::string(iso(NOW))),
        ("activeRuns", Array(runs)),
        ("queuedRuns", Array(vec![])),
        ("lanes", lanes),
        ("runCounts", counts),
        ("admission", admission),
        ("install", install),
        ("runIdCollisions", Array(vec![])),
        ("runsTruncated", Bool(truncated)),
        ("runCountsComplete", Bool(idle)),
    ]);
    ((pipe, source), online)
}
