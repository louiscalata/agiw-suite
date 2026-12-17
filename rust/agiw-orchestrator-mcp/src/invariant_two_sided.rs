use crate::eci_fast_check::values::{array, at, get, num, number, s, subset, text, without};
use crate::invariant_dimensions::{
    active_projection, activity_evidence, base, baseline, case, codemode_jobs, directory,
    draft_metric, grid, mkdir, path_error, projection, route_queue, tenth, windows_collect,
    write_file,
};
use crate::invariant_pipeline::{
    api, callers, cli, collect, field_mut, iso, peer, publish, rows_mut, update, windows_jobs, NOW,
};
use crate::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use crate::{
    activity, fleet_state, machine_state, process, telemetry_inventory, telemetry_records,
};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

// invariant_two_sided.py: def emit(dimension, inputs, snapshot, expected, **extra)
pub fn emit(
    dimension: &str,
    inputs: Value,
    mut snapshot: Value,
    expected: Value,
    extra: Vec<(&str, Value)>,
) -> Value {
    if let Some((_, src)) = extra
        .iter()
        .find(|(key, row)| *key == "source" && get(row, "id") == &s("codemode-runs"))
    {
        let rows = rows_mut(&mut snapshot, "sources");
        rows.retain(|row| !matches!(text(at(row, "id")), "windows-jobs" | "codemode-runs"));
        rows.push(src.clone());
    }
    case(dimension, inputs, snapshot, expected, extra)
}

// invariant_two_sided.py: def archive(root, age=1)
pub fn archive(root: &Path, age: f64) {
    let record = Value::object(vec![
        ("runId", s("done")),
        ("finishedUnix", Float(NOW - age)),
        (
            "result",
            Value::object(vec![
                ("kind", s("codemode.router.v1")),
                ("runId", s("done")),
                ("status", s("RESPONSE_VALIDATED")),
            ]),
        ),
    ]);
    write_json(&root.join("archive/done.json"), &record, 1., Some(0o600));
}

// invariant_two_sided.py: def archive(root, age=1)
fn write_json(path: &Path, record: &Value, age: f64, mode: Option<u32>) {
    let body = json::dumps(
        record,
        json::Dumps {
            separators: json::DEFAULT,
            ..json::DUMPS_COMPACT
        },
    );
    let mut file = fs::File::create(path).unwrap_or_else(|err| path_error(path, &err));
    file.write_all(body.as_bytes()).expect("write fixture");
    if let Some(mode) = mode {
        file.set_permissions(fs::Permissions::from_mode(mode))
            .expect("fixture mode");
    }
    let observed = UNIX_EPOCH + Duration::from_secs_f64(NOW - age);
    file.set_times(
        fs::FileTimes::new()
            .set_accessed(observed)
            .set_modified(observed),
    )
    .expect("fixture observation time");
}

// invariant_two_sided.py: def read_activity(root)
fn append_archives(paths: &mut activity::Listing, runs: &mut Vec<Value>) -> Value {
    let receipts = runs.len();
    for path in &paths.paths {
        let Some(item) = activity::read_archive(path)
            .ok()
            .and_then(|record| activity::project_archive(&record, NOW).ok().flatten())
        else {
            paths.read_failed = true;
            continue;
        };
        let receipt = runs[..receipts].iter_mut().rev().find(|row| {
            get(row, "attemptId") != &Null && row.get("attemptId") == item.get("attemptId")
        });
        if let Some(row) = receipt.filter(|row| {
            get(row, "_routerRequestSha256") != &Null
                && row.get("_routerRequestSha256") == item.get("_routerRequestSha256")
                && row.get("status") == item.get("status")
        }) {
            for key in [
                "completionEvidence",
                "completionEvidenceSource",
                "testsStatus",
            ] {
                row.set(key, get(&item, key).clone());
            }
        } else {
            runs.push(item);
        }
    }
    activity::history_source(
        "router-archive",
        "Recent completed routes",
        Some(paths),
        &runs[receipts..],
    )
}

