use super::{
    active::identity_key, active_rows_with_observation, archive_files, current_run_evidence, field,
    finite, number, project_archive, project_monitor_receipt, read_archive, receipt_files,
    require_get, rounded, string, ActivityError, Listing, CONSISTENCY_STATUS, MAX_AGE, MAX_RUNS,
    RUN_EVIDENCE_MAX_AGE,
};
use crate::json::Value::{self, Array, Bool, Float, Null};
use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_FLAGGED_KEPT: usize = 4;

// activity.py: def _receipt_runs(now, paths=None)
pub fn receipt_runs(receipts: &Path, now: f64, paths: Option<&mut Listing>) -> Vec<Value> {
    let mut local;
    let paths = match paths {
        Some(paths) => paths,
        None => {
            local = receipt_files(receipts);
            &mut local
        }
    };
    let mut runs = Vec::new();
    for path in &paths.paths {
        match read_archive(path).ok().and_then(|item| {
            project_monitor_receipt(&item, now).expect("receipt object with projected calls")
        }) {
            Some(item) => runs.push(item),
            None => paths.read_failed = true,
        }
    }
    runs
}

// activity.py: def _history_source(source_id, label, paths, runs)
pub fn history_source(
    source_id: &str,
    label: &str,
    paths: Option<&Listing>,
    runs: &[Value],
) -> Value {
    let age = runs
        .iter()
        .filter_map(|row| row.get("ageSeconds"))
        .filter(|v| finite(v))
        .min_by(|a, b| number(a).partial_cmp(&number(b)).expect("finite ages"))
        .unwrap_or(const { &Null });
    let mut source = Value::object(vec![
        ("id", Value::string(source_id)),
        ("label", Value::string(label)),
        ("state", Null),
        ("ageSeconds", age.clone()),
    ]);
    let (state, detail) = if let Some(paths) = paths {
        let complete = !paths.read_failed && !paths.scan_cut && paths.cut_mtime.is_none();
        source.set("observationAgeSeconds", Float(0.0));
        source.set("complete", Bool(complete));
        if complete {
            ("live", "Completed history read")
        } else {
            ("unavailable", "History read incomplete or capped")
        }
    } else {
        let state = if number(age).is_some_and(|v| v <= MAX_AGE) {
            "live"
        } else if runs.is_empty() {
            "unavailable"
        } else {
            "stale"
        };
        (
            state,
            "Bounded historical records; read coverage unverified",
        )
    };
    source.set("state", Value::string(state));
    source.set("detail", Value::string(detail));
    source
}

// activity.py: def _flagged(row)
pub fn flagged(row: &Value) -> Result<bool, ActivityError> {
    require_get(row)?;
    Ok(string(field(row, "hostAcceptance")) == Some("REJECTED")
        || field(row, "reviewSummaryContradiction") == &Bool(true)
        || string(field(field(row, "reviewConsistency"), "status"))
            .is_some_and(|s| CONSISTENCY_STATUS.contains(&s)))
}

// activity.py: def _bounded_history(runs, room)
pub fn bounded_history(
    runs: Vec<Value>,
    room: isize,
) -> Result<(Vec<Value>, Vec<Value>), ActivityError> {
    let room = room.max(0) as usize;
    if runs.len() <= room {
        return Ok((runs, Vec::new()));
    }
    let mut sources = HashSet::new();
    let mut pinned = Vec::new();
    let mut flags = Vec::new();
    for (index, row) in runs.iter().enumerate() {
        require_get(row)?;
        if sources.insert(identity_key(field(row, "source"))?) {
            pinned.push(index);
        } else if flags.len() < MAX_FLAGGED_KEPT && flagged(row)? {
            flags.push(index);
        }
    }
    let mut keep: HashSet<_> = pinned.into_iter().chain(flags).take(room / 2).collect();
    for i in 0..room {
        if keep.len() == room {
            break;
        }
        keep.insert(i);
    }
    let mut kept = Vec::with_capacity(room);
    let mut dropped = Vec::with_capacity(runs.len() - room);
    for (i, row) in runs.into_iter().enumerate() {
        if keep.contains(&i) {
            kept.push(row);
        } else {
            dropped.push(row);
        }
    }
    Ok((kept, dropped))
}

