use crate::json::Value;
use crate::mem_guard_common::{clean_text, encode, Error};
use std::path::Path;

pub const JOURNAL_MAX: usize = 1 << 20;
const APPLESCRIPT: [&str; 3] = [
    "on run argv",
    "display notification (item 2 of argv) with title (item 1 of argv)",
    "end run",
];

// mem_guard_events.py: def write(self, event)
pub fn journal_line(event: &Value, now: f64) -> Result<String, &'static str> {
    let Value::Object(fields) = event else {
        return Err("TYPEERROR");
    };
    let at = format!("{now:.3}").parse().map_err(|_| "VALUEERROR")?;
    let mut record = Value::object(vec![("at", Value::Float(at))]);
    for (key, value) in fields {
        record.set(key, value.clone());
    }
    let mut line = encode(&record, false)?;
    line.push('\n');
    Ok(line)
}

// mem_guard_events.py: def write(self, event)
pub fn should_rotate(size: Option<usize>, max_bytes: usize) -> bool {
    size.is_some_and(|n| n >= max_bytes)
}

// mem_guard_events.py: def _arg(text, limit)
pub fn arg(text: &Value, limit: usize) -> String {
    let clean = clean_text(Some(text), limit);
    match clean.trim_start_matches(['-', ' ']) {
        "" => "(no text)".into(),
        s => s.to_string(),
    }
}

// mem_guard_events.py: def __call__(self, title, body)
pub fn osascript_args(title: &Value, body: &Value) -> Vec<String> {
    let mut args = vec!["/usr/bin/osascript".into()];
    for line in APPLESCRIPT {
        args.extend(["-e".into(), line.into()]);
    }
    args.extend([arg(title, 80), arg(body, 400)]);
    args
}

// mem_guard_events.py: class Journal, def __init__(self, path, clock=None, max_bytes=JOURNAL_MAX), def write(self, event)
pub fn journal_write(
    path: &Path,
    event: &Value,
    now: f64,
    max_bytes: usize,
) -> Result<bool, Error> {
    journal_at(path, event, || now, max_bytes)
}

// mem_guard_events.py: def write(self, event)
pub(crate) fn journal_at(
    path: &Path,
    event: &Value,
    clock: impl FnOnce() -> f64,
    max_bytes: usize,
) -> Result<bool, Error> {
    journal_write_with(path, event, clock, max_bytes, |a, b| std::fs::rename(a, b))
}

// mem_guard_events.py: def write(self, event)
pub(crate) fn journal_write_with(
    path: &Path,
    event: &Value,
    clock: impl FnOnce() -> f64,
    max_bytes: usize,
    replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<bool, Error> {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    match crate::mem_guard_common::ensure_private_dir(parent, agiw_posix_sys::getuid()) {
        Err(error @ Error::RegistryError(_)) => return Err(error),
        Err(_) => return Ok(false),
        Ok(()) => {}
    }
    let Ok(line) = journal_line(event, clock()) else {
        return Ok(false);
    };
    let rotation = std::fs::symlink_metadata(path).and_then(|info| {
        if should_rotate(Some(info.len() as usize), max_bytes) {
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            replace(path, rotated.as_ref())?;
        }
        Ok(())
    });
    if let Err(error) = rotation {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Ok(false);
        }
    }
    let Ok(mut file) = std::fs::File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW)
        .open(path)
    else {
        return Ok(false);
    };
    Ok(crate::mem_guard_common::write_all(&mut file, line.as_bytes()).is_ok())
}
