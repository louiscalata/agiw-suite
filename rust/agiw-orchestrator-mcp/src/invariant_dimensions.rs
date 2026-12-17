use crate::activity;
use crate::eci_fast_check::values::{array, at, get, num, number, s, subset, text, without};
use crate::invariant_pipeline::{
    collect, field_mut, pipeline_initial, rows_mut, windows_jobs, NOW,
};
use crate::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use crate::local_callers::{CommandOutput, LocalCallers};
use crate::{machine_state, python_str, telemetry_live, telemetry_records, url_split};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

macro_rules! grid {
    (($name:ident, $items:expr), $($rest:tt)*) => {
        for $name in $items { grid!($($rest)*) }
    };
    ($body:block) => { $body };
}
pub(crate) use grid;

// invariant_dimensions.py: def base()
pub(crate) fn baseline(doc: &mut Value, first: &str, second: &str) {
    let ids = [
        first,
        second,
        "router-active",
        "monitor-receipts",
        "router-archive",
    ];
    let sources = rows_mut(doc, "sources");
    sources.retain(|row| !ids.contains(&text(at(row, "id"))));
    sources.extend(ids.map(|id| {
        Value::object(vec![
            ("id", s(id)),
            ("state", s("live")),
            ("ageSeconds", num(0)),
            ("observationAgeSeconds", num(0)),
        ])
    }));
    doc.set(
        "activity",
        Value::object(vec![
            ("runs", Array(vec![])),
            ("sampledAt", Float(NOW)),
            (
                "currentEvidence",
                Value::object(vec![
                    ("complete", Bool(true)),
                    ("count", num(0)),
                    ("observedAt", Float(NOW)),
                    ("expiresAt", Float(NOW + 3.0)),
                ]),
            ),
            ("complete", Bool(true)),
            (
                "historyBound",
                Value::object(vec![("truncated", Bool(false))]),
            ),
        ]),
    );
    doc.set(
        "pipeline",
        Value::object(vec![
            ("status", s("idle")),
            ("pipelines", Array(vec![])),
            ("pipelinesComplete", Bool(true)),
        ]),
    );
}

// invariant_dimensions.py: def base()
pub fn base() -> Value {
    let mut doc = collect(None, None, vec![]);
    baseline(&mut doc, "windows-jobs", "pipeline-router");
    doc.set(
        "windowsJobs",
        Value::object(vec![
            ("schemaVersion", num(1)),
            ("journal", s("recorded")),
            ("complete", Bool(true)),
            ("unsettled", num(0)),
            ("inFlight", Array(vec![])),
            ("recent", Array(vec![])),
            ("lastSuccess", Null),
        ]),
    );
    doc
}

// invariant_dimensions.py: def case(dimension, inputs, snapshot, expected, **extra)
pub fn case(
    dimension: &str,
    inputs: Value,
    snapshot: Value,
    expected: Value,
    extra: Vec<(&str, Value)>,
) -> Value {
    let mut row = Value::object(vec![
        ("dimension", s(dimension)),
        ("input", inputs),
        ("snapshot", snapshot),
        ("expected", expected),
        ("now", Float(NOW)),
    ]);
    for (key, value) in extra {
        assert!(
            !row.contains_key(key),
            "TYPEERROR: dict() got multiple values for keyword argument '{key}'"
        );
        row.set(key, value);
    }
    row
}

// telemetry_router_projection.py: def _pending_marker_facts(marker, now)
fn marker_owner(marker: &Value) -> Option<(&str, f64)> {
    let Object(fields) = marker else { return None };
    if get(marker, "kind") != &s("codemode.nisi.pending.v1") || !marker.contains_key("input_sha256")
    {
        return None;
    }
    let started =
        telemetry_records::finite_number(get(marker, "started_unix"), f64::MIN, NOW + 5.)?;
    match fields.len() {
        3 => Some(("anonymous (legacy)", started)),
        5 if marker.contains_key("operation") => {
            let id = crate::fleet_state::text(get(marker, "runId"))?;
            (id.len() <= 128
                && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)))
            .then_some((id, started))
        }
        _ => None,
    }
}

// telemetry_router_projection.py: def _marker_attribution(marker, live_ids, now)
fn attribution<'a>(marker: &Value, owner: &'a str, total: usize) -> Option<&'a str> {
    if !activity::hex64(get(marker, "input_sha256"))
        || !matches!(
            crate::fleet_state::text(get(marker, "operation")),
            Some("draft" | "review" | "answer")
        )
    {
        return None;
    }
    let (run, suffix) = owner.rsplit_once('.')?;
    let index = run.strip_prefix("route-")?.parse::<usize>().ok()?;
    (matches!(suffix, "draft" | "review" | "mac-return" | "answer")
        && index < total
        && run == format!("route-{index}"))
    .then_some(run)
}

// telemetry_router_projection.py: def _pipeline_marker(pipeline, source, primary, marker, live_ids, now)
fn pending_marker(pipe: &mut Value, root: &Path, total: usize) {
    let read =
        || telemetry_live::safe_file(&root.join("no-marker"), 4096, agiw_posix_sys::getuid());
    let mut result = read();
    if let Err(telemetry_records::TelemetryError("_RECORDCHANGED")) = result {
        std::thread::sleep(Duration::from_millis(20));
        result = read();
    }
    let marker = match result {
        Ok(marker) => marker,
        Err(telemetry_records::TelemetryError("FILENOTFOUNDERROR")) => return,
        Err(_) => {
            pipe.set("pendingMarkerUnreadable", Bool(true));
            return;
        }
    };
    pipe.set("pendingMarkerObserved", Bool(true));
    if let Some((owner, started)) = marker_owner(&marker) {
        let age = crate::py_int::PyInt::from_f64((NOW - started).max(0.));
        pipe.set("pendingMarkerAgeSeconds", Value::Integer(age.lexeme()));
        pipe.set("pendingMarkerOwner", s(owner));
        if let Some(run) = attribution(&marker, owner, total) {
            pipe.set("pendingMarkerAttributedTo", s(run));
            return;
        }
    }
    pipe.set("recoveryRequired", Bool(true));
    pipe.set("pendingMarkerForeign", Bool(true));
    if get(pipe, "status") != &s("queued") {
        pipe.set("status", s("recovery-required"));
    }
}

