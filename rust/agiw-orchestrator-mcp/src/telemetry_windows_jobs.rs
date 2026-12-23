use crate::eci_fast_check::values::s;
use crate::inference_stats::{required, type_name, StatsError};
use crate::json::Value::{self, Array, Bool, Float, Integer, Null, Object};
use crate::mem_guard_common::number;
use crate::telemetry_records::TelemetryError;
use crate::telemetry_windows_evidence::{
    fold_windows_journal, windows_job_evidence, windows_jobs_report, Classified,
};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const WINDOWS_JOBS_MAX: usize = 256 * 1024;
const WINDOWS_JOBS_RECENT_SECONDS: f64 = 1800.0;
type Outcome<T> = Result<T, StatsError>;

// telemetry.py: def _pid_alive(pid)
pub fn pid_alive(pid: Option<i32>) -> bool {
    let Some(pid) = pid else {
        return true;
    };
    match agiw_posix_sys::kill(pid, 0) {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(3) => false,
        Err(_) => true,
    }
}

// telemetry.py: class _JournalTail
pub struct JournalTail {
    pub raw: Vec<u8>,
    pub complete: bool,
}

// telemetry.py: def _read_windows_journal()
pub fn read_windows_journal(path: &Path, uid: u32) -> Result<Option<JournalTail>, TelemetryError> {
    let before = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(TelemetryError("OSERROR")),
    };
    if !before.is_file() {
        return Err(TelemetryError("VALUEERROR"));
    }
    let mut file = std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(|_| TelemetryError("OSERROR"))?;
    let result = journal_tail(&mut file, &before, uid);
    crate::mem_guard_common::close_file(file).map_err(|_| TelemetryError("OSERROR"))?;
    result
}

// telemetry.py: def _read_windows_journal()
fn journal_tail(
    file: &mut std::fs::File,
    before: &std::fs::Metadata,
    uid: u32,
) -> Result<Option<JournalTail>, TelemetryError> {
    let info = file.metadata().map_err(|_| TelemetryError("OSERROR"))?;
    if !info.is_file()
        || info.uid() != uid
        || info.mode() & 0o077 != 0
        || info.nlink() != 1
        || (info.dev(), info.ino()) != (before.dev(), before.ino())
    {
        return Err(TelemetryError("VALUEERROR"));
    }
    let start = info.len().saturating_sub(WINDOWS_JOBS_MAX as u64);
    // A mid-file window also reads the byte before it, which says whether it starts on a record.
    file.seek(SeekFrom::Start(start.saturating_sub(1)))
        .map_err(|_| TelemetryError("OSERROR"))?;
    let mut raw = Vec::new();
    file.by_ref()
        .take(WINDOWS_JOBS_MAX as u64 + u64::from(start != 0))
        .read_to_end(&mut raw)
        .map_err(|_| TelemetryError("OSERROR"))?;
    let after = file.metadata().map_err(|_| TelemetryError("OSERROR"))?;
    let changed = (info.len(), info.mtime(), info.mtime_nsec())
        != (after.len(), after.mtime(), after.mtime_nsec());
    if start != 0 || changed {
        if start != 0 {
            match raw.iter().position(|byte| *byte == b'\n') {
                Some(index) => raw = raw.split_off(index + 1),
                None => raw.clear(),
            }
        }
        Ok(Some(JournalTail {
            raw,
            complete: false,
        }))
    } else {
        Ok(Some(JournalTail {
            raw,
            complete: true,
        }))
    }
}

