use std::fs::TryLockError;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const ROUTER_SCAN: usize = 4096;

#[cfg(target_os = "macos")]
const ELOOP: i32 = 62;
#[cfg(not(target_os = "macos"))]
const ELOOP: i32 = 40;

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
pub fn probe_lock(path: &Path, uid: u32, bound_ino: Option<u64>, links: u64) -> &'static str {
    probe_bound_lock(path, uid, bound_ino.map(u128::from), links)
}

// telemetry.py: def _probe_lock(path, *, bound_ino=None, links=1)
pub(crate) fn probe_bound_lock(
    path: &Path,
    uid: u32,
    bound_ino: Option<u128>,
    links: u64,
) -> &'static str {
    let file = match std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return "missing",
        Err(error) => {
            return if error.raw_os_error() == Some(ELOOP) {
                "unsafe"
            } else {
                "unknown"
            };
        }
    };
    let info = match file.metadata() {
        Ok(info) => info,
        Err(_) => return "unknown",
    };
    if !info.is_file() || info.uid() != uid || info.mode() & 0o077 != 0 || info.nlink() != links {
        return "unsafe";
    }
    if let Some(bound_ino) = bound_ino {
        if u128::from(info.ino()) != bound_ino {
            return "replaced";
        }
    }
    let state = match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => "held",
        Err(TryLockError::Error(_)) => return "unknown",
        Ok(()) => {
            if file.unlock().is_err() {
                return "unknown";
            }
            "free"
        }
    };
    let current = match std::fs::symlink_metadata(path) {
        Ok(current) => current,
        Err(_) => return "unknown",
    };
    if (current.dev(), current.ino()) != (info.dev(), info.ino()) {
        return "unknown";
    }
    state
}

// telemetry.py: def _any_run_lock_live(lock_dir: Path) -> bool
pub fn any_run_lock_live(lock_dir: &Path, uid: u32) -> bool {
    let info = match std::fs::symlink_metadata(lock_dir) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if info.file_type().is_symlink()
        || !info.is_dir()
        || info.uid() != uid
        || info.mode() & 0o077 != 0
    {
        return true;
    }
    let entries = match std::fs::read_dir(lock_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let mut names = Vec::new();
    for (count, entry) in entries.enumerate() {
        if count >= ROUTER_SCAN {
            return true;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => return true,
        };
        names.push(entry.file_name());
    }
    for name in names {
        if !name.as_bytes().ends_with(b".lock") {
            continue;
        }
        let state = probe_lock(&lock_dir.join(&name), uid, None, 1);
        if state != "free" && state != "missing" {
            return true;
        }
    }
    false
}

// telemetry.py: def _router_drain_probe(path: Path) -> str
pub fn router_drain_probe(path: &Path, uid: u32) -> &'static str {
    let file = match std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return "unknown",
    };
    let info = match file.metadata() {
        Ok(info) => info,
        Err(_) => return "unknown",
    };
    if !info.is_file() || info.uid() != uid || info.mode() & 0o077 != 0 || info.nlink() != 1 {
        return "unknown";
    }
    match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => "drained",
        Err(TryLockError::Error(_)) => "unknown",
        Ok(()) => {
            if file.unlock().is_err() {
                return "unknown";
            }
            match file.try_lock() {
                Err(TryLockError::WouldBlock) => "draining",
                Err(TryLockError::Error(_)) => "unknown",
                Ok(()) => {
                    if file.unlock().is_err() {
                        "unknown"
                    } else {
                        "drained"
                    }
                }
            }
        }
    }
}
