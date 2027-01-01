use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::json::Value;
use crate::py_int::PyInt;
use crate::telemetry::{router_work_argv, valid_active_route};
use crate::telemetry_live::{
    process_table_for, real_root, router_openers, safe_file, CommandOutcome, CommandSpec,
};
use crate::telemetry_records::TelemetryError;
use crate::telemetry_router_locks::{any_run_lock_live, probe_lock};

const ROUTER_START_WINDOW: f64 = 660.0;
const ROUTER_ATTRIBUTED: usize = 8;
const MAX_AGE: f64 = 300.0;
const MAX_STATE: usize = 3 * 1024 * 1024;

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn path_text(path: &Path) -> Option<String> {
    path.to_str().map(str::to_string)
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn pid_value(pid: &PyInt) -> Value {
    Value::Integer(pid.lexeme().to_string())
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Float(number) => Some(*number),
        Value::Bool(true) => Some(1.0),
        Value::Bool(false) => Some(0.0),
        Value::Integer(lexeme) => lexeme.parse::<f64>().ok(),
        _ => None,
    }
}

#[allow(clippy::float_cmp)]
// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn same_note_pid(pid: &PyInt, note: &Value) -> bool {
    match note {
        Value::Integer(lexeme) => *lexeme == pid.lexeme(),
        Value::Bool(true) => pid.lexeme() == "1",
        Value::Bool(false) => pid.lexeme() == "0",
        Value::Float(number) => pid
            .lexeme()
            .parse::<f64>()
            .ok()
            .is_some_and(|value| value == *number),
        _ => false,
    }
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
pub fn router_owner_process<R>(
    runner: &mut R,
    root: &Path,
    router_script: &str,
    reader_blocked: bool,
    started: Option<f64>,
) -> Result<Option<(PyInt, f64)>, TelemetryError>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let unavailable = TelemetryError("OSERROR");
    if reader_blocked {
        return Err(unavailable);
    }
    let resolved = real_root(root)?;
    let lock_path = path_text(&resolved.join("owner.lock")).ok_or(unavailable)?;
    let lock_prefix = format!(
        "{}/",
        path_text(&resolved.join("locks")).ok_or(unavailable)?
    );
    let openers = router_openers(runner, root)?.ok_or(unavailable)?;
    let mut run_lock_openers = BTreeSet::new();
    for opener in &openers {
        if opener.name.starts_with(&lock_prefix) {
            run_lock_openers.insert(opener.pid.clone());
        }
    }
    let mut candidates = BTreeSet::new();
    for opener in &openers {
        if opener.name == lock_path
            && opener.access == "u"
            && !run_lock_openers.contains(&opener.pid)
        {
            candidates.insert(opener.pid.clone());
        }
    }
    if candidates.len() > 16 {
        return Err(unavailable);
    }
    let candidates: Vec<PyInt> = candidates.into_iter().collect();
    let table = process_table_for(runner, &candidates, router_script)?;
    let mut matches = Vec::new();
    for pid in &candidates {
        let Some(info) = table.get(pid) else {
            continue;
        };
        let in_window = match started {
            None => true,
            Some(started) => {
                let delta = started - info.started;
                (0.0..=ROUTER_START_WINDOW).contains(&delta)
            }
        };
        if router_work_argv(&info.arguments, router_script) && in_window {
            matches.push((pid.clone(), info.started));
        }
    }
    Ok(if matches.len() == 1 {
        matches.pop()
    } else {
        None
    })
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
pub fn run_owners<R>(
    runner: &mut R,
    root: &Path,
    router_script: &str,
    reader_blocked: bool,
    rows: &mut [Value],
) where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let mut live = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(flag) = row.get("live") else {
            return;
        };
        if !flag.truthy() {
            continue;
        }
        let Some(layout) = row.get("layout") else {
            return;
        };
        if layout.as_str() == Some("legacy") {
            continue;
        }
        let Some(run_id) = row.get("runId") else {
            return;
        };
        if !run_id.truthy() {
            continue;
        }
        if live.len() < ROUTER_ATTRIBUTED {
            live.push(index);
        }
    }
    if live.is_empty() || reader_blocked {
        return;
    }
    let openers = match router_openers(runner, root) {
        Ok(Some(openers)) if !openers.is_empty() => openers,
        _ => return,
    };
    let mut by_path: BTreeMap<String, BTreeSet<PyInt>> = BTreeMap::new();
    for opener in openers {
        by_path.entry(opener.name).or_default().insert(opener.pid);
    }
    let Ok(resolved) = real_root(root) else {
        return;
    };
    let lock_dir = resolved.join("locks");
    let mut wanted = Vec::new();
    let mut flat = Vec::new();
    for index in &live {
        let Some(run_id) = rows[*index].get("runId").and_then(Value::as_str) else {
            return;
        };
        let Some(key) = path_text(&lock_dir.join(format!("{run_id}.lock"))) else {
            return;
        };
        let pids = by_path.get(&key).cloned().unwrap_or_default();
        flat.extend(pids.iter().cloned());
        wanted.push(pids);
    }
    let Ok(table) = process_table_for(runner, &flat, router_script) else {
        return;
    };
    for (index, pids) in live.iter().zip(wanted.iter()) {
        let row = &rows[*index];
        let note_pid = row
            .get("_notePid")
            .filter(|value| !matches!(value, Value::Null))
            .cloned();
        let Some(started_unix) = row.get("startedUnix").cloned() else {
            return;
        };
        let reference = if !matches!(started_unix, Value::Null) {
            match as_f64(&started_unix) {
                Some(number) => Some(number),
                None => return,
            }
        } else {
            let Some(note) = row.get("note") else {
                return;
            };
            if note.truthy() {
                let Some(since) = note.get("sinceUnix") else {
                    return;
                };
                match as_f64(since) {
                    Some(number) => Some(number),
                    None => return,
                }
            } else {
                None
            }
        };
        let mut matches = Vec::new();
        for pid in pids {
            let Some(info) = table.get(pid) else {
                continue;
            };
            let note_ok = note_pid
                .as_ref()
                .is_none_or(|note| same_note_pid(pid, note));
            let window_ok = reference.is_none_or(|reference| {
                let delta = reference - info.started + 1.0;
                (0.0..=ROUTER_START_WINDOW + 1.0).contains(&delta)
            });
            if router_work_argv(&info.arguments, router_script) && note_ok && window_ok {
                matches.push(pid.clone());
            }
        }
        let pid = if matches.len() == 1 {
            pid_value(&matches[0])
        } else {
            Value::Null
        };
        rows[*index].set("pid", pid);
    }
}