// invariant_two_sided.py: def read_activity(root)
pub fn read_activity(root: &Path) -> Value {
    let receipts = root.join("receipts");
    let mut receipt_paths = activity::receipt_files(&receipts);
    let mut archive_paths = activity::archive_files(root);
    let mut runs = activity::receipt_runs(&receipts, NOW, Some(&mut receipt_paths));
    let receipt_source = activity::history_source(
        "monitor-receipts",
        "Sanitized call receipts",
        Some(&receipt_paths),
        &runs,
    );
    let archive_source = append_archives(&mut archive_paths, &mut runs);
    let recorded = |row: &Value| {
        crate::mem_guard_common::number(row.get("recordedAt")).unwrap_or(f64::NEG_INFINITY)
    };
    runs.sort_by(|a, b| {
        recorded(b)
            .partial_cmp(&recorded(a))
            .expect("finite timestamp")
    });
    let (mut runs, dropped) = activity::bounded_history(runs, 12).expect("projected history");
    let mut keys = vec![];
    for row in &mut runs {
        let digest =
            crate::fleet_state::text(get(row, "_routerRequestSha256")).unwrap_or("unknown");
        let key = Value::String(format!(
            "{}:{}:{digest}",
            text(at(row, "source")),
            text(at(row, "runId"))
        ));
        let Value::Object(fields) = row else {
            unreachable!()
        };
        fields.retain(|(name, _)| name != "_routerRequestSha256");
        row.set("traceKey", key.clone());
        keys.push(key);
    }
    let bound = activity::history_bound(&[&receipt_paths, &archive_paths], &dropped, NOW, false);
    let complete = get(&receipt_source, "complete") == &Bool(true)
        && get(&archive_source, "complete") == &Bool(true)
        && get(&bound, "truncated") == &Bool(false)
        && runs
            .iter()
            .all(|r| telemetry_records::finite(get(r, "ageSeconds")));
    let active = Value::object(vec![
        ("id", s("router-active")),
        ("label", s("Current router checkpoint")),
        ("state", s("live")),
        ("ageSeconds", Null),
        (
            "detail",
            s("No unresolved router pointer; history is reported separately"),
        ),
        ("observationAgeSeconds", Float(0.)),
    ]);
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("runs", Array(runs)),
        ("currentKeys", Array(vec![])),
        ("historyKeys", Array(keys)),
        (
            "currentEvidence",
            activity::current_run_evidence(&activity_evidence(0, 0), NOW),
        ),
        ("maxAgeSeconds", Float(activity::RUN_EVIDENCE_MAX_AGE)),
        ("historyBound", bound),
        ("sampledAt", Float(NOW)),
        ("complete", Bool(complete)),
        (
            "sources",
            Array(vec![active, receipt_source, archive_source]),
        ),
    ])
}

// invariant_two_sided.py: def manifest(root, metrics, age=1)
fn metric() -> Value {
    let mut metric = draft_metric();
    metric.set("tok", num(40));
    metric.set("sec", num(2));
    metric
}

// invariant_two_sided.py: def manifest(root, metrics, age=1)
pub fn manifest(root: &Path, metrics: &Value, age: f64) -> (Value, Value) {
    let run = root.join("20261018-120000");
    mkdir(&run, 0o777);
    write_json(&run.join("manifest.json"), metrics, age, None);
    codemode_jobs(root, "", true, NOW)
}

// invariant_two_sided.py: def journal(count=1, age=1, success=False)
pub fn journal(count: usize, age: f64, success: bool) -> (Value, Value) {
    let mut records = Vec::new();
    for i in 0..count {
        let mut record = Value::object(vec![
            ("v", num(1)),
            ("event", s("enqueued")),
            ("id", s(&format!("mac-20260925-080000-{i:032x}"))),
            ("unix", Float(NOW - age - if success { 1.0 } else { 0.0 })),
            ("model", s("fixture/model")),
            ("timeout", num(60)),
            ("pid", num(99)),
            ("client", s("claude")),
            ("lane", s("amd")),
        ]);
        records.push(record.clone());
        if success {
            update(
                &mut record,
                [
                    ("event", s("result")),
                    ("unix", Float(NOW - age)),
                    ("status", s("success")),
                    ("elapsedSeconds", num(2)),
                    ("completionTokens", num(40)),
                    ("predictedPerSecond", num(20)),
                    ("promptPerSecond", num(100)),
                ],
            );
            records.push(record);
        }
    }
    windows_jobs(&records)
}

// invariant_two_sided.py: def healthy(root, variation="baseline", value=0)
fn peers() -> Vec<Value> {
    vec![peer("windows", None), peer("linux", None)]
}

