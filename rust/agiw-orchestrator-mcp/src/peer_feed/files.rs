use super::*;
use crate::{json, mem_guard_common, python_str};
#[cfg(target_os = "macos")]
pub use agiw_posix_sys::peer_feed::fd_has_extended_acl;
use agiw_posix_sys::{openat_read, peer_feed as sys, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PEER_DIR: [&str; 3] = ["llm-lab", "status", "agiw-peers"];
pub const PEER_SCAN_LIMIT: usize = 256;
pub const TEMP_SWEEP_AGE: f64 = 300.0;
pub const TEMP_SWEEP_LIMIT: usize = 1024;
pub const CONFIG_MAX_BYTES: usize = 16384;
pub const CONFIG_KEYS: [&str; 2] = ["publishStatus", "peerLink"];
#[cfg(target_os = "macos")]
const ELOOP: i32 = 62;
#[cfg(target_os = "linux")]
const ELOOP: i32 = 40;

// peer_feed.py: def _share_anchor(root, anchor)
pub fn share_anchor(root: &Path, anchor: Option<&Path>) -> FeedResult<PathBuf> {
    if let Some(path) = anchor {
        return Ok(path.to_owned());
    }
    let parents: Vec<_> = root.ancestors().skip(1).collect();
    if parents.is_empty() || root == Path::new(".") {
        return Err(FeedError::new("IndexError", "-2"));
    }
    if parents.contains(&Path::new(SHARE_ANCHOR)) {
        return Ok(SHARE_ANCHOR.into());
    }
    let path = parents[parents.len().saturating_sub(2)];
    if path.as_os_str().is_empty() {
        return Ok(".".into());
    }
    Ok(path.to_owned())
}

// peer_feed.py: def _open_below(anchor, parts)
pub fn open_below(anchor: &Path, parts: &Path) -> FeedResult<File> {
    let directory = open_root(anchor, O_DIRECTORY)?;
    descend(directory, parts.iter(), false)
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
pub fn open_dirs(root: &Path, parts: &[&str], create_last: bool) -> FeedResult<File> {
    let directory = open_root(root, O_DIRECTORY | O_NOFOLLOW)?;
    descend(directory, parts.iter().map(OsStr::new), create_last)
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
fn check_name(name: &OsStr) -> FeedResult<()> {
    if name.as_encoded_bytes().contains(&0) {
        return Err(FeedError::new(
            "ValueError",
            "open: embedded null character in path",
        ));
    }
    Ok(())
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
fn file_path(path: &Path) -> FeedResult<PathBuf> {
    check_name(path.as_os_str())?;
    Ok(match path.to_str() {
        Some(text) => crate::posix_path::pure(text).into(),
        None => path.components().collect(),
    })
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
fn open_root(root: &Path, flags: i32) -> FeedResult<File> {
    let root = file_path(root)?;
    OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(&root)
        .map_err(|error| FeedError::io(error, Some(&root)))
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
fn descend<'a>(
    mut directory: File,
    parts: impl Iterator<Item = &'a OsStr>,
    create_last: bool,
) -> FeedResult<File> {
    let mut parts = parts.peekable();
    while let Some(name) = parts.next() {
        check_name(name)?;
        let failure = |error| FeedError::io(error, Some(Path::new(name)));
        directory = match openat_read(&directory, name, true) {
            Err(error)
                if error.kind() == ErrorKind::NotFound && create_last && parts.peek().is_none() =>
            {
                if let Err(error) = sys::mkdir_at(&directory, name) {
                    if error.kind() != ErrorKind::AlreadyExists {
                        return Err(failure(error));
                    }
                }
                openat_read(&directory, name, true).map_err(failure)?
            }
            result => result.map_err(failure)?,
        };
    }
    Ok(directory)
}

// peer_feed.py: def _read_at(directory, name)
pub fn read_at(directory: &File, name: &str) -> FeedResult<Vec<u8>> {
    check_name(OsStr::new(name))?;
    let file = openat_read(directory, OsStr::new(name), false)
        .map_err(|error| FeedError::io(error, Some(Path::new(name))))?;
    if !file
        .metadata()
        .map_err(|e| FeedError::io(e, None))?
        .is_file()
    {
        return Err(FeedError::new("ValueError", "status record is not a file"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| FeedError::io(error, None))?;
    if bytes.len() > MAX_FILE {
        return Err(FeedError::new("ValueError", "status record too large"));
    }
    Ok(bytes)
}

// peer_feed.py: def _peer_names(directory)
pub fn peer_names(directory: &File) -> FeedResult<Vec<String>> {
    let entries =
        sys::entries(directory, PEER_SCAN_LIMIT + 1).map_err(|e| FeedError::io(e, None))?;
    if entries.len() > PEER_SCAN_LIMIT {
        return Err(FeedError::new(
            "ShareRefused",
            format!("agiw-peers holds more than {PEER_SCAN_LIMIT} entries (too many entries); share status not read"),
        ));
    }
    let mut dated = Vec::new();
    for name in entries {
        if !name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .is_some_and(valid_host)
        {
            continue;
        }
        if let Ok(info) = sys::stat_at(directory, &name) {
            if info.regular {
                dated.push((info.mtime, name.into_string().unwrap()));
            }
        }
    }
    dated.sort_unstable_by(|a, b| b.partial_cmp(a).unwrap());
    Ok(dated
        .into_iter()
        .take(PEER_MAX_FILES)
        .map(|(_, name)| name)
        .collect())
}

// peer_feed.py: def _refused_folder(exc)
pub fn refused_folder(exc: &FeedError) -> bool {
    matches!(exc.errno, Some(ELOOP | 20))
}

// peer_feed.py: def _sweep_own_temps(directory, host, now=None)
pub fn sweep_own_temps(directory: &File, host: &str, now: Option<f64>) -> usize {
    let prefix = format!(".{host}.json.");
    let cutoff = now.unwrap_or_else(crate::peer_link::wall_time) - TEMP_SWEEP_AGE;
    let Ok(entries) = sys::entries(directory, TEMP_SWEEP_LIMIT) else {
        return 0;
    };
    entries
        .into_iter()
        .filter(|name| {
            name.to_str()
                .and_then(|text| text.strip_prefix(&prefix)?.strip_suffix(".tmp"))
                .is_some_and(|part| {
                    part.len() == 16 && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                && sys::stat_at(directory, name)
                    .is_ok_and(|info| info.regular && info.mtime < cutoff)
                && sys::unlink_at(directory, name).is_ok()
        })
        .count()
}

// CPython 3.13, Lib/posixpath.py: def ismount(path) as called by peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn is_mount(root: &Path) -> bool {
    let Ok(info) = fs::symlink_metadata(root) else {
        return false;
    };
    if info.is_symlink() {
        return false;
    }
    let parent = root.join("..");
    fs::symlink_metadata(&parent)
        .or_else(|_| fs::symlink_metadata(parent.canonicalize()?))
        .is_ok_and(|other| info.dev() != other.dev() || info.ino() == other.ino())
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn check_numbers(value: &Value) -> FeedResult<()> {
    match value {
        Value::Float(f) if !f.is_finite() => Err(FeedError::new(
            "ValueError",
            format!(
                "Out of range float values are not JSON compliant: {}",
                mem_guard_common::py_str(Some(value))
            ),
        )),
        Value::Array(items) => items.iter().try_for_each(check_numbers),
        Value::Object(entries) => entries.iter().try_for_each(|(_, v)| check_numbers(v)),
        _ => Ok(()),
    }
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn write_presence(
    doc: &Value,
    share_root: &Path,
    require_mount: Option<bool>,
) -> FeedResult<()> {
    if !matches!(doc, Value::Object(_)) {
        let kind = crate::inference_stats::type_name(doc);
        return Err(FeedError::new(
            "AttributeError",
            format!("'{kind}' object has no attribute 'get'"),
        ));
    }
    let host = string(field(doc, "host"))
        .filter(|s| valid_host(s))
        .ok_or_else(|| FeedError::new("ValueError", "host name is not fit for a presence file"))?;
    check_numbers(doc)?;
    let payload = json::dumps(doc, json::DUMPS_COMPACT);
    if payload.len() > MAX_FILE {
        return Err(FeedError::new("ValueError", "presence larger than 64 KB"));
    }
    if require_mount.unwrap_or(share_root == Path::new(SHARE_ANCHOR)) && !is_mount(share_root) {
        let mut error = FeedError::new("FileNotFoundError", "[Errno 2] SharedChami is not mounted");
        error.errno = Some(2);
        return Err(error);
    }
    let directory = open_dirs(share_root, &PEER_DIR, true)?;
    let name = format!("{host}.json");
    match sys::stat_at(&directory, OsStr::new(&name)) {
        Ok(info) if !info.regular => {
            return Err(FeedError::new(
                "ValueError",
                "presence target is not a regular file",
            ))
        }
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(FeedError::io(error, Some(Path::new(&name))));
        }
        _ => (),
    }
    sweep_own_temps(&directory, host, None);
    let tmp = format!(".{name}.{}.tmp", random_hex::<8>()?);
    let temp = OsStr::new(&tmp);
    let mut file =
        sys::create_at(&directory, temp).map_err(|e| FeedError::io(e, Some(Path::new(&tmp))))?;
    let written = file.write_all(payload.as_bytes());
    let result = sys::finish_write(file)
        .and(written)
        .map_err(|e| FeedError::io(e, None))
        .and_then(|()| replace(&directory, temp, &name));
    if result.is_err() {
        let _ = sys::unlink_at(&directory, temp);
    }
    result
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn replace(directory: &File, tmp: &OsStr, name: &str) -> FeedResult<()> {
    for attempt in 0..6 {
        match sys::rename_at(directory, tmp, OsStr::new(name)) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < 5 && matches!(error.raw_os_error(), Some(13 | 1 | 16)) => {
                std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
            }
            Err(error) => {
                let mut error = FeedError::io(error, Some(Path::new(tmp)));
                error
                    .message
                    .push_str(&format!(" -> {}", python_str::repr(name)));
                return Err(error);
            }
        }
    }
    unreachable!()
}

#[cfg(target_os = "macos")]
// peer_feed.py: def _config_acl_problem(fd)
pub fn config_acl_problem(file: &File) -> Option<&'static str> {
    match fd_has_extended_acl(file) {
        Ok(true) => Some("has an extended ACL; remove it with chmod -N"),
        Ok(false) => None,
        Err(_) => Some("access list unreadable"),
    }
}

// peer_feed.py: def load_config(path=None)
pub fn load_config(path: Option<&Path>) -> FeedResult<(Value, Option<Value>)> {
    match path {
        Some(path) => load_config_at(path, true),
        None => {
            let home = std::env::home_dir().ok_or_else(|| {
                FeedError::new("RuntimeError", "Could not determine home directory.")
            })?;
            load_config_at(
                &home.join("Library/Application Support/AGIW/config.json"),
                false,
            )
        }
    }
}

// peer_feed.py: def load_config(path=None)
pub fn load_config_at(path: &Path, explicit: bool) -> FeedResult<(Value, Option<Value>)> {
    let path = file_path(path)?;
    let path = path.as_path();
    let off = Value::object(CONFIG_KEYS.map(|key| (key, Value::Bool(false))).to_vec());
    let bad = |why: &str| {
        let name = match path.components().next_back() {
            Some(std::path::Component::ParentDir) => PyStr::from(".."),
            Some(std::path::Component::Normal(name)) => python_str::fsdecode(name),
            _ => PyStr::new(),
        };
        let row = Value::object(vec![
            ("id", Value::string("agiw-config")),
            ("label", Value::string("AGIW config")),
            ("state", Value::string("error")),
            ("ageSeconds", Value::Null),
            (
                "detail",
                Value::String(
                    name + format!(" ignored ({why}); publishStatus and peerLink stay off")
                        .as_str(),
                ),
            ),
        ]);
        Ok((off.clone(), Some(row)))
    };
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if explicit {
                return Err(FeedError::io(error, Some(path)));
            }
            return Ok((off, None));
        }
        Err(error) if error.raw_os_error() == Some(ELOOP) => return bad("symbolic link refused"),
        Err(_) => return bad("unreadable"),
    };
    let Ok(info) = file.metadata() else {
        return bad("unreadable");
    };
    if !info.is_file() {
        return bad("not a regular file");
    }
    if info.uid() != agiw_posix_sys::getuid() {
        return bad("not owned by you");
    }
    if info.mode() & 0o022 != 0 {
        return bad("writable by other users; chmod 600 it");
    }
    #[cfg(target_os = "macos")]
    if let Some(problem) = config_acl_problem(&file) {
        return bad(problem);
    }
    let mut raw = [0u8; CONFIG_MAX_BYTES + 1];
    let Ok(length) = file.read(&mut raw) else {
        return bad("unreadable");
    };
    if length > CONFIG_MAX_BYTES {
        return bad("larger than 16 KB");
    }
    let Ok(text) = std::str::from_utf8(&raw[..length]) else {
        return bad("not strict JSON");
    };
    let Ok(value) = strict_text(text.strip_prefix('\u{feff}').unwrap_or(text)) else {
        return bad("not strict JSON");
    };
    if !matches!(value, Value::Object(_)) {
        return bad("root is not an object");
    }
    let wrong: Vec<_> = CONFIG_KEYS
        .into_iter()
        .filter(|key| value.get(key).is_some_and(|v| !matches!(v, Value::Bool(_))))
        .collect();
    if !wrong.is_empty() {
        return bad(&format!("{} must be true or false", wrong.join(" and ")));
    }
    let config = Value::object(
        CONFIG_KEYS
            .map(|key| (key, Value::Bool(field(&value, key) == &Value::Bool(true))))
            .to_vec(),
    );
    Ok((config, None))
}

// peer_feed.py: def link_options(publish_status=False, peer_link_flag=False, config_path=None)
pub fn link_options(
    publish_status: bool,
    peer_link_flag: bool,
    config_path: Option<&Path>,
) -> FeedResult<Value> {
    let (config, source) = load_config(config_path)?;
    let from_config = field(&config, "publishStatus").truthy();
    let link_from_config = field(&config, "peerLink").truthy();
    let publish = publish_status || from_config;
    let link = peer_link_flag || link_from_config;
    let by: Vec<_> = [
        ("--publish-status", publish_status),
        ("--peer-link", peer_link_flag),
        ("config.json publishStatus", from_config),
        ("config.json peerLink", link_from_config),
    ]
    .into_iter()
    .filter_map(|(label, enabled)| enabled.then_some(label))
    .collect();
    Ok(Value::object(vec![
        ("publishStatus", Value::Bool(publish)),
        ("peerLink", Value::Bool(link)),
        ("presence", Value::Bool(publish || link)),
        ("lanLink", Value::Bool(link)),
        ("enabledBy", Value::string(by.join(", "))),
        ("configSource", source.unwrap_or(Value::Null)),
    ]))
}