#[allow(clippy::too_many_arguments, clippy::float_cmp)]
// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
pub fn legacy_liveness<R>(
    runner: &mut R,
    row: &mut Value,
    root: &Path,
    router_script: &str,
    uid: u32,
    active_path: &Path,
    reader_blocked: bool,
    monitor_holds: bool,
    install: &Value,
    now: f64,
) -> (&'static str, String)
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let Some(active) = row.get("_record").cloned() else {
        return (
            "invalid",
            "Router active record is not a valid bound route".to_string(),
        );
    };
    let validated = if matches!(active, Value::Object(_)) {
        valid_active_route(&active, false)
    } else {
        None
    };
    let Some((_run_id, started, recorded)) = validated else {
        return (
            "invalid",
            "Router active record is not a valid bound route".to_string(),
        );
    };
    if !(0.0 <= started && started <= recorded && recorded <= now + 1.0) {
        return (
            "unfinished",
            "Router route record is stale or has invalid timing; live work unverified".to_string(),
        );
    }
    let quiet = now - recorded;
    let stale = quiet > MAX_AGE;
    let record = if stale {
        format!("Router route record is stale (last checkpoint {quiet:.0}s ago)")
    } else {
        "Fresh route record exists".to_string()
    };
    if active.get("stage").and_then(Value::as_str) == Some("incomplete") {
        let head = if stale {
            "Router route record is stale; it"
        } else {
            "Router"
        };
        return (
            "unfinished",
            format!(
                "{head} recorded an incomplete checkpoint; recovery is unresolved and live work is unverified"
            ),
        );
    }
    let state_ok = install
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|state| matches!(state, "absent" | "installed" | "rolled-back"));
    let in_progress = install.get("inProgress").is_some_and(Value::truthy);
    if !state_ok || in_progress || monitor_holds {
        return (
            "unfinished",
            format!(
                "{record}, but the router owner lock may be held by an install transition, by this monitor, or the install fence is missing or invalid; live work unverified"
            ),
        );
    }
    if probe_lock(&root.join("owner.lock"), uid, None, 1) != "held" {
        return (
            "unfinished",
            format!("{record}; no process holds the router owner lock; live work unverified"),
        );
    }
    if any_run_lock_live(&root.join("locks"), uid) {
        return (
            "unfinished",
            format!(
                "{record}, but a per-run router lock is held; the owner lock holder is not the legacy route"
            ),
        );
    }
    let unavailable = || {
        (
            "unverified",
            format!("{record}; router owner lookup unavailable"),
        )
    };
    let mut lookup =
        || router_owner_process(runner, root, router_script, reader_blocked, Some(started));
    let owner = match lookup() {
        Err(_) => return unavailable(),
        Ok(None) => {
            return (
                "unfinished",
                format!("{record}; matching live owner process unverified"),
            )
        }
        Ok(Some(owner)) => owner,
    };
    let delta = started - owner.1;
    if !(0.0..=ROUTER_START_WINDOW).contains(&delta) {
        return (
            "unfinished",
            format!("{record}; matching live owner process unverified"),
        );
    }
    match safe_file(active_path, MAX_STATE, uid) {
        Ok(current) if crate::fleet_state::equal(&current, &active) => {}
        _ => {
            return (
                "unknown",
                "Router route changed during observation".to_string(),
            );
        }
    }
    let Ok(confirmed) = lookup() else {
        return unavailable();
    };
    if confirmed.as_ref() != Some(&owner) {
        return (
            "unknown",
            "Router owner process changed during observation".to_string(),
        );
    }
    if probe_lock(&root.join("owner.lock"), uid, None, 1) != "held" {
        return (
            "unknown",
            "Router owner lock was released during observation".to_string(),
        );
    }
    row.set("pid", pid_value(&owner.0));
    row.set("stalled", Value::Bool(stale));
    if stale {
        return (
            "processing",
            format!(
                "Bound router record and matching live work process holding the owner lock, but no checkpoint for {quiet:.0}s; the route may be stalled; client and chat binding unavailable"
            ),
        );
    }
    (
        "processing",
        "Fresh bound router record and matching live work process holding the owner lock; client and chat binding unavailable".to_string(),
    )
}