// invariant_two_sided.py: def healthy(root, variation="baseline", value=0)
pub fn healthy(root: &Path, variation: &str, value: &Value) -> (Value, Value, f64) {
    let age = || number(value).expect("fixture age");
    let mut api = api();
    let mut cli = cli();
    let model = &mut rows_mut(&mut cli, "models")[0];
    update(
        model,
        [
            ("queued", num(0)),
            ("parallel", num(2)),
            ("contextLength", num(4096)),
            ("sizeBytes", num(1_000_000_000)),
        ],
    );
    let extra = variation == "one-more-model";
    let alias = variation.starts_with("alias");
    let idle = variation == "idle-lane";
    if alias {
        let row = &mut rows_mut(&mut api, "models")[0];
        rows_mut(row, "loaded_instances")[0].set("id", s("fixture-alias"));
        model.set("identifier", s("fixture-alias"));
        model.set("queued", value.clone());
    }
    if idle {
        model.set("status", s("idle"));
    }
    if extra {
        rows_mut(&mut api, "models").push(Value::object(vec![
            ("key", s("fixture/second")),
            (
                "loaded_instances",
                Array(vec![Value::object(vec![("id", s("fixture/second"))])]),
            ),
        ]));
        rows_mut(&mut cli, "models").push(Value::object(vec![
            ("identifier", s("fixture/second")),
            ("status", s("idle")),
            ("queued", num(0)),
        ]));
    }
    let mut snap = collect(Some(api), Some(cli), peers());
    baseline(&mut snap, "pipeline-router", "windows-worker");
    let success = matches!(variation, "recent-success" | "success-boundary");
    let job_age = if success || variation == "job-boundary" {
        age()
    } else {
        1.0
    };
    let count = if variation == "one-more-job" {
        2
    } else {
        usize::from(!idle)
    };
    let (jobs, job_source) = journal(count, job_age, success);
    let (local, caller_source) = callers(None, None);
    snap.set("windowsJobs", jobs);
    snap.set("localCallers", local);
    let sources = rows_mut(&mut snap, "sources");
    sources.retain(|row| !matches!(text(at(row, "id")), "windows-jobs" | "local-callers"));
    sources.extend([job_source, caller_source]);
    let busy = usize::from(!idle && !success);
    snap.set(
        "windowsWorker",
        Value::object(vec![
            ("state", s("advertised")),
            ("ageSeconds", num(0)),
            ("modelsAdvertised", Array(vec![s("fixture/model")])),
            ("headless", Value::object(vec![("state", s("off"))])),
            (
                "lanes",
                Value::object(vec![(
                    "fast",
                    Value::object(vec![
                        ("up", Bool(true)),
                        ("model", s("fixture/model")),
                        ("slotsBusy", num(busy)),
                        ("slotsTotal", num(2)),
                    ]),
                )]),
            ),
        ]),
    );
    let mut now = NOW;
    match variation {
        "archive-event-age" => {
            archive(root, age());
            let activity = read_activity(root);
            rows_mut(&mut snap, "sources").extend_from_slice(array(at(&activity, "sources")));
            snap.set("activity", activity);
        }
        "model-boundary" => {
            for row in rows_mut(&mut snap, "models") {
                if get(row, "host") == &s("mac") {
                    row.set("ageSeconds", value.clone());
                }
            }
            for row in rows_mut(&mut snap, "sources") {
                if matches!(text(at(row, "id")), "lmstudio-api" | "lms-ps") {
                    row.set("ageSeconds", value.clone());
                }
            }
            let summary = machine_state::local_summary(&snap).expect("local summary");
            rows_mut(&mut snap, "machines")[0] = summary;
        }
        "peer-boundary" => {
            let age = age();
            let set = |row: &mut Value| {
                update(
                    row,
                    [
                        ("observedAt", s(&iso(NOW - age))),
                        ("ageSeconds", value.clone()),
                    ],
                )
            };
            for row in &mut rows_mut(&mut snap, "machines")[1..] {
                set(row);
            }
            set(field_mut(&mut snap, "windowsLive"));
        }
        "heartbeat-boundary" => {
            field_mut(&mut snap, "windowsWorker").set("ageSeconds", value.clone())
        }
        "feed-boundary" => now += age(),
        _ => {}
    }
    let models = if extra {
        vec![s("fixture/model"), s("fixture/second")]
    } else {
        vec![s("fixture/model")]
    };
    let expected = Value::object(vec![
        ("loaded", num(models.len())),
        ("busy", num(usize::from(!idle))),
        ("queued", if alias { value.clone() } else { num(0) }),
        ("open", num(if success { 0 } else { count })),
        ("answered", num(if success { count } else { 0 })),
        ("failed", num(0)),
        ("routes", num(usize::from(variation == "archive-event-age"))),
        ("currentSuccess", Bool(success)),
        ("slotsBusy", num(busy)),
        ("models", Array(models)),
    ]);
    (publish(snap, NOW), expected, now)
}