// invariant_dimensions.py: def projection(root, running, queued, age, *, verified=False)
pub fn projection(
    root: &Path,
    running: usize,
    queued: usize,
    age: f64,
    verified: bool,
) -> (Value, Value) {
    let total = running + queued;
    let since = Float(NOW - age);
    let elapsed = telemetry_records::age(&since, NOW).map_or(Null, Float);
    let count_ok = running <= 8
        && queued <= 8
        && (total == 0 || verified || (-2.0..=300.0).contains(&(NOW - (NOW - age))));
    let mut pipe = pipeline_initial();
    if total == 0 {
        pipe.set("status", s("idle"));
    } else {
        pipe.set("runId", s("route-0"));
        pipe.set(
            "status",
            s(if running == 0 { "queued" } else { "unresolved" }),
        );
        pipe.set("stage", s("started"));
        if running == 0 {
            pipe.set("queuePhase", s("waiting"));
            pipe.set("queueResource", s("mac-heavy"));
        }
    }
    pending_marker(&mut pipe, root, total);
    let pipelines = (0..total.min(8))
        .map(|i| {
            Value::object(vec![
                ("runId", s(&format!("route-{i}"))),
                ("status", s(if i < running { "running" } else { "waiting" })),
                ("stage", s("started")),
                ("host", s("mac")),
                ("client", s("claude")),
                ("live", Bool(true)),
                ("layout", s("note")),
                ("recoveryRequired", Bool(false)),
                ("ageSeconds", elapsed.clone()),
                ("resource", s("mac-heavy")),
                ("secondsLeft", Float(60.0)),
            ])
        })
        .collect();
    pipe.set("pipelines", Array(pipelines));
    pipe.set("pipelinesComplete", Bool(count_ok && total <= 8));
    pipe.set("runsTruncated", Bool(total > 8));
    let active = (0..running.min(8))
        .map(|i| {
            Value::object(vec![
                ("runId", s(&format!("route-{i}"))),
                ("state", s("running")),
                ("stage", s("started")),
                ("host", s("mac")),
                ("client", s("claude")),
                ("live", Bool(true)),
                ("layout", s("note")),
                ("processVerified", Bool(false)),
                ("recoveryRequired", Bool(false)),
                ("lockHeld", Bool(false)),
                ("collision", Bool(false)),
            ])
        })
        .collect();
    let waiting = (running..running + queued.min(8))
        .map(|i| {
            Value::object(vec![
                ("runId", s(&format!("route-{i}"))),
                ("phase", s("waiting")),
                ("resource", s("mac-heavy")),
                ("step", Null),
                ("sinceUnix", since.clone()),
                ("untilUnix", Float(NOW + 60.0)),
                ("secondsLeft", Float(60.0)),
                ("client", s("claude")),
                ("host", s("mac")),
                ("stage", s("started")),
            ])
        })
        .collect();
    let counts = Value::object(vec![
        ("activeRuns", Array(active)),
        ("queuedRuns", Array(waiting)),
        ("lanes", Value::object(vec![])),
        (
            "runCounts",
            Value::object(vec![
                ("running", num(running)),
                ("queued", num(queued)),
                ("unresolved", num(0)),
            ]),
        ),
        ("runCountsComplete", Bool(count_ok)),
        ("admission", Null),
        ("install", Value::object(vec![("inProgress", Bool(false))])),
        ("runIdCollisions", Array(vec![])),
        ("runsTruncated", Bool(running > 8 || queued > 8)),
    ]);
    (pipe, counts)
}

// CPython 3.13, Modules/posixmodule.c: static PyObject * path_error(path_t *path)
pub(crate) fn path_error(path: &Path, err: &std::io::Error) -> ! {
    let error =
        crate::mem_guard_common::os_error(err, Some(crate::mem_guard_common::filename(path)), None);
    panic!("{}: {}", error.code(), error.text())
}

