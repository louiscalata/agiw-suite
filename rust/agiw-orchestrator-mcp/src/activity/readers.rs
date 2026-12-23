use super::{valid_run_id, MAX_RUNS};
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::telemetry::valid_active_route;
use crate::telemetry_live::{observe_retry, private_dir, router_listing};
use crate::telemetry_records::{json_object_with_message, TelemetryError};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 3 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 256;
const MAX_ARCHIVE_SCAN: usize = 4096;
const MAX_ACTIVE_READS: usize = 4;
const MAX_ACTIVE_LISTED: usize = 64;

#[derive(Debug)]
pub struct ActivityError {
    pub code: &'static str,
    pub message: String,
}

impl ActivityError {
    // activity.py: def _read_record(path: Path)
    fn changed(message: &str) -> Self {
        Self {
            code: "_CHANGED",
            message: message.to_string(),
        }
    }

    // activity.py: def _read_record(path: Path)
    fn io(error: io::Error, path: Option<&Path>) -> Self {
        if error.kind() == io::ErrorKind::InvalidInput && error.raw_os_error().is_none() {
            return Self {
                code: "VALUEERROR",
                message: "stat: embedded null character in path".to_string(),
            };
        }
        let error = os_error(&error, path.map(filename), None);
        Self {
            code: error.code(),
            message: error.text(),
        }
    }

    // telemetry_records.py: def _json_object(raw: bytes, limit: int)
    fn json((TelemetryError(code), message): (TelemetryError, String), raw: &[u8]) -> Self {
        let message = match code {
            "VALUEERROR" if raw.len() > MAX_BYTES => "record too large".to_string(),
            "UNICODEDECODEERROR" => crate::python_str::utf8_decode(raw).expect_err("invalid UTF-8"),
            "VALUEERROR" => {
                let text = std::str::from_utf8(raw).expect("decoded JSON");
                match json::decode(text, json::LOADS_UNIQUE_FINITE) {
                    Ok(_) => "expected object".to_string(),
                    Err("OBJECT_PAIRS_HOOK") => "duplicate key".to_string(),
                    Err("JSONDECODEERROR") => "bad number".to_string(),
                    Err("VALUEERROR") => json::loads_with_message(text).expect_err("integer limit"),
                    Err(other) => panic!("unexpected JSON refusal {other}"),
                }
            }
            "RECURSIONERROR" => message,
            "JSONDECODEERROR" => {
                let text = std::str::from_utf8(raw).expect("decoded JSON");
                json::loads_with_message(text).expect_err("invalid JSON")
            }
            _ => panic!("unexpected JSON refusal {code}"),
        };
        Self { code, message }
    }
}

// activity.py: def _read_record(path: Path)
fn identity(info: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        info.dev(),
        info.ino(),
        info.size(),
        info.mtime(),
        info.mtime_nsec(),
        info.ctime(),
        info.ctime_nsec(),
    )
}

// activity.py: def _read_archive(path: Path)
fn private_file(info: &Metadata, uid: u32) -> bool {
    info.is_file() && info.uid() == uid && info.mode() & 0o077 == 0 && info.nlink() == 1
}

// activity.py: def _read_record(path: Path)
fn read_file(path: &Path, active: bool) -> Result<Value, ActivityError> {
    let normalized = path.to_str().map(crate::posix_path::pure);
    let path = normalized.as_deref().map_or(path, Path::new);
    let unsafe_file = || ActivityError {
        code: "VALUEERROR",
        message: if active {
            "unsafe router pointer"
        } else {
            "unsafe archive"
        }
        .to_string(),
    };
    let path_error = |error| ActivityError::io(error, Some(path));
    let file_error = |error| ActivityError::io(error, None);
    let before = fs::symlink_metadata(path).map_err(path_error)?;
    if path.is_symlink() || !before.is_file() || (!active && before.len() > MAX_BYTES as u64) {
        return Err(unsafe_file());
    }
    if active && matches!(before.nlink(), 0 | 2) {
        return Err(ActivityError::changed(
            "record is being replaced or published",
        ));
    }
    let file = File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(path_error)?;
    let info = file.metadata().map_err(file_error)?;
    let replaced = (info.dev(), info.ino()) != (before.dev(), before.ino());
    if active && (replaced || matches!(info.nlink(), 0 | 2)) {
        return Err(ActivityError::changed("record changed"));
    }
    if replaced || !private_file(&info, agiw_posix_sys::getuid()) {
        return Err(unsafe_file());
    }
    let mut data = Vec::new();
    (&file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(file_error)?;
    if active {
        let after = file.metadata().map_err(file_error)?;
        let current = fs::symlink_metadata(path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ActivityError::changed("record removed during observation")
            } else {
                path_error(error)
            }
        })?;
        if identity(&before) != identity(&after) || identity(&after) != identity(&current) {
            return Err(ActivityError::changed("record changed during observation"));
        }
    }
    json_object_with_message(&data, MAX_BYTES).map_err(|error| ActivityError::json(error, &data))
}

// activity.py: def _read_record(path: Path)
pub fn read_record(path: &Path) -> Result<Value, ActivityError> {
    read_file(path, true)
}

// activity.py: def _read_archive(path: Path)
pub fn read_archive(path: &Path) -> Result<Value, ActivityError> {
    read_file(path, false)
}