// invariant_two_sided.py: def windows_healthy(root, count, busy, lane_age, cache_age)
fn lane(i: usize, id: &str, busy: bool, lane_age: &Value) -> (Value, Value, Value) {
    let model = format!("fixture/model-{i}");
    let status = if busy { "busy" } else { "idle" };
    let phase = if busy { "generating" } else { "idle" };
    let rate = if busy { num(55) } else { Null };
    let slots = (0..2)
        .map(|j| {
            let active = busy && j == 0;
            let mut slot = Value::object(vec![
                ("id", num(j)),
                ("isProcessing", Bool(active)),
                ("nCtx", num(16384)),
                ("taskId", Null),
            ]);
            if active {
                slot.set("decodedTokens", num(12));
            }
            update(
                &mut slot,
                [
                    ("draftN", Null),
                    ("draftNAccepted", Null),
                    ("draftAcceptanceRate", Null),
                ],
            );
            slot
        })
        .collect();
    let port = 1234 + i;
    let lane = Value::object(vec![
        ("id", s(id)),
        ("port", num(port)),
        ("endpoint", s(&format!("http://127.0.0.1:{port}"))),
        ("expectedModel", s(&model)),
        ("servedModel", s(&model)),
        ("modelBytes", Null),
        ("status", s(status)),
        ("slots", Array(slots)),
        ("slotsBusy", num(busy.into())),
        ("slotsTotal", num(2)),
        ("phase", s(phase)),
        ("detail", Null),
        ("device", s("CUDA0")),
        ("ageSeconds", lane_age.clone()),
        ("liveTokensPerSecond", rate.clone()),
        ("process", Null),
        ("callers", Null),
    ]);
    let mut row = telemetry_inventory::model_row(
        &model,
        &format!("model-{i}"),
        phase,
        Some(true),
        "llama-slots",
        None,
        None,
    );
    update(
        &mut row,
        [
            ("host", s("windows")),
            ("parallel", num(2)),
            ("context", num(32768)),
            ("ageSeconds", lane_age.clone()),
            ("role", s(&format!("{id} lane"))),
            (
                "metadata",
                Value::object(vec![
                    ("lane", s(id)),
                    ("port", num(port)),
                    ("device", s("CUDA0")),
                    ("laneStatus", s(status)),
                    ("servedModel", s(&model)),
                    ("slotsBusy", num(busy.into())),
                    ("slotsTotal", num(2)),
                    ("detail", Null),
                    ("liveTokensPerSecond", rate.clone()),
                    ("process", Null),
                    ("callers", Null),
                ]),
            ),
            ("observedAt", Float(NOW)),
        ],
    );
    let worker = Value::object(vec![
        ("up", Bool(true)),
        (
            "health",
            Value::object(vec![
                ("state", s("up")),
                ("reason", s("Lane serving the declared model")),
            ]),
        ),
        ("model", s(&model)),
        ("ageSeconds", lane_age.clone()),
        ("slotsBusy", num(busy.into())),
        ("slotsTotal", num(2)),
        ("status", s(status)),
        ("servedModel", s(&model)),
        ("port", num(port)),
        ("device", s("CUDA0")),
        ("liveTokensPerSecond", rate),
        ("cpuPercent", Null),
        ("workingSetBytes", Null),
    ]);
    (lane, row, worker)
}

