use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::json::Value;
use crate::telemetry_live::{bounded_command, CommandOutcome, CommandSpec};
use crate::telemetry_records::{finite, json_object, metadata_label};
use crate::telemetry_windows_evidence::{windows_hardware, windows_lane_detail};

const WINDOWS_WORKER_SCOPE: &str = "heartbeat_inventory_only_not_inference_or_native_parity";
const WINDOWS_WORKER_COMMAND_TIMEOUT: Duration = Duration::from_millis(4500);

pub struct ProbeObserved {
    pub heartbeat_unix: f64,
    pub models_advertised: Vec<String>,
    pub model_count: usize,
    pub lanes: Option<Value>,
    pub hardware: Value,
}

pub enum ProbeSignal {
    Paused(Option<usize>),
    Condition {
        kind: &'static str,
        age: f64,
        lanes: Option<Value>,
        hardware: Value,
    },
    Unexpected,
}

// telemetry.py: def _windows_worker_probe_locked()
fn finite_age(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    if !finite(value) {
        return None;
    }
    match value {
        Value::Float(number) => Some(*number),
        Value::Integer(lexeme) => lexeme.parse::<i128>().ok().map(|number| number as f64),
        _ => None,
    }
}

// telemetry.py: def _windows_worker_probe_locked()
pub fn windows_worker_probe_locked<R>(
    runner: &mut R,
    command: &Path,
    uid: u32,
    reader_blocked: bool,
    last_stuck: Option<usize>,
    cancel: Option<Arc<AtomicBool>>,
    wall: &mut dyn FnMut() -> f64,
) -> Result<Option<ProbeObserved>, ProbeSignal>
where
    R: FnMut(&CommandSpec<OsString>) -> CommandOutcome,
{
    if reader_blocked {
        return Err(ProbeSignal::Paused(last_stuck));
    }
    let info = match fs::symlink_metadata(command) {
        Ok(info) => info,
        Err(_) => return Ok(None),
    };
    let mode = info.mode();
    let regular = mode & 0o170000 == 0o100000;
    if !regular
        || info.uid() != uid
        || (mode & 0o7777) & 0o022 != 0
        || !agiw_posix_sys::access_executable(command)
    {
        return Ok(None);
    }
    probe_command(runner, command, cancel, wall)
}

// telemetry.py: def _windows_worker_probe_locked()
pub(crate) fn probe_command(
    runner: &mut impl FnMut(&CommandSpec<OsString>) -> CommandOutcome,
    command: &Path,
    cancel: Option<Arc<AtomicBool>>,
    wall: &mut dyn FnMut() -> f64,
) -> Result<Option<ProbeObserved>, ProbeSignal> {
    let spec = CommandSpec {
        arguments: vec![
            command.as_os_str().to_owned(),
            "status".into(),
            "--json".into(),
            "--no-list".into(),
        ],
        limit: 4096,
        timeout: WINDOWS_WORKER_COMMAND_TIMEOUT,
        cancel,
        ok_codes: vec![0, 2],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: Vec::new(),
        env_set: Vec::new(),
    };
    let output = match bounded_command(runner, &spec) {
        Ok(output) => output,
        Err(_) => return Ok(None),
    };
    let record = match json_object(output.as_bytes(), 4096) {
        Ok(record) => record,
        Err(_) => return Ok(None),
    };
    let scope_matches =
        record.get("evidence_scope").and_then(Value::as_str) == Some(WINDOWS_WORKER_SCOPE);
    let age = finite_age(record.get("age"));
    if matches!(record.get("ok"), Some(Value::Bool(false))) && scope_matches {
        let kind = match record.get("reason") {
            Some(Value::Array(_)) | Some(Value::Object(_)) => return Err(ProbeSignal::Unexpected),
            Some(reason) => match reason.as_str() {
                Some("worker status degraded") => Some("degraded"),
                Some("worker is not running") => Some("stopped"),
                _ => None,
            },
            None => None,
        };
        if let Some(kind) = kind {
            if let Some(age) = age.filter(|age| *age >= 0.0 && *age <= 300.0) {
                return Err(ProbeSignal::Condition {
                    kind,
                    age,
                    lanes: windows_lane_detail(&record),
                    hardware: windows_hardware(&record),
                });
            }
        }
    }
    let Some(age) = age.filter(|age| *age >= 0.0 && *age <= 300.0) else {
        return Ok(None);
    };
    if !matches!(record.get("ok"), Some(Value::Bool(true))) || !scope_matches {
        return Ok(None);
    }
    let Some(Value::Array(raw_models)) = record.get("models") else {
        return Ok(None);
    };
    if !(1..=128).contains(&raw_models.len()) {
        return Ok(None);
    }
    let mut models = Vec::with_capacity(raw_models.len());
    for value in raw_models {
        let Some(label) = metadata_label(Some(value), 96) else {
            return Ok(None);
        };
        models.push(label);
    }
    let model_count = models.len();
    models.truncate(8);
    Ok(Some(ProbeObserved {
        heartbeat_unix: wall() - age,
        models_advertised: models,
        model_count,
        lanes: windows_lane_detail(&record),
        hardware: windows_hardware(&record),
    }))
}