// activity.py: def _read_retry(path: Path)
pub fn read_retry(path: &Path) -> (&'static str, Option<Value>) {
    let mut reader = |path: &Path, _| {
        read_record(path).map_err(|error| match error.code {
            "_CHANGED" => TelemetryError("_RECORDCHANGED"),
            code => TelemetryError(code),
        })
    };
    let (status, value) = observe_retry(path, MAX_BYTES, &mut reader, &mut std::thread::sleep);
    match status.as_str() {
        "ok" => ("ok", value),
        "absent" => ("absent", None),
        "unreadable" => ("unreadable", None),
        _ => panic!("unexpected read status {status}"),
    }
}

// activity.py: def _per_run_names()
fn mtime(info: &Metadata) -> f64 {
    info.mtime() as f64 + info.mtime_nsec() as f64 / 1e9
}

// activity.py: def _listing(rows: list[tuple[float, Path]], scan_cut: bool)
fn newest_first(rows: &mut [(f64, PathBuf)]) {
    rows.sort_by(|a, b| b.partial_cmp(a).expect("finite file modification times"));
}

// activity.py: def _per_run_names()
pub fn per_run_names(root: &Path) -> (Vec<(f64, PathBuf)>, &'static str) {
    let directory = root.join("active");
    let Ok((names, truncated, status)) =
        router_listing(&directory, ".json", agiw_posix_sys::getuid())
    else {
        return (Vec::new(), "unsafe");
    };
    match status.as_str() {
        "absent" => return (Vec::new(), "absent"),
        "unsafe" => return (Vec::new(), "unsafe"),
        "ok" => {}
        _ => panic!("unexpected router listing status {status}"),
    }
    let mut rows: Vec<_> = names
        .into_iter()
        .filter_map(|run_id| {
            let path = directory.join(format!("{run_id}.json"));
            let info = fs::symlink_metadata(&path).ok()?;
            Some((mtime(&info), path))
        })
        .collect();
    newest_first(&mut rows);
    rows.truncate(MAX_ACTIVE_LISTED);
    (rows, if truncated { "truncated" } else { "ok" })
}

// activity.py: def _read_actives()
fn add_record(records: &mut Vec<Value>, run_id: &str, record: Option<Value>, per_run: bool) {
    let layout = if per_run { "per-run" } else { "legacy" };
    let Some(mut record) = record.filter(|value| {
        value.get("runId") == Some(&Value::string(run_id))
            && valid_active_route(value, per_run).is_some()
    }) else {
        records.push(Value::object(vec![
            ("runId", Value::string(run_id)),
            ("_layout", Value::string(layout)),
            ("_unreadable", Value::Bool(true)),
        ]));
        return;
    };
    if records.iter().any(|seen| {
        seen.get("runId") == record.get("runId")
            && seen.get("inputSha256") == record.get("inputSha256")
    }) {
        return;
    }
    record.set("_layout", Value::string(layout));
    records.push(record);
}

// activity.py: def _read_actives()
pub fn read_actives(root: &Path) -> (Vec<Value>, bool, &'static str) {
    let (names, listing) = per_run_names(root);
    let mut records = Vec::new();
    for (_, path) in names.into_iter().take(MAX_ACTIVE_READS) {
        let (status, record) = read_retry(&path);
        if status != "absent" {
            let run_id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .expect("valid run name");
            add_record(&mut records, run_id, record, true);
        }
    }
    let (status, legacy) = read_retry(&root.join("active.json"));
    let mut problem = status == "unreadable" || listing == "unsafe";
    if let Some(record) = legacy {
        match record.get("runId").and_then(Value::as_str) {
            Some(id) if valid_run_id(id) => {
                let run_id = id.to_owned();
                add_record(&mut records, &run_id, Some(record), false);
            }
            _ => problem = true,
        }
    }
    (records, problem, listing)
}

#[derive(Debug, Default)]
pub struct Listing {
    pub paths: Vec<PathBuf>,
    pub cut_mtime: Option<f64>,
    pub scan_cut: bool,
    pub read_failed: bool,
}

// activity.py: def _listing(rows: list[tuple[float, Path]], scan_cut: bool)
pub fn listing(mut rows: Vec<(f64, PathBuf)>, scan_cut: bool) -> Listing {
    newest_first(&mut rows);
    Listing {
        cut_mtime: rows.get(MAX_RUNS).map(|(time, _)| *time),
        paths: rows
            .into_iter()
            .take(MAX_RUNS)
            .map(|(_, path)| path)
            .collect(),
        scan_cut,
        read_failed: false,
    }
}

// activity.py: def _archive_files()
fn history_files(directory: &Path, limit: usize) -> Listing {
    let uid = agiw_posix_sys::getuid();
    if !matches!(private_dir(directory, uid).as_deref(), Ok("ok")) || directory.is_symlink() {
        return listing(Vec::new(), true);
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return listing(Vec::new(), true);
    };
    let mut rows = Vec::new();
    let mut scan_cut = false;
    let mut read_failed = false;
    for (index, entry) in entries.enumerate() {
        let Ok(entry) = entry else {
            return listing(Vec::new(), true);
        };
        if index >= limit {
            scan_cut = true;
            break;
        }
        if !entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(valid_run_id)
        {
            continue;
        }
        match entry.metadata() {
            Ok(info) if private_file(&info, uid) => rows.push((mtime(&info), entry.path())),
            _ => {
                scan_cut = true;
                read_failed = true;
            }
        }
    }
    let mut result = listing(rows, scan_cut);
    result.read_failed = read_failed;
    result
}

// activity.py: def _archive_files()
pub fn archive_files(root: &Path) -> Listing {
    history_files(&root.join("archive"), MAX_ARCHIVE_SCAN)
}

// activity.py: def _receipt_files()
pub fn receipt_files(receipts: &Path) -> Listing {
    history_files(receipts, MAX_ARCHIVE_ENTRIES)
}