// invariant_two_sided.py: def windows_healthy(root, count, busy, lane_age, cache_age)
pub fn windows_healthy(
    root: &Path,
    count: usize,
    busy: bool,
    lane_age: &Value,
    cache_age: f64,
) -> Value {
    let runs = root.join("runs");
    mkdir(&runs, 0o777);
    let (fresh, source) = manifest(
        &runs,
        &Value::object(vec![("metrics", Array(vec![metric()]))]),
        600.0,
    );
    let mut jobs = fresh;
    if cache_age != 0.0 && cache_age < 10.0 {
        let at = NOW - cache_age;
        let extra = NOW - at;
        jobs = codemode_jobs(&runs, "", true, at).0;
        jobs.set("observationAgeSeconds", Float(extra));
        let adjust = |row: &mut Value| {
            row.set(
                "ageSeconds",
                tenth(number(get(row, "ageSeconds")).unwrap() + extra),
            )
        };
        for row in rows_mut(&mut jobs, "recent") {
            adjust(row);
        }
        adjust(field_mut(&mut jobs, "lastSuccess"));
    }
    for state in ["pending", "claimed", "completed"] {
        directory(&root.join("bin/online-code-route-queue").join(state));
    }
    let mut lanes = vec![];
    let mut models = vec![];
    let mut workers = Value::object(vec![]);
    for i in 0..count {
        let id = ["fast", "deep"][i];
        let (projected, model, worker) = lane(i, id, busy, lane_age);
        lanes.push(projected);
        models.push(model);
        workers.set(id, worker);
    }
    let mut snap = windows_collect(
        (jobs, source),
        route_queue(&root.join("bin/online-code-route-queue"), "empty"),
        lanes,
        models,
        workers,
    );
    let mac = field_mut(&mut snap, "macPeer");
    update(
        mac,
        [
            ("reason", s("report-unreadable")),
            ("detail", s("Mac presence source unavailable or incomplete")),
        ],
    );
    update(
        &mut snap,
        [
            (
                "memory",
                Value::object(vec![
                    ("level", s("unknown")),
                    ("consumersKnown", Bool(false)),
                    (
                        "reasons",
                        Array(vec![s("Memory source unavailable or incomplete")]),
                    ),
                ]),
            ),
            (
                "handsOff",
                Value::object(vec![
                    ("state", s("unknown")),
                    ("active", Null),
                    ("cause", Null),
                    (
                        "detail",
                        s("GPU load or process attribution unavailable or incomplete"),
                    ),
                ]),
            ),
            ("activityKnown", Bool(true)),
            ("sequence", num(1)),
            (
                "history",
                Array(vec![Value::object(vec![
                    ("at", Float(NOW)),
                    ("active", num(if busy { count } else { 0 })),
                    ("loaded", num(count)),
                ])]),
            ),
            ("events", Array(vec![])),
            ("intervalSeconds", num(1)),
            ("fullSampledAt", Float(NOW)),
            ("collectorDiagnostics", Array(vec![])),
        ],
    );
    let fleet =
        fleet_state::build_fleet_state(&snap, &Null, &Float(NOW)).expect("fixture fleet state");
    snap.set("fleetState", fleet);
    snap
}

// invariant_two_sided.py: def generate()
fn bad_entry(path: &Path, kind: &str) {
    match kind {
        "symlink" => std::os::unix::fs::symlink("missing", path).expect("dangling fixture link"),
        "directory" => directory(path),
        "fifo" => {
            let parent = path.parent().expect("fixture directory");
            let args = [
                "/usr/bin/mkfifo".to_owned(),
                path.file_name().unwrap().to_str().unwrap().to_owned(),
            ];
            let env = [("HOME".to_owned(), parent.to_str().unwrap().to_owned())];
            let result = process::run(&args, Some(parent), &env, Duration::from_secs(5));
            assert_eq!(
                result,
                process::Outcome::Exited {
                    code: Some(0),
                    stdout: String::new(),
                    stderr: String::new()
                }
            );
        }
        _ => panic!("unexpected fixture type"),
    }
}

