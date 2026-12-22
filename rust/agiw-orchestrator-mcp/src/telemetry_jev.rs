use crate::json::Value;
use crate::telemetry_live::safe_file;
use crate::telemetry_records::{age, finite, metadata_label};
use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const MAX_STATE: usize = 3 * 1024 * 1024;

pub type Signature = (OsString, u64, u64, i128, i128);

pub struct JevCache {
    pub key: Option<Vec<Signature>>,
    pub when: Option<Value>,
    pub model: Option<String>,
}

impl JevCache {
    // telemetry.py: def _last_jev_judgment(now: float) -> tuple[float | None, str | None]
    pub fn new() -> Self {
        Self {
            key: None,
            when: None,
            model: None,
        }
    }
}

impl Default for JevCache {
    // telemetry.py: def _last_jev_judgment(now: float) -> tuple[float | None, str | None]
    fn default() -> Self {
        Self::new()
    }
}

// telemetry.py: def _archive_signature(archive: Path) -> tuple
fn fsdecode_codepoints(bytes: &[u8]) -> Vec<u32> {
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let Some(byte) = bytes.get(index).copied() else {
            break;
        };
        let width = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        let end = index.saturating_add(width);
        if width > 1 {
            if let Some(sequence) = bytes.get(index..end) {
                if let Ok(text) = std::str::from_utf8(sequence) {
                    let mut characters = text.chars();
                    if let Some(character) = characters.next() {
                        if characters.next().is_none() {
                            decoded.push(u32::from(character));
                            index = end;
                            continue;
                        }
                    }
                }
            }
        }
        if byte < 0x80 {
            decoded.push(u32::from(byte));
        } else {
            decoded.push(0xDC00 + u32::from(byte));
        }
        index += 1;
    }
    decoded
}

// telemetry.py: def _archive_signature(archive: Path) -> tuple
pub fn archive_signature(archive: &Path) -> std::io::Result<Vec<Signature>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(archive)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().ends_with(b".json") {
            continue;
        }
        let info = match fs::symlink_metadata(entry.path()) {
            Ok(info) => info,
            Err(_) => continue,
        };
        if !info.is_file() {
            continue;
        }
        found.push((
            entry.file_name(),
            info.ino(),
            info.size(),
            info.mtime() as i128 * 1_000_000_000 + info.mtime_nsec() as i128,
            info.ctime() as i128 * 1_000_000_000 + info.ctime_nsec() as i128,
        ));
    }
    found.sort_by(|left, right| {
        fsdecode_codepoints(left.0.as_encoded_bytes())
            .cmp(&fsdecode_codepoints(right.0.as_encoded_bytes()))
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
            .then(left.3.cmp(&right.3))
            .then(left.4.cmp(&right.4))
    });
    Ok(found)
}

// telemetry.py: def _last_jev_judgment(now: float) -> tuple[float | None, str | None]
pub fn last_jev_judgment(
    cache: &mut JevCache,
    router_root: &Path,
    uid: u32,
    now: f64,
) -> (Option<f64>, Option<String>) {
    let archive = router_root.join("archive");
    let info = match fs::symlink_metadata(&archive) {
        Ok(info) => info,
        Err(_) => return (None, None),
    };
    if !info.is_dir() || info.uid() != uid || (info.mode() & 0o077) != 0 {
        return (None, None);
    }
    let key = match archive_signature(&archive) {
        Ok(key) => key,
        Err(_) => return (None, None),
    };
    if cache.key.as_ref() != Some(&key) {
        let (when, model) = scan_jev_judgment(&archive, uid);
        cache.key = Some(key);
        cache.when = when;
        cache.model = model;
    }
    let aged = match cache.when.as_ref() {
        Some(when) => age(when, now),
        None => None,
    };
    (aged, cache.model.clone())
}

// telemetry.py: def _scan_jev_judgment(archive: Path) -> tuple[float | None, str | None]
pub fn scan_jev_judgment(archive: &Path, uid: u32) -> (Option<Value>, Option<String>) {
    let entries = match fs::read_dir(archive) {
        Ok(entries) => entries,
        Err(_) => return (None, None),
    };
    let mut candidates: Vec<(f64, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => return (None, None),
        };
        if !entry.file_name().as_encoded_bytes().ends_with(b".json") {
            continue;
        }
        let info = match fs::symlink_metadata(entry.path()) {
            Ok(info) => info,
            Err(_) => continue,
        };
        if !info.is_file() {
            continue;
        }
        let mtime = info.mtime() as f64 + info.mtime_nsec() as f64 * 1e-9;
        candidates.push((mtime, entry.path()));
    }
    sort_candidates(&mut candidates);
    candidates.truncate(12);
    for (_, path) in candidates {
        let record = match safe_file(&path, MAX_STATE, uid) {
            Ok(record) => record,
            Err(_) => continue,
        };
        if !matches!(record, Value::Object(_)) {
            continue;
        }
        let result = match record.get("result") {
            Some(value @ Value::Object(_)) => value,
            _ => &record,
        };
        let stages = match result.get("stages") {
            Some(value @ Value::Object(_)) => value,
            _ => continue,
        };
        let intake = match stages.get("intake") {
            Some(value @ Value::Object(_)) => value,
            _ => continue,
        };
        if intake.get("status").and_then(Value::as_str) != Some("JUDGED")
            || intake.get("kind").and_then(Value::as_str) != Some("chami.intake.typesafe.v1")
        {
            continue;
        }
        let finished = match record.get("finishedUnix") {
            Some(value) if value.truthy() => Some(value),
            _ => record.get("recordedUnix"),
        };
        let when = match finished {
            Some(value) if finite(value) => value.clone(),
            _ => {
                let Ok(info) = fs::metadata(&path) else {
                    continue;
                };
                Value::Float(info.mtime() as f64 + info.mtime_nsec() as f64 * 1e-9)
            }
        };
        return (Some(when), metadata_label(intake.get("model"), 96));
    }
    (None, None)
}

// telemetry.py: def _scan_jev_judgment(archive: Path)
pub(crate) fn sort_candidates(candidates: &mut [(f64, PathBuf)]) {
    candidates.sort_by(|left, right| {
        let time = match right.0.partial_cmp(&left.0) {
            Some(ordering) => ordering,
            None => Ordering::Equal,
        };
        time.then_with(|| {
            let right_name = right
                .1
                .file_name()
                .map_or(&[][..], |name| name.as_encoded_bytes());
            let left_name = left
                .1
                .file_name()
                .map_or(&[][..], |name| name.as_encoded_bytes());
            fsdecode_codepoints(right_name).cmp(&fsdecode_codepoints(left_name))
        })
    });
}