// telemetry.py: def _windows_jobs(now)
fn splitlines(raw: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\r' {
            lines.push(&raw[start..index]);
            index += 1;
            if index < raw.len() && raw[index] == b'\n' {
                index += 1;
            }
            start = index;
        } else if raw[index] == b'\n' {
            lines.push(&raw[start..index]);
            index += 1;
            start = index;
        } else {
            index += 1;
        }
    }
    if start < raw.len() {
        lines.push(&raw[start..]);
    }
    lines
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn py_number(value: &Value) -> Option<f64> {
    match value {
        Bool(flag) => Some(f64::from(*flag)),
        _ => number(Some(value)),
    }
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn operand(op: &str, left: &str, right: &str) -> StatsError {
    StatsError::TypeError(format!(
        "unsupported operand type(s) for {op}: '{left}' and '{right}'"
    ))
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn pid_of(value: &Value) -> Outcome<Option<i32>> {
    match value {
        Null => Ok(None),
        Bool(flag) => Ok(Some(i32::from(*flag))),
        Integer(text) => match text.parse::<i32>() {
            Ok(pid) => Ok(Some(pid)),
            Err(_) => Err(StatsError::TypeError(format!(
                "an integer is required (got type {})",
                type_name(value)
            ))),
        },
        other => Err(StatsError::TypeError(format!(
            "an integer is required (got type {})",
            type_name(other)
        ))),
    }
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn with_evidence(mut row: Value, job: &Value) -> Outcome<Value> {
    let Object(pairs) = &mut windows_job_evidence(job)? else {
        return Ok(row);
    };
    for (key, value) in pairs.drain(..) {
        row.set(key, value);
    }
    Ok(row)
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
pub fn classify_windows_jobs(
    jobs: &mut Value,
    now: f64,
    alive: &dyn Fn(Option<i32>) -> bool,
) -> Outcome<Classified> {
    let Object(entries) = jobs else {
        return Err(StatsError::TypeError(format!(
            "'{}' object has no attribute 'values'",
            type_name(jobs)
        )));
    };
    let mut in_flight = Vec::new();
    let mut recent = Vec::new();
    let mut last_success = Null;
    let mut last_age = None;
    let mut unsettled = 0usize;
    for (_, job) in entries.iter_mut() {
        if required(job, "state")?.as_str() == Some("in-flight") {
            let started_value = required(job, "enqueuedUnix")?.clone();
            let timeout = required(job, "timeout")?;
            let started = py_number(&started_value)
                .ok_or_else(|| operand("-", "float", type_name(&started_value)))?;
            let budget =
                py_number(timeout).ok_or_else(|| operand("+", type_name(timeout), "int"))? + 30.0;
            let age = now - started;
            if age <= budget {
                unsettled += 1;
                if alive(pid_of(required(job, "pid")?)?) {
                    in_flight.push(with_evidence(
                        Value::object(vec![
                            ("id", required(job, "id")?.clone()),
                            ("model", required(job, "model")?.clone()),
                            ("ageSeconds", Float(age)),
                            ("timeoutSeconds", required(job, "timeout")?.clone()),
                            ("cancelRequested", required(job, "cancelRequested")?.clone()),
                        ]),
                        job,
                    )?);
                    continue;
                }
            }
            job.set("state", s("unresolved"));
            job.set("settledUnix", started_value);
        }
        let settled_value = required(job, "settledUnix")?.clone();
        if settled_value == Null {
            continue;
        }
        let settled = py_number(&settled_value)
            .ok_or_else(|| operand("-", "float", type_name(&settled_value)))?;
        let age = now - settled;
        let state = required(job, "state")?.clone();
        let row = with_evidence(
            Value::object(vec![
                ("id", required(job, "id")?.clone()),
                ("state", state.clone()),
                ("model", required(job, "model")?.clone()),
                ("elapsedSeconds", required(job, "elapsedSeconds")?.clone()),
                ("ageSeconds", Float(age)),
            ]),
            job,
        )?;
        if age <= WINDOWS_JOBS_RECENT_SECONDS {
            recent.push(row.clone());
        }
        if state.as_str() == Some("success")
            && required(job, "model")?.truthy()
            && last_age.is_none_or(|previous| age < previous)
        {
            last_age = Some(age);
            last_success = row;
        }
    }
    Ok(Classified {
        in_flight,
        recent,
        last_success,
        unsettled,
    })
}

// telemetry.py: def _windows_jobs(now)
pub fn windows_jobs(
    path: &Path,
    uid: u32,
    now: f64,
    alive: &dyn Fn(Option<i32>) -> bool,
) -> Outcome<(Value, Value)> {
    let mut summary = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("journal", s("absent")),
        ("complete", Bool(false)),
        ("inFlight", Array(vec![])),
        ("recent", Array(vec![])),
        ("lastSuccess", Null),
        ("unsettled", Null),
        ("clientsRecent", Object(vec![])),
    ]);
    let mut source = Value::object(vec![
        ("id", s("windows-jobs")),
        ("label", s("Windows jobs")),
        ("state", s("unavailable")),
        ("ageSeconds", Null),
        (
            "detail",
            s("No Windows job has been journaled on this Mac yet"),
        ),
    ]);
    let journal = match read_windows_journal(path, uid) {
        Ok(journal) => journal,
        Err(_) => {
            summary.set("journal", s("invalid"));
            source.set("state", s("error"));
            source.set(
                "detail",
                s("Windows job journal is unreadable or not owner-private"),
            );
            return Ok((summary, source));
        }
    };
    let Some(journal) = journal else {
        return Ok((summary, source));
    };
    let truncated = !journal.complete;
    let lines = splitlines(&journal.raw);
    let mut read_complete = !truncated && journal.complete && lines.len() <= 2000;
    let (mut jobs, latest, lines_complete) = fold_windows_journal(&lines, now)?;
    if !lines_complete {
        read_complete = false;
    }
    let mut classified = classify_windows_jobs(&mut jobs, now, alive)?;
    windows_jobs_report(summary, source, read_complete, latest, now, &mut classified)
}
