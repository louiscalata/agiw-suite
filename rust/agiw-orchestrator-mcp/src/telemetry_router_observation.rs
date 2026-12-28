use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::json::Value;
use crate::telemetry_live::{
    observe_retry, private_dir, router_listing, router_note, safe_file, CommandOutcome,
    CommandSpec, RouterRecordCache,
};
use crate::telemetry_records::TelemetryError;
use crate::telemetry_router_install::{router_install_state, router_policy};
use crate::telemetry_router_listed::{router_listed_record, LastRouterObservation};
use crate::telemetry_router_locks::probe_bound_lock as probe_lock;
use crate::telemetry_router_owners::{legacy_liveness, run_owners};
use crate::telemetry_router_projection::{
    apply_note, router_lanes, router_queued, ProjectionError, ROUTER_PROJECTED,
};
use crate::telemetry_router_rows::{per_run_row, router_row};

const ROUTER_LISTED: usize = 64;
const ROUTER_FULL_READS: usize = 4;
const ROUTER_ATTRIBUTED: usize = 8;
const MAX_STATE: usize = 3 * 1024 * 1024;

pub struct ObservationError(pub &'static str);

pub struct ObservationContext<'a, R, S: ?Sized = str> {
    pub runner: &'a mut R,
    pub root: &'a Path,
    pub router_script: &'a S,
    pub uid: u32,
    pub active_path: &'a Path,
    pub reader_blocked: bool,
    pub monitor_holds: bool,
    pub cache: &'a mut RouterRecordCache,
    pub sleeper: &'a mut dyn FnMut(f64),
    pub last: &'a LastRouterObservation,
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn field<'a>(row: &'a Value, key: &str) -> Result<&'a Value, ObservationError> {
    row.get(key).ok_or(ObservationError("KeyError"))
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn set_field(row: &mut Value, key: &str, value: Value) -> Result<(), ObservationError> {
    if !matches!(row, Value::Object(_)) {
        return Err(ObservationError("TypeError"));
    }
    row.set(key, value);
    Ok(())
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn is_str(value: &Value, text: &str) -> bool {
    value.as_str() == Some(text)
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn as_f64(value: &Value) -> Result<f64, ObservationError> {
    match value {
        Value::Float(number) => Ok(*number),
        Value::Integer(text) => text
            .parse::<f64>()
            .map_err(|_| ObservationError("TypeError")),
        Value::Bool(bit) => Ok(if *bit { 1.0 } else { 0.0 }),
        _ => Err(ObservationError("TypeError")),
    }
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn mtime_ns(meta: &std::fs::Metadata) -> i128 {
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn mtime_secs(meta: &std::fs::Metadata) -> f64 {
    meta.mtime() as f64 + 1e-9 * (meta.mtime_nsec() as f64)
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn run_id_fullmatch(text: &str) -> bool {
    let bytes = text.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || rest.len() > 79 {
        return false;
    }
    rest.iter()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b':' | b'-'))
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn bound_ino(bound: &Value) -> Result<Option<u128>, ObservationError> {
    if !bound.truthy() {
        return Ok(None);
    }
    if !matches!(bound, Value::Object(_)) {
        return Err(ObservationError("TypeError"));
    }
    let ino = field(bound, "ino")?;
    match ino {
        Value::Integer(text) => Ok(Some(text.parse::<u128>().unwrap_or(u128::MAX))),
        Value::Bool(bit) => Ok(Some(u128::from(*bit))),
        Value::Float(number) => {
            if number.is_finite()
                && *number >= 0.0
                && *number <= u64::MAX as f64
                && number.fract() == 0.0
            {
                Ok(Some(*number as u128))
            } else {
                Ok(Some(0))
            }
        }
        Value::Null => Ok(Some(0)),
        _ => Err(ObservationError("TypeError")),
    }
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn project(err: ProjectionError) -> ObservationError {
    ObservationError(err.code)
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn project_telemetry(err: TelemetryError) -> ObservationError {
    ObservationError(err.0)
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn sort_key(row: &Value) -> Result<f64, ObservationError> {
    let started = field(row, "startedUnix")?;
    if !matches!(started, Value::Null) {
        return as_f64(started);
    }
    match row.get("_mtime") {
        Some(mtime) if mtime.truthy() => as_f64(mtime),
        _ => Ok(0.0),
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn fallback_router(root: &Path) -> Value {
    let root_text = crate::python_str::fsdecode(root.as_os_str());
    let lanes = router_lanes(&[]).unwrap_or_else(|_| Value::object(Vec::new()));
    Value::object(vec![
        ("root", Value::String(root_text)),
        (
            "install",
            Value::object(vec![
                ("state", Value::string("invalid")),
                ("generation", Value::Null),
                ("barrier", Value::Bool(false)),
                ("inProgress", Value::Bool(false)),
                ("ownerLockBound", Value::Null),
            ]),
        ),
        ("admission", Value::Null),
        ("rows", Value::Array(Vec::new())),
        ("primary", Value::Null),
        ("truncated", Value::Bool(false)),
        ("error", Value::string("Router run observation failed")),
        ("legacyPresent", Value::Bool(false)),
        ("layout", Value::string("absent")),
        ("lanes", lanes),
        ("collisions", Value::Array(Vec::new())),
    ])
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
pub fn router_observation<R, S: AsRef<Path> + ?Sized>(
    context: &mut ObservationContext<'_, R, S>,
    now: f64,
) -> Result<Value, ObservationError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let root = context.root;
    let uid = context.uid;
    let root_text = crate::python_str::fsdecode(root.as_os_str());
    let install = router_install_state(root, context.router_script.as_ref(), uid);
    let script = context.router_script.as_ref().to_str().unwrap_or("\0");
    let mut observation = Value::object(vec![
        ("root", Value::String(root_text)),
        ("observedAt", Value::Float(now)),
        ("install", install.clone()),
        ("admission", Value::Null),
        ("rows", Value::Array(Vec::new())),
        ("primary", Value::Null),
        ("truncated", Value::Bool(false)),
        ("error", Value::Null),
        ("legacyPresent", Value::Bool(false)),
        ("layout", Value::string("absent")),
        ("collisions", Value::Array(Vec::new())),
    ]);
    let (active_ids, active_cut, active_dir) =
        router_listing(&root.join("active"), ".json", uid).map_err(project_telemetry)?;
    let (note_ids, note_cut, note_dir) =
        router_listing(&root.join("notes"), ".json", uid).map_err(project_telemetry)?;
    let locks_dir = private_dir(&root.join("locks"), uid).map_err(project_telemetry)?;
    if active_dir == "unsafe" || note_dir == "unsafe" || locks_dir == "unsafe" {
        set_field(
            &mut observation,
            "error",
            Value::string("Router run directories are unsafe or unreadable"),
        )?;
    }
    let truncated = active_cut
        || note_cut
        || active_ids.len() > ROUTER_LISTED
        || note_ids.len() > ROUTER_LISTED;
    set_field(&mut observation, "truncated", Value::Bool(truncated))?;

    let mut listed: Vec<(i128, String)> = Vec::new();
    for run_id in &active_ids {
        let path = root.join("active").join(format!("{run_id}.json"));
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => listed.push((mtime_ns(&meta), run_id.clone())),
            Err(_) => listed.push((0, run_id.clone())),
        }
    }
    listed.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    listed.truncate(ROUTER_LISTED);

    let mut reads = 0usize;
    let mut extra = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    let mut cached: HashSet<String> = HashSet::new();
    let mut rows: Vec<Value> = Vec::new();
    for (_order, run_id) in &listed {
        let path = root.join("active").join(format!("{run_id}.json"));
        let archive = root.join("archive").join(format!("{run_id}.json"));
        let budget = reads < ROUTER_FULL_READS;
        if budget {
            reads += 1;
        }
        let (mut status, mut record, mut info) = router_listed_record(
            &path,
            &archive,
            budget,
            MAX_STATE,
            uid,
            context.cache,
            context.sleeper,
        );
        if status == "finished" {
            continue;
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(ObservationError("UnicodeEncodeError"))?
            .to_owned();
        if budget {
            cached.insert(file_name.clone());
        }
        let mut row =
            per_run_row(run_id, record.as_ref(), status != "unreadable").map_err(project)?;
        set_field(&mut row, "read", Value::Bool(status != "unread"))?;
        let lock_bound = field(&row, "runLock")?;
        let lock = if locks_dir == "unsafe" {
            "unsafe"
        } else {
            probe_lock(
                &root.join("locks").join(format!("{run_id}.lock")),
                uid,
                bound_ino(lock_bound)?,
                1,
            )
        };
        set_field(&mut row, "lock", Value::string(lock))?;
        if is_str(field(&row, "lock")?, "held") && status == "unread" && extra < ROUTER_ATTRIBUTED {
            extra += 1;
            let reread = router_listed_record(
                &path,
                &archive,
                true,
                MAX_STATE,
                uid,
                context.cache,
                context.sleeper,
            );
            status = reread.0;
            record = reread.1;
            info = reread.2;
            if status == "finished" {
                continue;
            }
            cached.insert(file_name);
            row = per_run_row(run_id, record.as_ref(), status == "ok").map_err(project)?;
            let lock_bound = field(&row, "runLock")?;
            let lock = if locks_dir == "unsafe" {
                "unsafe"
            } else {
                probe_lock(
                    &root.join("locks").join(format!("{run_id}.lock")),
                    uid,
                    bound_ino(lock_bound)?,
                    1,
                )
            };
            set_field(&mut row, "lock", Value::string(lock))?;
        }
        let held = is_str(field(&row, "lock")?, "held");
        set_field(&mut row, "lockHeld", Value::Bool(held))?;
        let valid = field(&row, "valid")?.truthy();
        let run_lock_present = !matches!(field(&row, "runLock")?, Value::Null);
        let lock_bound_flag = held && valid && run_lock_present;
        set_field(&mut row, "lockBound", Value::Bool(lock_bound_flag))?;
        let live = lock_bound_flag && !is_str(field(&row, "stage")?, "incomplete");
        set_field(&mut row, "live", Value::Bool(live))?;
        if !field(&row, "live")?.truthy()
            && (status == "ok" || status == "unread")
            && std::fs::symlink_metadata(&path).is_err()
        {
            if std::fs::symlink_metadata(&archive).is_ok() {
                continue;
            }
            let lock_value = field(&row, "lock")?.clone();
            let held_now = is_str(&lock_value, "held");
            row = per_run_row(run_id, None, false).map_err(project)?;
            set_field(&mut row, "lock", lock_value)?;
            set_field(&mut row, "lockHeld", Value::Bool(held_now))?;
        }
        set_field(
            &mut row,
            "archived",
            Value::Bool(std::fs::symlink_metadata(&archive).is_ok()),
        )?;
        let mtime = info.as_ref().map(mtime_secs).unwrap_or(0.0);
        set_field(&mut row, "_mtime", Value::Float(mtime))?;
        rows.push(row);
        seen.insert(run_id.clone());
    }
    context.cache.retain_keys(&cached);

    let mut reader = |path: &Path, limit: usize| safe_file(path, limit, uid);
    let mut sleep_for = |delay: Duration| {
        (context.sleeper)(delay.as_secs_f64());
    };
    let (status, legacy) =
        observe_retry(context.active_path, MAX_STATE, &mut reader, &mut sleep_for);
    if status != "absent" {
        set_field(&mut observation, "legacyPresent", Value::Bool(true))?;
        let mut row =
            router_row(None, "legacy", legacy.as_ref(), status == "ok", false).map_err(project)?;
        if status == "ok" {
            let legacy_value = legacy.as_ref().ok_or(ObservationError("TypeError"))?;
            if !matches!(legacy_value, Value::Object(_)) {
                return Err(ObservationError("TypeError"));
            }
            let run_id = match legacy_value.get("runId") {
                Some(Value::String(text)) => text
                    .as_str()
                    .filter(|item| run_id_fullmatch(item))
                    .map(str::to_owned),
                _ => None,
            };
            set_field(
                &mut row,
                "runId",
                run_id.map(Value::string).unwrap_or(Value::Null),
            )?;
        }
        let mtime = match std::fs::symlink_metadata(context.active_path) {
            Ok(meta) => mtime_secs(&meta),
            Err(_) => 0.0,
        };
        set_field(&mut row, "_mtime", Value::Float(mtime))?;
        if field(&row, "runId")?.truthy() {
            let run_id = field(&row, "runId")?
                .as_str()
                .ok_or(ObservationError("TypeError"))?
                .to_owned();
            let archive = root.join("archive").join(format!("{run_id}.json"));
            set_field(
                &mut row,
                "archived",
                Value::Bool(std::fs::symlink_metadata(&archive).is_ok()),
            )?;
            seen.insert(run_id);
        }
        rows.push(row);
    }

    for run_id in note_ids.iter().take(ROUTER_LISTED) {
        if seen.contains(run_id) {
            continue;
        }
        let lock = if locks_dir == "unsafe" {
            "unsafe"
        } else {
            probe_lock(
                &root.join("locks").join(format!("{run_id}.lock")),
                uid,
                None,
                1,
            )
        };
        if lock != "held" {
            continue;
        }
        let mut row = router_row(Some(run_id), "note", None, true, true).map_err(project)?;
        set_field(&mut row, "lock", Value::string(lock))?;
        set_field(&mut row, "lockHeld", Value::Bool(true))?;
        set_field(&mut row, "live", Value::Bool(true))?;
        set_field(&mut row, "_mtime", Value::Float(0.0))?;
        rows.push(row);
    }

    for row in &mut rows {
        if is_str(field(row, "layout")?, "legacy") {
            continue;
        }
        let mut note = if field(row, "live")?.truthy() {
            let run_id = field(row, "runId")?
                .as_str()
                .ok_or(ObservationError("TypeError"))?;
            router_note(root, run_id, uid)
        } else {
            None
        };
        if note.is_some() && is_str(field(row, "layout")?, "per-run") {
            let note_sha = field(
                note.as_ref().ok_or(ObservationError("TypeError"))?,
                "inputSha256",
            )?;
            let row_sha = field(row, "inputSha256")?;
            if note_sha != row_sha {
                note = None;
            }
        }
        match note.as_ref() {
            Some(value) => apply_note(row, value).map_err(project)?,
            None => apply_note(row, &Value::Null).map_err(project)?,
        }
        let note_pid = match note.as_ref() {
            Some(value) => field(value, "pid")?.clone(),
            None => Value::Null,
        };
        set_field(row, "_notePid", note_pid)?;
        if field(row, "live")?.truthy() {
            let state = if let Some(value) = note.as_ref() {
                field(value, "phase")?.clone()
            } else if is_str(field(row, "layout")?, "per-run") {
                Value::string("running")
            } else {
                Value::string("admitting")
            };
            set_field(row, "state", state)?;
        } else if matches!(
            field(row, "lock")?.as_str(),
            Some("missing" | "replaced" | "unsafe" | "unknown")
        ) {
            set_field(row, "state", Value::string("unverified"))?;
        } else if !field(row, "readable")?.truthy() {
            set_field(row, "state", Value::string("unreadable"))?;
        } else if field(row, "lockHeld")?.truthy() && !field(row, "lockBound")?.truthy() {
            set_field(row, "state", Value::string("unverified"))?;
        } else if field(row, "archived")?.truthy() {
            set_field(row, "state", Value::string("archived-uncleared"))?;
        } else {
            set_field(row, "state", Value::string("unresolved"))?;
        }
        if is_str(field(row, "layout")?, "note") && note.as_ref().is_some_and(Value::truthy) {
            let since = field(
                note.as_ref().ok_or(ObservationError("TypeError"))?,
                "sinceUnix",
            )?
            .clone();
            set_field(row, "_mtime", since)?;
        }
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut lookup = |request: &CommandSpec| {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return CommandOutcome::TimedOut;
        }
        let mut bounded = request.clone();
        bounded.timeout = bounded.timeout.min(remaining);
        (context.runner)(&bounded)
    };
    for row in &mut rows {
        if !is_str(field(row, "layout")?, "legacy") {
            continue;
        }
        if !field(row, "readable")?.truthy() || matches!(field(row, "runId")?, Value::Null) {
            set_field(row, "state", Value::string("unreadable"))?;
            set_field(
                row,
                "evidence",
                Value::string("Router active record invalid or unreadable"),
            )?;
            continue;
        }
        let (verdict, evidence) = legacy_liveness(
            &mut lookup,
            row,
            root,
            script,
            uid,
            context.active_path,
            context.reader_blocked,
            context.monitor_holds,
            &install,
            now,
        );
        set_field(row, "evidence", Value::string(evidence))?;
        set_field(row, "_verdict", Value::string(verdict))?;
        let live = verdict == "processing";
        set_field(row, "live", Value::Bool(live))?;
        let state = if live {
            "running"
        } else if verdict == "invalid" {
            "unreadable"
        } else if verdict == "unverified" {
            "unverified"
        } else if verdict == "unknown" {
            "changing"
        } else if field(row, "archived")?.truthy() {
            "archived-uncleared"
        } else {
            "unresolved"
        };
        set_field(row, "state", Value::string(state))?;
    }

    let mut per_run: Vec<(String, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if is_str(field(row, "layout")?, "per-run") {
            if let Some(run_id) = field(row, "runId")?.as_str() {
                if let Some(slot) = per_run.iter_mut().find(|(key, _)| key == run_id) {
                    slot.1 = index;
                } else {
                    per_run.push((run_id.to_owned(), index));
                }
            }
        }
    }
    let mut collisions: Vec<Value> = Vec::new();
    let mut remove_at: Vec<usize> = Vec::new();
    let legacy_indexes: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.get("layout").and_then(Value::as_str) == Some("legacy"))
        .map(|(index, _)| index)
        .collect();
    for index in legacy_indexes {
        let run_id = field(&rows[index], "runId")?.as_str().map(str::to_owned);
        let Some(run_id) = run_id else {
            continue;
        };
        let Some((_, twin)) = per_run.iter().find(|(key, _)| key == &run_id) else {
            continue;
        };
        let twin = *twin;
        let hide = !field(&rows[index], "live")?.truthy()
            && !matches!(
                field(&rows[index], "state")?.as_str(),
                Some("unverified" | "changing")
            )
            && field(&rows[twin], "valid")?.truthy()
            && field(&rows[index], "inputSha256")? == field(&rows[twin], "inputSha256")?;
        if hide {
            remove_at.push(index);
        } else {
            set_field(&mut rows[index], "collision", Value::Bool(true))?;
            set_field(&mut rows[twin], "collision", Value::Bool(true))?;
            collisions.push(Value::string(run_id));
        }
    }
    for index in remove_at.into_iter().rev() {
        if index < rows.len() {
            rows.remove(index);
        }
    }

    run_owners(&mut lookup, root, script, context.reader_blocked, &mut rows);

    let mut keys = Vec::with_capacity(rows.len());
    for row in &rows {
        let key = sort_key(row)?;
        if key.is_nan() {
            return Err(ObservationError("TypeError"));
        }
        keys.push(key);
    }
    let mut paired: Vec<(f64, Value)> = keys.into_iter().zip(rows).collect();
    let uncertain_collision = |row: &Value| {
        row.get("collision").is_some_and(Value::truthy)
            && row.get("_verdict").and_then(Value::as_str) == Some("unverified")
    };
    paired.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| uncertain_collision(&right.1).cmp(&uncertain_collision(&left.1)))
    });
    let rows: Vec<Value> = paired.into_iter().map(|(_, row)| row).collect();

    let legacy_count = rows
        .iter()
        .filter(|row| row.get("layout").and_then(Value::as_str) == Some("legacy"))
        .count();
    let layout = if legacy_count > 0 && rows.len() > legacy_count {
        "mixed"
    } else if legacy_count > 0 {
        "legacy"
    } else if !rows.is_empty() {
        "per-run"
    } else {
        "absent"
    };
    let mut live: Vec<Value> = Vec::new();
    for row in &rows {
        if field(row, "live")?.truthy() {
            live.push(row.clone());
        }
    }
    let mut running: Vec<Value> = Vec::new();
    for row in &live {
        if !router_queued(row).map_err(project)? {
            running.push(row.clone());
        }
    }
    let with_id: Vec<Value> = rows
        .iter()
        .filter(|row| !matches!(row.get("runId"), Some(Value::Null) | None))
        .cloned()
        .collect();
    let primary = running
        .first()
        .or_else(|| live.first())
        .or_else(|| with_id.first())
        .or_else(|| rows.first())
        .cloned()
        .unwrap_or(Value::Null);

    let holds = context.monitor_holds;
    let mut admission = router_policy(root, &install, uid, &|| holds);
    if is_str(field(&admission, "policy")?, "single") {
        let mut holders: Vec<Value> = Vec::new();
        for row in &live {
            if is_str(field(row, "layout")?, "legacy") {
                continue;
            }
            let note = field(row, "note")?;
            let shared = matches!(note, Value::Null) || is_str(field(note, "admission")?, "shared");
            if shared {
                holders.push(field(row, "runId")?.clone());
            }
        }
        holders.truncate(ROUTER_PROJECTED);
        set_field(&mut admission, "sharedHolders", Value::Array(holders))?;
    }
    let caller_override = if is_str(field(&admission, "policy")?, "multi") {
        Value::string("not-observable")
    } else {
        Value::Null
    };
    set_field(&mut admission, "callerOverride", caller_override)?;
    let lanes = router_lanes(&rows).map_err(project)?;
    collisions.truncate(ROUTER_PROJECTED);
    set_field(&mut observation, "rows", Value::Array(rows))?;
    set_field(&mut observation, "collisions", Value::Array(collisions))?;
    set_field(&mut observation, "layout", Value::string(layout))?;
    set_field(&mut observation, "primary", primary)?;
    set_field(&mut observation, "admission", admission)?;
    set_field(&mut observation, "lanes", lanes)?;
    Ok(observation)
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
pub fn observe_router<R, S: AsRef<Path> + ?Sized>(
    context: &mut ObservationContext<'_, R, S>,
    now: f64,
) -> Value
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let router = match router_observation(context, now) {
        Ok(value) => value,
        Err(_) => fallback_router(context.root),
    };
    context.last.store(now, router.clone());
    router
}