// CPython 3.13, Lib/pathlib/_local.py: def mkdir(self, mode=0o777, parents=False, exist_ok=False)
pub(crate) fn mkdir(path: &Path, mode: u32) {
    fs::DirBuilder::new()
        .mode(mode)
        .create(path)
        .unwrap_or_else(|err| path_error(path, &err));
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub(crate) fn directory(path: &Path) {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .expect("fixture directory");
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub(crate) fn write_file(path: &Path, body: &str, age: f64) {
    directory(path.parent().expect("fixture folder"));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .expect("new fixture file");
    f.write_all(body.as_bytes()).expect("write fixture");
    f.set_modified(UNIX_EPOCH + Duration::from_secs_f64(NOW - age))
        .expect("fixture modification time");
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub(crate) fn prepare_activity(home: &Path) {
    for dir in [
        "codemode-router/archive",
        "codemode-router/active",
        "inference-monitor/receipts",
    ] {
        directory(&home.join(".local/state").join(dir));
    }
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub(crate) fn activity_sample(
    home: &Path,
    live: Vec<Value>,
    running: usize,
    queued: usize,
) -> Value {
    let observed = Value::object(vec![
        (
            "root",
            s(home
                .join(".local/state/codemode-router")
                .to_str()
                .expect("fixture home")),
        ),
        ("observedAt", Float(NOW)),
        ("rows", Array(live)),
    ]);
    activity::collect_activity(
        home,
        Some(NOW),
        &activity_evidence(running, queued),
        &observed,
    )
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub(crate) fn activity_evidence(running: usize, queued: usize) -> Value {
    Value::object(vec![
        ("observedAt", Float(NOW)),
        ("complete", Bool(true)),
        (
            "counts",
            Value::object(vec![
                ("running", num(running)),
                ("queued", num(queued)),
                ("unresolved", num(0)),
            ]),
        ),
    ])
}

// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
pub fn active_projection(root: &Path, count: usize, state: &str, history: bool, age: f64) -> Value {
    assert!(!state.contains('/'));
    let flag = if history { "True" } else { "False" };
    let home = root.join(format!(
        "active-{count}-{state}-{flag}-{}",
        json::float_repr(age)
    ));
    mkdir(&home, 0o700);
    prepare_activity(&home);
    let live = (0..count)
        .map(|index| {
            Value::object(vec![
                ("runId", s(&format!("live-{index}"))),
                ("layout", s("note")),
                ("live", Bool(true)),
                ("state", s(state)),
                ("note", Value::object(vec![("sinceUnix", Float(NOW - age))])),
                ("client", s("claude")),
                ("host", s("mac")),
            ])
        })
        .collect();
    if history {
        crate::invariant_two_sided::archive(&home.join(".local/state/codemode-router"), 2.0);
    }
    let running = if state == "running" { count } else { 0 };
    activity_sample(&home, live, running, count - running)
}

// windows/agiw_win/probes_common.py: def _source(source_id, label, state, detail, age=0.0)
pub(crate) fn source(id: &str, label: &str, state: &str, detail: &str) -> Value {
    Value::object(vec![
        ("id", s(id)),
        ("label", s(label)),
        ("state", s(state)),
        (
            "ageSeconds",
            if state == "live" { Float(0.0) } else { Null },
        ),
        ("detail", s(detail)),
    ])
}

// windows/agiw_win/probes_common.py: def _string(value, limit=160)
fn cleaned(value: &Value, limit: usize) -> Option<String> {
    let Value::String(raw) = value else {
        return None;
    };
    let clean: String = json::text::codepoints(raw)
        .filter_map(char::from_u32)
        .filter(|c| python_str::isprintable(*c))
        .collect();
    let result: String = clean.trim().chars().take(limit).collect();
    (!result.is_empty()).then_some(result)
}

// windows/agiw_win/probes_workload.py: def codemode_jobs(runs_root, specs, now)
pub(crate) fn tenth(value: f64) -> Value {
    Float(format!("{value:.1}").parse().expect("rounded seconds"))
}

// windows/agiw_win/probes_workload.py: def codemode_jobs(runs_root, specs, now)
fn failed_jobs(guard: bool) -> (Value, Value) {
    let reason = if guard {
        "Job feed unavailable"
    } else {
        "code-runs folder unreadable"
    };
    let jobs = Value::object(vec![
        ("schemaVersion", num(1)),
        ("journal", s("codemode-runs")),
        ("complete", Bool(false)),
        ("inFlight", Array(vec![])),
        ("recent", Array(vec![])),
        ("lastSuccess", Null),
        ("clientsRecent", Value::object(vec![])),
        (
            "availability",
            Value::object(vec![("state", s("unknown")), ("reason", s(reason))]),
        ),
        ("liveAvailable", Bool(false)),
    ]);
    let row = if guard {
        source(
            "codemode-runs",
            "codemode runs",
            "error",
            "Probe failed (ValueError)",
        )
    } else {
        source("codemode-runs", "codemode runs", "unavailable", reason)
    };
    (jobs, row)
}

// windows/agiw_win/probes_workload.py: def codemode_jobs(runs_root, specs, now)
fn metric_row(
    name: &str,
    doc: &Value,
    index: usize,
    metric: &Value,
    age: f64,
    fast: bool,
) -> Option<Value> {
    let seconds = telemetry_records::finite_number(get(metric, "sec"), 0.0, 86400.0)?;
    let tokens = telemetry_records::finite_number(get(metric, "tok"), 0.0, 16_777_216.0)?;
    let stage = cleaned(get(metric, "stage"), 20)?;
    let model = cleaned(
        if get(metric, "served").truthy() {
            get(metric, "served")
        } else {
            get(metric, "model")
        },
        80,
    )?;
    cleaned(get(metric, "finish"), 40)?;
    let endpoint =
        cleaned(get(metric, "endpoint"), 80).and_then(|raw| url_split::urlsplit(&raw).ok());
    let lane = if fast
        && endpoint.is_some_and(|parts| {
            matches!(
                parts.hostname().as_deref(),
                Some("localhost" | "127.0.0.1" | "::1")
            ) && parts.port() == Ok(Some(1234))
        }) {
        s("fast")
    } else {
        Null
    };
    let run = cleaned(get(doc, "run_id"), 40).unwrap_or_else(|| name.to_owned());
    let finish = get(metric, "finish");
    let mismatch = get(metric, "served_mismatch") == &Bool(true);
    let state = if mismatch {
        "invalid-result"
    } else if finish == &s("stop") {
        "success"
    } else if ["error", "length", "content_filter"]
        .iter()
        .any(|v| finish == &s(v))
    {
        "error"
    } else {
        "unknown"
    };
    Some(Value::object(vec![
        ("id", s(&format!("{name}:{run}:{stage}:{index}"))),
        ("lane", lane),
        ("client", s("codemode")),
        ("stage", s(&stage)),
        ("model", s(&model)),
        ("state", s(state)),
        ("completionTokens", get(metric, "tok").clone()),
        ("elapsedSeconds", get(metric, "sec").clone()),
        (
            "approxPerSecond",
            if seconds > 0.0 {
                tenth(tokens / seconds)
            } else {
                Null
            },
        ),
        ("predictedPerSecond", Null),
        ("promptPerSecond", Null),
        (
            "flags",
            Array(if finish == &s("length") {
                vec![s("hit-token-limit")]
            } else {
                vec![]
            }),
        ),
        (
            "runVerification",
            cleaned(get(doc, "verification"), 24).map_or(Null, Value::String),
        ),
        (
            "certified",
            Bool(get(doc, "verification") == &s("CERTIFIED")),
        ),
        ("ageSeconds", tenth(age.max(0.0))),
    ]))
}

// windows/agiw_win/probes_workload.py: def codemode_jobs(runs_root, specs, now)
pub(crate) fn codemode_jobs(root: &Path, mode: &str, fast: bool, now: f64) -> (Value, Value) {
    if matches!(mode, "guard" | "unreadable" | "reparse-root")
        || root.is_symlink()
        || !root.is_dir()
    {
        return failed_jobs(mode == "guard");
    }
    let mut paths: Vec<_> = fs::read_dir(root)
        .expect("fixture runs")
        .map(|e| e.expect("run").path())
        .collect();
    paths.sort();
    let max = if mode == "scan-cap" { 3 } else { 1000 };
    let mut complete = paths.len() <= max;
    let mut missing = 0;
    let mut runs = vec![];
    for path in paths.into_iter().take(max) {
        let name = path.file_name().expect("fixture name").as_encoded_bytes();
        if name.len() < 15 || !name[..8].iter().all(u8::is_ascii_digit) {
            continue;
        }
        if path.is_symlink()
            || !path.is_dir()
            || mode == "reparse-entry" && path.ends_with("20261018T000000-run")
        {
            complete = false;
            continue;
        }
        let file = path.join("manifest.json");
        if !file.is_file() {
            missing += 1;
            continue;
        }
        runs.push((
            file.metadata()
                .expect("manifest")
                .modified()
                .expect("mtime"),
            file,
        ));
    }
    runs.sort_by(|a, b| b.cmp(a));
    let mut recent = vec![];
    let mut malformed = 0;
    let mut truncated = runs.len().saturating_sub(20);
    for (time, path) in runs.iter().take(20) {
        let age = now
            - time
                .duration_since(UNIX_EPOCH)
                .expect("manifest time")
                .as_secs_f64();
        let name = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let doc = fs::read(path)
            .ok()
            .filter(|bytes| bytes.len() <= 128000 && age >= -2.0)
            .and_then(|bytes| telemetry_records::json_object(&bytes, 128000).ok())
            .unwrap_or(Null);
        let Array(metrics) = get(&doc, "metrics") else {
            malformed += 1;
            continue;
        };
        if metrics.iter().any(|m| !matches!(m, Object(_))) {
            malformed += 1
        }
        if metrics.len() > 8 {
            truncated += 1
        }
        for (index, metric) in metrics.iter().take(8).enumerate() {
            if get(metric, "kind") != &s("local") {
                continue;
            }
            if let Some(row) = metric_row(name, &doc, index, metric, age, fast) {
                if get(&row, "state") == &s("unknown") {
                    complete = false;
                }
                recent.push(row);
            } else {
                complete = false;
            }
        }
    }
    let available =
        complete && malformed == 0 && recent.len() <= 40 && truncated == 0 && missing == 0;
    recent.truncate(40);
    let last = recent
        .iter()
        .find(|row| get(row, "state") == &s("success"))
        .map_or(Null, |r| {
            subset(r, "id lane model elapsedSeconds ageSeconds client")
        });
    let mut detail = format!("{} recent run manifests read", runs.len().min(20));
    if let Some(row) = recent.first() {
        let days = number(at(row, "ageSeconds")).unwrap() / 86400.0;
        detail += &format!("; newest run {days:.1} d ago");
    }
    if malformed > 0 {
        detail += &format!(
            "; {malformed} malformed manifest{} skipped",
            if malformed == 1 { "" } else { "s" }
        );
    }
    if missing > 0 {
        detail += &format!("; {missing} runs without manifest");
    }
    if truncated > 0 {
        detail += &format!("; {truncated} manifests exceeded the stage limit");
    }
    detail += "; rates are whole-request, not decode";
    let (mut jobs, _) = failed_jobs(false);
    jobs.set("recent", Array(recent));
    jobs.set("complete", Bool(available));
    jobs.set("observationAgeSeconds", Float(0.0));
    jobs.set("availability",Value::object(vec![("state",s(if available{"available"}else{"unknown"})),("reason",s(if available{"Completed run manifests read; live jobs not observed"}else{"Run history incomplete; a manifest was unreadable, malformed or beyond the scan limit"}))]));
    jobs.set("truncated", Bool(truncated > 0));
    jobs.set("lastSuccess", last);
    (
        jobs,
        source(
            "codemode-runs",
            "codemode runs",
            if available { "live" } else { "unavailable" },
            &detail,
        ),
    )
}

// windows/agiw_win/probes_workload.py: def route_queue(root, now=None)
pub(crate) fn route_queue(root: &Path, mode: &str) -> (Value, Value) {
    let info = |state, detail: &str| source("route-queue", "Route queue", state, detail);
    if !root.is_dir() || mode == "guard" {
        let row = if mode == "guard" {
            info("error", "Probe failed (ValueError)")
        } else {
            info(
                "unavailable",
                "Route queue unreadable, hidden, malformed or future-dated",
            )
        };
        return (
            Value::object(vec![
                ("status", Null),
                ("runId", Null),
                ("pipelines", Array(vec![])),
                ("pipelinesComplete", Bool(false)),
                ("queue", Null),
            ]),
            row,
        );
    }

    let mut counts = [0usize; 3];
    let mut oldest = None::<f64>;
    let mut stale_pending = 0;
    let mut capped = false;
    let mut complete = true;
    for (idx, state) in ["pending", "claimed", "completed"].iter().enumerate() {
        let limit = if mode == "capped" { 3 } else { 1000 };
        for (i, entry) in fs::read_dir(root.join(state))
            .expect("fixture queue")
            .enumerate()
        {
            if i >= limit {
                complete = false;
                capped = true;
                break;
            }
            let entry = entry.expect("queue file");
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext == "json") {
                continue;
            }
            let info = entry.metadata().expect("queue file status");
            if !info.is_file() {
                complete = false;
                continue;
            }
            counts[idx] += 1;
            if idx == 0 {
                let mtime = info
                    .modified()
                    .expect("queue time")
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture epoch")
                    .as_secs_f64();
                let age = (NOW - mtime).max(0.0);
                oldest = Some(oldest.unwrap_or(0.0).max(age));
                if age > 86400.0 {
                    stale_pending += 1;
                }
            }
        }
    }
    let [pending, claimed, completed] = counts;
    let mut queue = Value::object(vec![
        ("complete", Bool(complete)),
        ("pending", num(pending)),
        ("stalePending", num(stale_pending)),
        ("claimed", num(claimed)),
        ("staleClaimed", num(0)),
        ("completed", num(completed)),
        ("oldestPendingSeconds", oldest.map_or(Null, tenth)),
        ("staleAfterSeconds", Float(900.0)),
    ]);
    let (status, row) = if capped {
        queue.set("pending", Null);
        queue.set("stalePending", Null);
        queue.set("oldestPendingSeconds", Null);
        queue.set(
            "truncated",
            Value::object(vec![
                ("pending", Bool(true)),
                ("claimed", Bool(false)),
                ("completed", Bool(false)),
            ]),
        );
        (Null,info("unavailable",&format!("{pending}+ pending · {claimed} claimed · {completed} completed; queue scan incomplete")))
    } else {
        let mut detail = format!("{pending} pending · {claimed} claimed · {completed} completed");
        if !complete {
            for key in [
                "pending",
                "stalePending",
                "claimed",
                "staleClaimed",
                "completed",
                "oldestPendingSeconds",
            ] {
                queue.set(key, Null);
            }
            detail = "Queue entry could not be inspected; counts unknown".to_owned();
        }
        if stale_pending > 0 {
            detail+=&format!(" · {stale_pending} pending untouched for over a day (stale, not queued; oldest {:.0} d)",oldest.expect("pending age") / 86400.0);
        }
        if claimed > 0 {
            detail += &format!(
                " · {claimed} recent claim{}; execution unknown",
                if claimed == 1 { "" } else { "s" }
            );
        }
        let state = if !complete {
            "unknown"
        } else if claimed > 0 {
            "claimed"
        } else if pending > stale_pending {
            "queued"
        } else {
            "idle"
        };
        (
            s(state),
            info(if complete { "live" } else { "incomplete" }, &detail),
        )
    };
    (
        Value::object(vec![
            ("status", status),
            ("stage", Null),
            ("runId", Null),
            ("pipelines", Array(vec![])),
            ("pipelinesComplete", Bool(complete && counts == [0; 3])),
            ("queue", queue),
        ]),
        row,
    )
}

// windows/agiw_win/collect.py: def collect(self, *, slot_observations=None)
fn machine_rows(loaded: usize, busy: usize, missing_mac: &str) -> Value {
    let known = loaded > 0;
    let pc = Value::object(vec![
        ("id", s("fixture-pc")),
        ("name", s("fixture-pc")),
        ("platform", s("windows")),
        ("label", s("This PC")),
        ("role", s("this-machine")),
        ("state", s(if known { "up" } else { "unknown" })),
        (
            "reason",
            s(if known {
                "serving"
            } else {
                "lane-state-unknown"
            }),
        ),
        (
            "detail",
            s(if known {
                "Every lane answers as declared"
            } else {
                "Lane state unknown (not configured, pending, stale or unreadable)"
            }),
        ),
        ("trust", s("local")),
        ("relayedBy", Null),
        ("source", s("local")),
        ("ageSeconds", Float(0.0)),
        ("observedUnix", Float(NOW)),
        ("health", s(if known { "ok" } else { "unknown" })),
        ("loadedCount", if known { num(loaded) } else { Null }),
        ("version", s("1.1.0")),
        ("handsOff", Null),
        ("peerLink", Null),
        ("host", s("fixture-pc")),
        (
            "reasonCode",
            s(if known { "observed" } else { "unavailable" }),
        ),
        (
            "observedAt",
            s(&machine_state::utc_iso_milliseconds(&Float(NOW)).unwrap()),
        ),
        ("freshForSeconds", Float(3.0)),
        ("modelsComplete", Bool(known)),
        ("busyCount", if known { num(busy) } else { Null }),
        ("promptTokensPerSecond", Null),
        ("generationTokensPerSecond", Null),
    ]);
    let mac = Value::object(vec![
        ("id", s("mac")),
        ("name", Null),
        ("platform", s("mac")),
        ("label", s("Mac")),
        ("role", s("peer")),
        ("state", s("unknown")),
        ("reason", s("unconfigured")),
        ("detail", s(missing_mac)),
        ("trust", Null),
        ("relayedBy", Null),
        ("source", Null),
        ("ageSeconds", Null),
        ("observedUnix", Null),
        ("health", s("unknown")),
        ("loadedCount", Null),
        ("version", Null),
        ("handsOff", Null),
        ("peerLink", Null),
        ("host", s("mac")),
        ("reasonCode", s("not_configured")),
        ("observedAt", Null),
        ("freshForSeconds", Float(30.0)),
        ("modelsComplete", Bool(false)),
        ("busyCount", Null),
        ("promptTokensPerSecond", Null),
        ("generationTokensPerSecond", Null),
    ]);
    Array(vec![pc, mac])
}

// windows/agiw_win/collect.py: def collect(self, *, slot_observations=None)
pub(crate) fn windows_collect(
    (jobs, job_source): (Value, Value),
    (pipeline, queue_source): (Value, Value),
    lanes: Vec<Value>,
    models: Vec<Value>,
    worker_lanes: Value,
) -> Value {
    let complete =
        get(&jobs, "complete") == &Bool(true) && get(&pipeline, "pipelinesComplete") == &Bool(true);
    let configured = !lanes.is_empty();
    let state = if configured { "ready" } else { "unknown" };
    let missing_mac =
        "No Mac configured in llm-lab/mac-reach/hosts.json; Mac reports are not attributed";
    let pair_detail = "NVIDIA PAIR presence unknown (process list unavailable)";
    let hands_detail = "Unknown: GPU load not read, full-screen state not read";
    let mut sources = vec![];
    if configured {
        sources.push(source(
            "lane-config",
            "Lane layout",
            "live",
            "Complete fixture configuration",
        ));
    }
    sources.extend([
        source(
            "llama-slots",
            "Lane activity",
            "live",
            "Slot activity read from every lane",
        ),
        source(
            "lane-inventory",
            "Lane inventory",
            "live",
            "Every declared lane answered or refused within its probe deadline",
        ),
        job_source,
        queue_source,
        source(
            "mac-presence",
            "Mac (SharedChami presence)",
            "unavailable",
            missing_mac,
        ),
        source("nvidia-pair", "NVIDIA PAIR", "unavailable", pair_detail),
        source("hands-off", "Hands off", "unavailable", hands_detail),
    ]);
    let components = Array(vec![
        Value::object(vec![("id",s("nisi")),("state",s(state))]),
        Value::object(vec![("id",s("jev")),("label",s("Jev")),("state",s("unknown")),("detail",s("Jev triage runs through the route queue on this PC; no passive opt-in record is read")),("lastJudgedAgeSeconds",Null)]),
        Value::object(vec![("id",s("pair")),("label",s("NVIDIA PAIR")),("evidence",s("process+listener")),("state",s("unknown")),("processCount",Null),("engineCount",Null),("listeners",Array(vec![])),("unattributedPorts",Array(vec![])),("lanExposed",Null),("uninspected",Null),("detail",s(pair_detail))]),
    ]);
    let worker = Value::object(vec![
        (
            "state",
            s(if configured { "advertised" } else { "unknown" }),
        ),
        ("ageSeconds", Float(0.0)),
        ("workerVersion", s("win-1.1.0")),
        ("scope", s("local-observer")),
        (
            "detail",
            s(if configured {
                "Lanes read directly on this PC"
            } else {
                "Lane availability unknown on this PC"
            }),
        ),
        ("lanes", worker_lanes),
        ("gpus", Array(vec![])),
    ]);
    let activity = Value::object(vec![("schemaVersion",num(1)),("runs",Array(vec![])),("sampledAt",Float(NOW)),("currentEvidence",Value::object(vec![("scope",s("not-applicable")),("complete",Bool(false)),("count",Null),("running",Null),("queued",Null),("observedAt",Null),("expiresAt",Null),("reason",s("NOT AVAILABLE YET: router journal producer is not connected; PC job evidence is separate"))])),("complete",Bool(complete)),("historyBound",Value::object(vec![("truncated",Bool(!complete)),("missingFromAgeSeconds",if complete{Null}else{Float(0.0)})]))]);
    let mac = Value::object(vec![
        ("state", s("unknown")),
        ("via", Null),
        ("name", Null),
        ("configuredName", Null),
        ("ageSeconds", Null),
        ("models", Array(vec![])),
        ("loadedCount", Null),
        ("latencyMs", Null),
        ("address", Null),
        ("reason", s("unconfigured")),
        ("verified", Bool(false)),
        ("detail", s(missing_mac)),
    ]);
    let hands = Value::object(vec![
        ("active", Null),
        ("state", s("unknown")),
        ("reasons", Array(vec![])),
        (
            "unknown",
            Array(vec![s("gpu-load-unknown"), s("fullscreen-unknown")]),
        ),
        ("cause", Null),
        ("agiwOnly", Null),
        ("thresholdPercent", Float(40.0)),
        ("fullscreen", Null),
        ("gpus", Array(vec![])),
        ("detail", s(hands_detail)),
    ]);
    let machines = machine_rows(
        lanes.len(),
        lanes
            .iter()
            .filter(|l| get(l, "status") == &s("busy"))
            .count(),
        missing_mac,
    );
    Value::object(vec![("schemaVersion",num(1)),("host",s("windows")),("edition",s("windows")),("observerVersion",s("1.1.0")),("laneActivityFreshSeconds",Float(5.0)),("laneFreshSeconds",Float(11.8)),("build",Value::object(vec![("version",s("1.1.0")),("commit",Null),("dirty",Null),("installedAt",Null),("provenance",s("unverified")),("state",s("absent")),("detail",s("No build.json (source checkout); commit unknown"))])),("observedAt",s(&machine_state::utc_iso(&Float(NOW)).unwrap())),("sampledAt",Float(NOW)),("models",Array(models)),("sources",Array(sources)),("pipeline",pipeline),("components",components),("windowsWorker",worker),("windowsJobs",jobs),("memory",Value::object(vec![("level",s("unknown"))])),("activity",activity),("macPeer",mac),("share",Value::object(vec![("state",s(state))])),("clients",Array(vec![])),("peers",Array(vec![])),("hostId",s("fixture-pc")),("localCallers",Null),("pcAdapters",Array(vec![])),("pcGpus",Array(vec![])),("lanes",Array(lanes)),("handsOff",hands),("modelControl",Value::object(vec![("supported",Bool(false)),("reason",s("This Windows dashboard monitors models only. Load and unload are unavailable."))])),("machines",machines)])
}

// invariant_dimensions.py: def windows_snapshot(root, mode, queue_mode)
pub(crate) fn draft_metric() -> Value {
    Value::object(vec![
        ("kind", s("local")),
        ("stage", s("draft")),
        ("endpoint", s("http://127.0.0.1:1234")),
        ("model", s("fixture/model")),
        ("tok", num(1)),
        ("sec", num(1)),
        ("finish", s("stop")),
    ])
}

// invariant_dimensions.py: def windows_snapshot(root, mode, queue_mode)
pub fn windows_snapshot(root: &Path, mode: &str, queue_mode: &str) -> Value {
    assert!(!mode.contains('/') && !queue_mode.contains('/'));
    let folder = root.join(format!("win-{mode}-{queue_mode}"));
    mkdir(&folder, 0o777);
    let runs = folder.join("runs");
    if mode != "missing" {
        directory(&runs);
    }
    let queue = folder.join("bin/online-code-route-queue");
    if queue_mode != "missing" {
        for state in ["pending", "claimed", "completed"] {
            directory(&queue.join(state));
        }
    }
    let count = match mode {
        "partial" => 2,
        "cap40" => 41,
        "run-bound" => 20,
        "recent-cap" => 6,
        "scan-cap" => 4,
        "bad" | "good" | "metrics8" | "invalid-metric" | "metricscap" | "missingmanifest"
        | "future" => 1,
        _ => 0,
    };
    for i in 0..count {
        let run = runs.join(format!("20261018-120000-{i:03}"));
        directory(&run);
        if mode == "missingmanifest" {
            continue;
        }
        let mut metrics = vec![draft_metric()];
        if matches!(mode, "metricscap" | "metrics8" | "recent-cap") {
            metrics = (0..if mode == "metricscap" { 9 } else { 8 })
                .map(|j| {
                    let mut m = draft_metric();
                    m.set("stage", s(&format!("stage{j}")));
                    m
                })
                .collect();
        } else if mode == "invalid-metric" {
            metrics.push(Null);
        }
        let doc = Value::object(vec![
            ("run_id", s(&format!("fixture-{i}"))),
            ("metrics", Array(metrics)),
        ]);
        let raw = if mode == "bad" || mode == "partial" && i == 0 {
            "{bad".to_owned()
        } else {
            json::dumps(&doc, json::DUMPS_COMPACT)
        };
        write_file(
            &run.join("manifest.json"),
            &raw,
            if mode == "future" { -60.0 } else { 1.0 },
        );
    }
    if matches!(queue_mode, "capped" | "one") {
        for i in 0..if queue_mode == "capped" { 4 } else { 1 } {
            write_file(&queue.join(format!("pending/{i}.json")), "{}", 1.0);
        }
    }
    windows_collect(
        codemode_jobs(&runs, mode, false, NOW),
        route_queue(&queue, queue_mode),
        vec![],
        vec![],
        Value::object(vec![]),
    )
}

// invariant_dimensions.py: def generate()
fn run_entry(root: &Path, kind: &str, neighbor: bool) -> (Value, Value) {
    let runs = root.join(format!("runs-{kind}-{neighbor}"));
    directory(&runs);
    let manifest = |name: &str| {
        let doc = Value::object(vec![(
            "metrics",
            Array(vec![without(&draft_metric(), "endpoint")]),
        )]);
        write_file(
            &runs.join(name).join("manifest.json"),
            &json::dumps(&doc, json::DUMPS_COMPACT),
            0.0,
        );
    };
    if neighbor {
        manifest("20261018T000000-valid");
    }
    let entry = runs.join("20261018T000000-run");
    match kind {
        "directory" | "reparse-entry" => manifest("20261018T000000-run"),
        "file" => write_file(&entry, "run-shaped non-directory", 0.0),
        "symlink" => std::os::unix::fs::symlink(root, entry).expect("linked fixture entry"),
        "linked-root" => {
            let link = root.join(format!("link-{neighbor}"));
            std::os::unix::fs::symlink(&runs, &link).expect("linked fixture root");
            return codemode_jobs(&link, kind, false, NOW);
        }
        _ => {}
    }
    codemode_jobs(&runs, kind, false, NOW)
}

// invariant_dimensions.py: def generate()
fn lane_journal(template: &Value, generated: &mut Vec<Value>) {
    grid!(
        (complete, [Bool(true), Bool(false), Null]),
        (count, [0, 1, 3]),
        (lanes, [&["fast"][..], &["deep"][..], &["fast", "deep"][..]]),
        (
            age,
            [
                Value::integer(-1),
                num(0),
                num(3),
                num(90),
                Float(90.01),
                num(301)
            ]
        ),
        (slots, ["known", "partial"]),
        (identity, ["unique", "duplicate"]),
        (snapshot_age, [0, 1, 3]),
        {
            let mut doc = template.clone();
            doc.set("sampledAt", Float(NOW - snapshot_age as f64));
            doc.set("fullSampledAt", Float(NOW - snapshot_age as f64));
            let known = slots == "known";
            let specs = lanes
                .iter()
                .map(|&id| {
                    (
                        id,
                        Value::object(vec![
                            ("up", Bool(true)),
                            ("model", s("fixture/model")),
                            ("slotsBusy", if known { num(0) } else { Null }),
                            ("slotsTotal", if known { num(2) } else { Null }),
                        ]),
                    )
                })
                .collect();
            doc.set(
                "windowsWorker",
                Value::object(vec![
                    ("state", s("advertised")),
                    ("ageSeconds", num(0)),
                    ("lanes", Value::object(specs)),
                ]),
            );
            let jobs = field_mut(&mut doc, "windowsJobs");
            let recent = lanes
                .iter()
                .map(|id| {
                    Value::object(vec![
                        ("id", s(&format!("done-{id}"))),
                        ("client", s("claude")),
                        ("lane", s(id)),
                        ("state", s("success")),
                        ("ageSeconds", num(1)),
                        ("predictedPerSecond", num(20)),
                    ])
                })
                .collect();
            jobs.set("recent", Array(recent));
            if complete == Null {
                *jobs = without(jobs, "complete");
            } else {
                jobs.set("complete", complete.clone());
            }
            let mut live = std::collections::BTreeSet::new();
            let in_flight = (0..count)
                .map(|i| {
                    let unique = identity == "unique";
                    let id = if unique { i } else { 0 };
                    let lane = lanes[i % lanes.len()];
                    let elapsed = if !unique && i % 2 == 1 {
                        num(301)
                    } else {
                        age.clone()
                    };
                    let seconds = number(&elapsed).unwrap();
                    if complete == Bool(true)
                        && seconds >= 0.0
                        && seconds + snapshot_age as f64 <= 90.0
                    {
                        live.insert(lane);
                    }
                    Value::object(vec![
                        ("id", s(&format!("job-{id}"))),
                        ("model", s(&format!("fixture/model-{i}"))),
                        ("client", s("claude")),
                        ("lane", s(lane)),
                        ("ageSeconds", elapsed),
                        ("timeoutSeconds", num(60)),
                    ])
                })
                .collect();
            jobs.set("inFlight", Array(in_flight));
            let inputs = Value::object(vec![
                ("complete", complete.clone()),
                ("count", num(count)),
                ("lanes", Array(lanes.iter().map(|id| s(id)).collect())),
                ("age", age.clone()),
                ("slots", s(slots)),
                ("identity", s(identity)),
                ("snapshotAge", num(snapshot_age)),
            ]);
            let expected = Value::object(vec![
                ("known", Bool(complete == Bool(true))),
                ("live", Bool(!live.is_empty())),
                ("liveLanes", Array(live.into_iter().map(s).collect())),
            ]);
            generated.push(case("lane-journal", inputs, doc, expected, vec![]));
        }
    );
}

// invariant_dimensions.py: def generate()
fn caller_record(
    models: &[Value],
    bad: &str,
    target: &str,
    adjacent: bool,
    order: &str,
) -> (Value, Value) {
    let run = |args: &[String], _: f64| {
        let listener = args.iter().any(|a| a == "-sTCP:LISTEN");
        let output = if listener {
            "p982\ncServer\nn127.0.0.1:1234\n"
        } else {
            "p982\ncServer\nn127.0.0.1:1234->127.0.0.1:50000\np9\ncClient\nn127.0.0.1:50000->127.0.0.1:1234\n"
        };
        let stdout = if args.iter().any(|arg| arg == &format!("-sTCP:{target}")) {
            if !adjacent {
                bad.to_owned()
            } else if order == "before" {
                format!("{bad}{output}")
            } else {
                format!("{output}{bad}")
            }
        } else {
            output.to_owned()
        };
        Ok(CommandOutput {
            returncode: 0,
            stdout,
            stderr: String::new(),
        })
    };
    let mut local = LocalCallers::new(
        Some(Box::new(run)),
        Some(Box::new(|| 100.0)),
        Some(Box::new(|_| Some("/fixture/LM Studio".into()))),
    );
    let (value, row) = local.sample(
        models,
        &num(1234),
        Some(&[num(982), s("/fixture/LM Studio")]),
        &Bool(true),
    );
    (value.map_or(Null, Array), row)
}

// invariant_dimensions.py: def generate()
pub fn generate(root: &Path) -> Vec<Value> {
    let template = base();
    let mut generated = Vec::new();
    grid!(
        (
            capture,
            [
                Float(NOW),
                Null,
                Float(1e20),
                Float(-1e20),
                Float(8.64e12),
                Float(-8.64e12),
                Float(8.64e12 + 0.001)
            ]
        ),
        (frozen, ["paused", "disconnected"]),
        {
            let mut doc = template.clone();
            doc.set("sampledAt", capture.clone());
            doc.set("fullSampledAt", capture.clone());
            let representable = matches!(capture,Float(n) if n.abs()<=8.64e12);
            generated.push(case(
                "capture-range",
                Value::object(vec![("capture", capture.clone()), ("frozen", s(frozen))]),
                doc,
                Value::object(vec![("representable", Bool(representable))]),
                vec![],
            ));
        }
    );
    grid!(
        (
            kind,
            [
                "empty",
                "directory",
                "file",
                "symlink",
                "linked-root",
                "reparse-entry",
                "reparse-root"
            ]
        ),
        (neighbor, [false, true]),
        {
            let mut doc = template.clone();
            let (jobs, src) = run_entry(root, kind, neighbor);
            doc.set("windowsJobs", jobs);
            let retained = if matches!(kind, "linked-root" | "reparse-root") {
                0
            } else {
                usize::from(neighbor) + usize::from(kind == "directory")
            };
            generated.push(case(
                "run-entry-kind",
                Value::object(vec![("kind", s(kind)), ("neighbor", Bool(neighbor))]),
                doc,
                Value::object(vec![
                    ("complete", Bool(matches!(kind, "empty" | "directory"))),
                    ("retained", num(retained)),
                ]),
                vec![("source", src)],
            ));
        }
    );
    let limits = [0, 1, 4, 5, 8, 9];
    grid!((running, limits), (queued, limits), (age, [0, 300, 301]), {
        let mut doc = template.clone();
        let (pipe, counts) = projection(root, running, queued, age as f64, false);
        doc.set("pipeline", pipe);
        let n = running + queued;
        let fresh = age <= 300 || n == 0;
        generated.push(case(
            "combined-projection",
            Value::object(vec![
                ("running", num(running)),
                ("queued", num(queued)),
                ("age", num(age)),
            ]),
            doc,
            Value::object(vec![
                ("complete", Bool(n <= 8 && fresh)),
                ("count", num(n)),
                ("countsComplete", Bool(running <= 8 && queued <= 8 && fresh)),
            ]),
            vec![("counts", counts)],
        ));
    });
    grid!(
        (count, [0, 1, 11, 12, 13, 17]),
        (state, ["running", "waiting"]),
        (history, [false, true]),
        {
            let act = active_projection(root, count, state, history, 1.0);
            let mut doc = template.clone();
            doc.set("activity", without(&act, "sources"));
            let n = count + usize::from(history);
            generated.push(case(
                "active-bound",
                Value::object(vec![
                    ("count", num(count)),
                    ("state", s(state)),
                    ("history", Bool(history)),
                ]),
                doc,
                Value::object(vec![("complete", Bool(n <= 12)), ("count", num(n))]),
                vec![("sources", at(&act, "sources").clone())],
            ));
        }
    );
    lane_journal(&template, &mut generated);
    grid!(
        (status, [s("bogus"), s(""), Null, num(12), s("SUCCESS")]),
        (order, ["before", "after"]),
        (age, [1, 5, 31]),
        (lane, ["fast", "deep"]),
        {
            let record = Value::object(vec![
                ("v", num(1)),
                ("event", s("enqueued")),
                ("id", s(&format!("mac-20260925-080000-{}", "a".repeat(32)))),
                ("unix", Float(NOW - age as f64)),
                ("model", s("fixture/model")),
                ("client", s("claude")),
                ("lane", s(if lane == "fast" { "amd" } else { "bionic" })),
                ("timeout", num(60)),
                ("pid", num(99)),
            ]);
            let mut result = record.clone();
            result.set("event", s("result"));
            result.set("status", status.clone());
            let rows = if order == "before" {
                [result, record]
            } else {
                [record, result]
            };
            let (jobs, row) = windows_jobs(&rows);
            let mut doc = template.clone();
            doc.set("windowsJobs", jobs);
            generated.push(case(
                "invalid-result",
                Value::object(vec![
                    ("status", status.clone()),
                    ("order", s(order)),
                    ("age", num(age)),
                    ("lane", s(lane)),
                ]),
                doc,
                Value::object(vec![("complete", Bool(false))]),
                vec![("source", row)],
            ));
        }
    );
    grid!(
        (
            mode,
            [
                "empty",
                "missing",
                "unreadable",
                "guard",
                "bad",
                "partial",
                "cap40",
                "metricscap",
                "scan-cap",
                "missingmanifest",
                "future",
                "good",
                "run-bound",
                "recent-cap",
                "metrics8",
                "invalid-metric"
            ]
        ),
        (queue, ["empty", "missing", "capped", "guard", "one"]),
        {
            let jobs = matches!(mode, "empty" | "good" | "run-bound" | "metrics8");
            let pipeline = queue == "empty";
            generated.push(case(
                "windows-producer",
                Value::object(vec![("mode", s(mode)), ("queue", s(queue))]),
                windows_snapshot(root, mode, queue),
                Value::object(vec![
                    ("jobsComplete", Bool(jobs)),
                    ("pipelineComplete", Bool(pipeline)),
                    ("complete", Bool(jobs && pipeline)),
                ]),
                vec![],
            ));
        }
    );
    let flags = [Bool(true), Bool(false), Null, s("true"), num(1)];
    grid!(
        (a, &flags),
        (b, &flags),
        (c, &flags),
        (retained, [false, true]),
        {
            let mut doc = template.clone();
            for (name, key, flag) in [
                ("activity", "complete", a),
                ("windowsJobs", "complete", b),
                ("pipeline", "pipelinesComplete", c),
            ] {
                let row = field_mut(&mut doc, name);
                if flag == &Null {
                    *row = without(row, key);
                } else {
                    row.set(key, flag.clone());
                }
            }
            if retained {
                field_mut(&mut doc, "windowsJobs").set(
                    "recent",
                    Array(vec![Value::object(vec![
                        ("id", s("answer")),
                        ("state", s("success")),
                        ("ageSeconds", num(1)),
                        ("client", s("claude")),
                        ("model", s("fixture/model")),
                    ])]),
                );
            }
            generated.push(case(
                "completeness-envelope",
                Value::object(vec![
                    ("flags", Array(vec![a.clone(), b.clone(), c.clone()])),
                    ("retained", Bool(retained)),
                ]),
                doc,
                Value::object(vec![(
                    "complete",
                    Bool([a, b, c].iter().all(|v| **v == Bool(true))),
                )]),
                vec![],
            ));
        }
    );
    let malformed = [
        "pBAD\ncClient\nnconnection\n",
        "p\ncClient\nnconnection\n",
        "p0\ncClient\nnconnection\n",
        "p-1\ncClient\nnconnection\n",
        "p1.5\ncClient\nnconnection\n",
        "p2147483648\ncClient\nnconnection\n",
        "p12x\ncClient\nnconnection\n",
        "cBefore\nnconnection\n",
        "nBefore\n",
        "p9\n",
    ];
    grid!(
        (bad, malformed),
        (target, ["LISTEN", "ESTABLISHED"]),
        (adjacent, [false, true]),
        (order, ["before", "after"]),
        {
            let (callers, src) =
                caller_record(array(at(&template, "models")), bad, target, adjacent, order);
            let mut doc = template.clone();
            doc.set("localCallers", callers);
            generated.push(case(
                "caller-record",
                Value::object(vec![
                    ("bad", s(bad)),
                    ("target", s(target)),
                    ("adjacent", Bool(adjacent)),
                    ("order", s(order)),
                ]),
                doc,
                Value::object(vec![("known", Bool(false))]),
                vec![("source", src)],
            ));
        }
    );
    generated
}