// invariant_two_sided.py: def generate()
fn documents() -> Vec<(&'static str, Value)> {
    let wrapped = |metric| Value::object(vec![("metrics", Array(vec![metric]))]);
    let mut docs = vec![
        ("missing-metrics", Value::object(vec![])),
        (
            "empty-metrics",
            Value::object(vec![("metrics", Array(vec![]))]),
        ),
        (
            "minimal-local",
            wrapped(Value::object(vec![
                ("kind", s("local")),
                ("finish", s("stop")),
            ])),
        ),
        ("valid", wrapped(metric())),
    ];
    for (id, key) in [("zero-time", "sec"), ("zero-tokens", "tok")] {
        let mut m = metric();
        m.set(key, num(0));
        docs.push((id, wrapped(m)));
    }
    for (id, key) in [
        ("missing-model", "model"),
        ("missing-sec", "sec"),
        ("missing-tok", "tok"),
        ("missing-stage", "stage"),
        ("missing-finish", "finish"),
    ] {
        docs.push((id, wrapped(without(&metric(), key))));
    }
    docs
}

// invariant_two_sided.py: def generate()
fn cli_envelopes(generated: &mut Vec<Value>) {
    let template = collect(None, None, peers());
    grid!(
        (complete, [Bool(true), Bool(false), Null]),
        (state, ["up", "unknown"]),
        (count, [0, 2]),
        (hands, [Bool(false), Bool(true), Null]),
        {
            let mut snap = template.clone();
            let row = &mut rows_mut(&mut snap, "machines")[1];
            let n = if state == "up" { num(count) } else { Null };
            update(
                row,
                [
                    ("state", s(state)),
                    (
                        "reasonCode",
                        s(if state == "unknown" {
                            "timeout"
                        } else {
                            "observed"
                        }),
                    ),
                    ("modelsComplete", complete.clone()),
                    ("loadedCount", n.clone()),
                    ("busyCount", n),
                    ("handsOff", hands.clone()),
                ],
            );
            let mut summary = subset(&snap, "schemaVersion sampledAt machines");
            let projected = &mut rows_mut(&mut summary, "machines")[1];
            if complete != Bool(true) {
                update(
                    projected,
                    [
                        ("modelsComplete", Bool(false)),
                        ("loadedCount", Null),
                        ("busyCount", Null),
                    ],
                );
            }
            if state == "unknown" {
                projected.set("handsOff", Null);
            }
            machine_state::expire_machines(field_mut(&mut summary, "machines"), &Float(NOW))
                .expect("fixture ages");
            generated.push(emit(
                "cli-envelope",
                Value::object(vec![
                    ("complete", complete.clone()),
                    ("state", s(state)),
                    ("count", num(count)),
                    ("hands", hands),
                ]),
                snap,
                Value::object(vec![]),
                vec![("cli", summary), ("error", Null)],
            ));
        }
    );
}

// invariant_two_sided.py: def generate()
fn with_frozen(
    out: &mut Vec<Value>,
    dimension: &str,
    inputs: Value,
    snapshot: Value,
    expected: Value,
    now: f64,
) {
    let mut row = emit(dimension, inputs, snapshot, expected, vec![]);
    row.set("now", Float(now));
    out.push(row.clone());
    row.set("dimension", s("frozen-capture"));
    if dimension == "windows-healthy" {
        let mut input = Value::object(vec![("host", s("windows"))]);
        for (key, value) in crate::eci_fast_check::values::pairs(at(&row, "input")) {
            input.set(key, value.clone());
        }
        row.set("input", input);
    }
    grid!(
        (frozen, ["paused", "disconnected"]),
        (elapsed, [0, 3600]),
        {
            update(
                field_mut(&mut row, "input"),
                [("frozen", s(frozen)), ("elapsed", num(elapsed))],
            );
            row.set("now", Float(now + elapsed as f64));
            out.push(row.clone());
        }
    );
}

// invariant_two_sided.py: def generate()
fn variations() -> Vec<(&'static str, Value)> {
    let mut variants = vec![
        ("baseline", num(0)),
        ("one-more-model", num(0)),
        ("one-more-job", num(0)),
        ("alias", num(0)),
        ("alias-queued", num(3)),
        ("idle-lane", num(0)),
    ];
    for (name, ages) in [
        ("recent-success", vec![num(1), num(299), num(301), num(600)]),
        ("success-boundary", vec![Float(1799.999)]),
        (
            "archive-event-age",
            vec![num(1), num(299), num(301), num(86400)],
        ),
        ("model-boundary", vec![Float(2.999)]),
        ("peer-boundary", vec![Float(29.999)]),
        ("heartbeat-boundary", vec![Float(59.999)]),
        ("feed-boundary", vec![Float(2.999)]),
        ("job-boundary", vec![Float(89.999)]),
    ] {
        variants.extend(ages.into_iter().map(|value| (name, value)));
    }
    variants
}