// activity.py: def _history_bound(listings, dropped, sampled, *, active_incomplete=False)
pub fn history_bound(
    listings: &[&Listing],
    dropped: &[Value],
    sampled: f64,
    active_incomplete: bool,
) -> Value {
    let mut floors = Vec::new();
    if active_incomplete {
        floors.push(Float(0.0));
    }
    for paths in listings {
        if paths.scan_cut || paths.read_failed {
            floors.push(Float(0.0));
        }
        if let Some(cut) = paths.cut_mtime.filter(|v| v.is_finite()) {
            floors.push(Float((sampled - cut).max(0.0)));
        }
    }
    let ages = dropped.iter().map(|row| field(row, "ageSeconds"));
    floors.extend(ages.clone().filter(|v| finite(v)).cloned());
    if ages.into_iter().any(|v| !finite(v)) {
        floors.push(Float(0.0));
    }
    let minimum = floors
        .into_iter()
        .min_by(|a, b| number(a).partial_cmp(&number(b)).expect("finite ages"));
    let age = match minimum {
        Some(Float(v)) => Float(rounded(v.abs()).copysign(v)),
        Some(integer) => integer,
        None => Null,
    };
    Value::object(vec![
        ("truncated", Bool(age != Null)),
        ("missingFromAgeSeconds", age),
    ])
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn history(
    sampled: f64,
    receipts: &Path,
    receipt_paths: &mut Listing,
    archive_paths: &mut Listing,
) -> (Vec<Value>, Value, Value) {
    let mut runs = receipt_runs(receipts, sampled, Some(receipt_paths));
    let receipt_source = history_source(
        "monitor-receipts",
        "Sanitized call receipts",
        Some(receipt_paths),
        &runs,
    );
    let receipt_count = runs.len();
    for path in &archive_paths.paths {
        let Some(item) = read_archive(path).ok().and_then(|record| {
            project_archive(&record, sampled).expect("archive object with projected calls")
        }) else {
            archive_paths.read_failed = true;
            continue;
        };
        let receipt = runs[..receipt_count].iter_mut().rev().find(|row| {
            field(row, "attemptId") != &Null && row.get("attemptId") == item.get("attemptId")
        });
        if let Some(row) = receipt.filter(|row| {
            field(row, "_routerRequestSha256") != &Null
                && row.get("_routerRequestSha256") == item.get("_routerRequestSha256")
                && row.get("status") == item.get("status")
        }) {
            for key in [
                "completionEvidence",
                "completionEvidenceSource",
                "testsStatus",
            ] {
                row.set(key, field(&item, key).clone());
            }
        } else {
            runs.push(item);
        }
    }
    let archive_source = history_source(
        "router-archive",
        "Recent completed routes",
        Some(archive_paths),
        &runs[receipt_count..],
    );
    let time = |v: &Value| number(field(v, "recordedAt")).unwrap_or(f64::NEG_INFINITY);
    runs.sort_by(|a, b| time(b).partial_cmp(&time(a)).expect("ordered timestamps"));
    (runs, receipt_source, archive_source)
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn active_source(
    active: &[Value],
    problem: bool,
    listing: &str,
    dropped: bool,
    sampled: f64,
) -> Value {
    let cut = if listing == "truncated" {
        "; the active/ listing was cut at 4096 entries"
    } else {
        ""
    };
    let mut source = Value::object(vec![
        ("id", Value::string("router-active")),
        ("label", Value::string("Current router checkpoint")),
        ("state", Value::string("unavailable")),
        ("ageSeconds", Null),
        ("detail", Null),
    ]);
    let (state, detail) = if active.is_empty() {
        if problem {
            (
                "error",
                "Router checkpoint invalid or unreadable, or the router run directory is unsafe"
                    .to_string(),
            )
        } else if listing == "truncated" {
            (
                "error",
                "No unresolved router pointer among the listed records".to_string(),
            )
        } else {
            let state = if listing == "ok" {
                source.set("observationAgeSeconds", Float(0.0));
                "live"
            } else {
                "unavailable"
            };
            (
                state,
                "No unresolved router pointer; history is reported separately".to_string(),
            )
        }
    } else {
        let live = active
            .iter()
            .filter(|r| matches!(string(field(r, "activity")), Some("running" | "queued")))
            .count();
        let age = active
            .iter()
            .filter_map(|r| number(field(r, "ageSeconds")))
            .reduce(f64::min);
        let observed = active
            .iter()
            .filter_map(|r| number(field(r, "livenessObservedAt")))
            .map(|t| sampled - t)
            .reduce(f64::max)
            .unwrap_or(0.0);
        source.set("ageSeconds", age.map_or(Null, Float));
        source.set("observationAgeSeconds", Float(observed));
        let state = if problem {
            "error"
        } else if live > 0 || age.is_some_and(|v| v <= MAX_AGE) {
            "live"
        } else {
            "stale"
        };
        let mut detail = if live == 0 {
            "Checkpoint sampled; live execution and generation are unverified".into()
        } else {
            let prefix = if dropped { "at least " } else { "" };
            format!("{prefix}{} router run record(s) sampled; {prefix}{live} verified live by their layout's liveness checks", active.len())
        };
        if problem {
            detail
                .push_str("; the router run directory is unsafe or another record was unreadable");
        }
        (state, detail)
    };
    source.set("state", Value::string(state));
    source.set("detail", Value::string(detail + cut));
    source
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn trace_keys(rows: &mut [Value]) -> Value {
    let mut keys = Vec::new();
    for row in rows {
        let id = string(field(row, "runId")).expect("projected run id");
        let key = if let Some(layout) = string(field(row, "layout")) {
            format!("router-active:{id}:{layout}")
        } else {
            let source = string(field(row, "source")).expect("projected source");
            let digest = string(field(row, "_routerRequestSha256")).unwrap_or("unknown");
            let result = format!("{source}:{id}:{digest}");
            if let Value::Object(fields) = row {
                fields.retain(|(key, _)| key != "_routerRequestSha256");
            }
            result
        };
        row.set("traceKey", Value::string(key.clone()));
        keys.push(Value::string(key));
    }
    Array(keys)
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn reconcile(evidence: &Value, sampled: f64, active: &[Value], incomplete: bool) -> Value {
    let mut current = current_run_evidence(evidence, sampled);
    let mismatch = field(&current, "complete") == &Bool(true)
        && field(&current, "count") != &Value::integer(active.len() as i128);
    let unknown = active
        .iter()
        .any(|r| string(field(r, "activity")) == Some("unknown"));
    if incomplete || mismatch || unknown {
        let reason = if !active.is_empty() {
            "Current run records incomplete or liveness unverified"
        } else if incomplete {
            "Current run records incomplete or unreadable"
        } else {
            "Current inventory and sampled run records disagree"
        };
        current.set("complete", Bool(false));
        for key in ["count", "running", "queued"] {
            current.set(key, Null);
        }
        current.set("reason", Value::string(reason));
    }
    current
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
pub fn collect_activity(
    home: &Path,
    now: Option<f64>,
    current_evidence: &Value,
    observation: &Value,
) -> Value {
    collect_activity_with_clock(home, now, current_evidence, observation, SystemTime::now)
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
pub fn collect_activity_with_clock(
    home: &Path,
    now: Option<f64>,
    current_evidence: &Value,
    observation: &Value,
    clock: impl FnOnce() -> SystemTime,
) -> Value {
    let sampled = now.unwrap_or_else(|| {
        let nanos = match clock().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => elapsed.as_nanos() as f64,
            Err(before) => -(before.duration().as_nanos() as f64),
        };
        nanos / 1_000_000_000.0
    });
    collect_activity_with_observation(home, sampled, current_evidence, || observation)
}

// activity.py: def collect_activity(now=None, *, current_evidence=None)
pub(crate) fn collect_activity_with_observation<T: std::borrow::Borrow<Value>>(
    home: &Path,
    sampled: f64,
    current_evidence: &Value,
    observation: impl FnOnce() -> T,
) -> Value {
    let state = home.join(".local/state");
    let root = state.join("codemode-router");
    let receipts = state.join("inference-monitor/receipts");
    let mut receipt_paths = receipt_files(&receipts);
    let mut archive_paths = archive_files(&root);
    let (mut runs, receipt_source, archive_source) =
        history(sampled, &receipts, &mut receipt_paths, &mut archive_paths);
    let (mut active, problem, listing) = active_rows_with_observation(&root, observation, sampled)
        .unwrap_or_else(|_| (Vec::new(), true, "ok"));
    let ids: HashSet<_> = active
        .iter()
        .filter_map(|r| string(field(r, "attemptId")))
        .collect();
    runs.retain(|r| string(field(r, "attemptId")).is_none_or(|id| !ids.contains(id)));
    let mut dropped = active.split_off(MAX_RUNS.min(active.len()));
    let incomplete = !dropped.is_empty() || listing == "truncated";
    let source = active_source(&active, problem, listing, !dropped.is_empty(), sampled);
    let (mut history, omitted) =
        bounded_history(runs, (MAX_RUNS - active.len()) as isize).expect("projected sources");
    dropped.extend(omitted);
    let current_keys = trace_keys(&mut active);
    let history_keys = trace_keys(&mut history);
    let bound = history_bound(
        &[&receipt_paths, &archive_paths],
        &dropped,
        sampled,
        incomplete,
    );
    let current = reconcile(current_evidence, sampled, &active, problem || incomplete);
    let complete = [&current, &receipt_source, &archive_source]
        .iter()
        .all(|src| field(src, "complete") == &Bool(true))
        && field(&bound, "truncated") == &Bool(false)
        && history.iter().all(|r| finite(field(r, "ageSeconds")));
    active.extend(history);
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runs", Array(active)),
        ("currentKeys", current_keys),
        ("historyKeys", history_keys),
        ("currentEvidence", current),
        ("maxAgeSeconds", Float(RUN_EVIDENCE_MAX_AGE)),
        ("historyBound", bound),
        ("sampledAt", Float(sampled)),
        ("complete", Bool(complete)),
        (
            "sources",
            Array(vec![source, receipt_source, archive_source]),
        ),
    ])
}