// invariant_two_sided.py: def generate()
pub fn generate(root: &Path) -> Vec<Value> {
    let template = base();
    let mut serial = 0usize;
    let mut fresh = || {
        let path = root.join(serial.to_string());
        serial += 1;
        directory(&path);
        path
    };
    let mut out = vec![];
    let kinds = ["symlink", "directory", "fifo"];
    grid!(
        (state, ["pending", "claimed", "completed"]),
        (kind, kinds),
        (neighbor, [false, true]),
        {
            let path = fresh();
            for name in ["pending", "claimed", "completed"] {
                directory(&path.join(name));
            }
            let location = path.join(state);
            bad_entry(&location.join("job.json"), kind);
            if neighbor {
                write_file(&location.join("valid.json"), "{}", 1.0);
            }
            let (queue, src) = route_queue(&path, "");
            let mut snap = template.clone();
            snap.set("pipeline", queue);
            out.push(emit(
                "queue-entry",
                Value::object(vec![
                    ("state", s(state)),
                    ("kind", s(kind)),
                    ("neighbor", Bool(neighbor)),
                ]),
                snap,
                Value::object(vec![]),
                vec![("source", src)],
            ));
        }
    );
    for (mode, doc) in documents() {
        for neighbor in [false, true] {
            let mut doc = doc.clone();
            if neighbor && doc.contains_key("metrics") {
                let mut review = metric();
                review.set("stage", s("review"));
                rows_mut(&mut doc, "metrics").push(review);
            }
            let mut snap = template.clone();
            let (jobs, src) = manifest(&fresh(), &doc, 1.0);
            snap.set("windowsJobs", jobs);
            let valid = matches!(mode, "valid" | "zero-time" | "zero-tokens");
            let retained = usize::from(valid) + usize::from(neighbor && mode != "missing-metrics");
            out.push(emit(
                "manifest-schema",
                Value::object(vec![("mode", s(mode)), ("neighbor", Bool(neighbor))]),
                snap,
                Value::object(vec![
                    ("complete", Bool(valid || mode == "empty-metrics")),
                    ("retained", num(retained)),
                ]),
                vec![("source", src)],
            ));
        }
    }
    grid!(
        (target, ["archive", "receipts"]),
        (kind, kinds),
        (neighbor, [false, true]),
        {
            let path = fresh();
            mkdir(&path.join("archive"), 0o700);
            mkdir(&path.join("receipts"), 0o700);
            bad_entry(&path.join(target).join("bad.json"), kind);
            if neighbor {
                archive(&path, 1.0);
            }
            let mut snap = template.clone();
            snap.set("activity", read_activity(&path));
            out.push(emit(
                "history-entry",
                Value::object(vec![
                    ("target", s(target)),
                    ("kind", s(kind)),
                    ("neighbor", Bool(neighbor)),
                ]),
                snap,
                Value::object(vec![("retained", num(neighbor.into()))]),
                vec![],
            ));
        }
    );
    grid!(
        (count, [2, 3, 8]),
        (statuses, ["success", "mixed"]),
        (stages, ["same", "distinct"]),
        {
            let metrics: Vec<_> = (0..count)
                .map(|index| {
                    let mut m = metric();
                    if stages == "distinct" {
                        m.set("stage", s(&format!("stage{index}")));
                    }
                    if statuses == "mixed" && index % 2 == 1 {
                        m.set("finish", s("length"));
                    }
                    m
                })
                .collect();
            let answered = metrics
                .iter()
                .filter(|m| get(m, "finish") == &s("stop"))
                .count();
            let mut snap = template.clone();
            let (jobs, src) = manifest(
                &fresh(),
                &Value::object(vec![
                    ("run_id", s("duplicate")),
                    ("metrics", Array(metrics)),
                ]),
                1.0,
            );
            snap.set("windowsJobs", jobs);
            out.push(emit(
                "metric-identity",
                Value::object(vec![
                    ("count", num(count)),
                    ("statuses", s(statuses)),
                    ("stages", s(stages)),
                ]),
                snap,
                Value::object(vec![
                    ("answered", num(answered)),
                    ("failed", num(count - answered)),
                ]),
                vec![("source", src)],
            ));
        }
    );
    cli_envelopes(&mut out);
    for count in [0usize, 1, 11, 12, 13] {
        let path = fresh();
        for index in 0..count.div_ceil(8) {
            let metrics = (0..8.min(count - index * 8))
                .map(|j| {
                    let mut m = metric();
                    m.set("stage", s(&format!("stage{j}")));
                    m
                })
                .collect();
            let doc = Value::object(vec![
                ("run_id", s(&format!("run-{index}"))),
                ("metrics", Array(metrics)),
            ]);
            write_file(
                &path.join(format!("20261018-120000-{index}/manifest.json")),
                &json::dumps(&doc, json::DUMPS_COMPACT),
                1.0,
            );
        }
        let (jobs, src) = codemode_jobs(&path, "", true, NOW);
        let mut snap = template.clone();
        snap.set("windowsJobs", jobs);
        out.push(emit(
            "activity-window",
            Value::object(vec![("count", num(count))]),
            snap,
            Value::object(vec![("complete", Bool(count <= 12))]),
            vec![("source", src)],
        ));
    }
    grid!(
        (count, [1, 2]),
        (busy, [false, true]),
        (lane_age, [num(0), Float(2.999)]),
        (cache_age, [num(0), Float(9.999)]),
        {
            let snap = windows_healthy(
                &fresh(),
                count,
                busy,
                &lane_age,
                number(&cache_age).unwrap(),
            );
            let inputs = Value::object(vec![
                ("count", num(count)),
                ("busy", Bool(busy)),
                ("laneAge", lane_age.clone()),
                ("cacheAge", cache_age),
            ]);
            with_frozen(
                &mut out,
                "windows-healthy",
                inputs,
                snap,
                Value::object(vec![]),
                NOW,
            );
        }
    );
    grid!(
        (
            age,
            [
                num(0),
                Float(2.999),
                Float(3.001),
                Value::integer(-1),
                Null,
                s("0")
            ]
        ),
        (success, [false, true]),
        {
            let mut snap = template.clone();
            let (mut jobs, _) = journal(1, 1.0, success);
            jobs.set("observationAgeSeconds", age.clone());
            snap.set("windowsJobs", jobs);
            let current = crate::telemetry_records::finite_number(&age, 0.0, 3.0).is_some();
            out.push(emit(
                "journal-observation",
                Value::object(vec![("age", age.clone()), ("success", Bool(success))]),
                snap,
                Value::object(vec![("current", Bool(current))]),
                vec![],
            ));
        }
    );
    grid!(
        (count, [1, 2, 8, 9]),
        (state, ["running", "waiting"]),
        (age, [Float(299.999), Float(300.001), num(600), num(86400)]),
        {
            let mut snap = template.clone();
            let running = if state == "running" { count } else { 0 };
            let (pipe, counts) = projection(
                &fresh(),
                running,
                count - running,
                number(&age).unwrap(),
                true,
            );
            snap.set("pipeline", pipe);
            out.push(emit(
                "route-event-age",
                Value::object(vec![
                    ("count", num(count)),
                    ("state", s(state)),
                    ("age", age),
                ]),
                snap,
                Value::object(vec![("complete", Bool(count <= 8))]),
                vec![("counts", counts)],
            ));
        }
    );
    grid!(
        (count, [1, 12, 13]),
        (state, ["running", "waiting"]),
        (age, [1, 301, 86400]),
        {
            let mut snap = template.clone();
            snap.set(
                "activity",
                active_projection(&fresh(), count, state, false, age as f64),
            );
            out.push(emit(
                "active-event-age",
                Value::object(vec![
                    ("count", num(count)),
                    ("state", s(state)),
                    ("age", num(age)),
                ]),
                snap,
                Value::object(vec![("complete", Bool(count <= 12))]),
                vec![],
            ));
        }
    );
    for (variation, value) in variations() {
        let path = fresh();
        mkdir(&path.join("archive"), 0o700);
        mkdir(&path.join("receipts"), 0o700);
        let (snap, expected, now) = healthy(&path, variation, &value);
        with_frozen(
            &mut out,
            "healthy-exact",
            Value::object(vec![("variation", s(variation)), ("value", value)]),
            snap,
            expected,
            now,
        );
    }
    out
}
