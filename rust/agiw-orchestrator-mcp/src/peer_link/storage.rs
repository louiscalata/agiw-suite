use super::{crypto::hex, is_uuid, Error, HOST_KINDS, MAX_STATUS_BYTES};
use crate::http::compare_digest;
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::python_casefold::casefold;
use crate::python_str::{strip, universal_newlines, utf8_decode};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const IDENTITY_FILE: &str = "identity.json";
pub const IDENTITY_BACKUP: &str = "identity.backup.json";
const DUMPS: json::Dumps = json::Dumps {
    separators: json::DEFAULT,
    indent: None,
    sort_keys: false,
};

type Signature = (u64, i64, i64);
static CHECKED_DIRS: Mutex<BTreeMap<PathBuf, Signature>> = Mutex::new(BTreeMap::new());
static VERIFIED: Mutex<BTreeMap<PathBuf, Signature>> = Mutex::new(BTreeMap::new());
static QUARANTINED: Mutex<BTreeMap<PathBuf, Vec<String>>> = Mutex::new(BTreeMap::new());
pub(super) static STORAGE_LOCK: Mutex<()> = Mutex::new(());

// peer_link.py: def default_state_dir()
pub fn default_state_dir() -> PathBuf {
    try_default_state_dir().expect("home directory")
}

// peer_link.py: def default_state_dir()
pub fn try_default_state_dir() -> Result<PathBuf, Error> {
    if cfg!(target_os = "linux") {
        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
        return Ok(linux_state_dir(state, std::env::home_dir)?.join("peer-link"));
    }
    let home = std::env::home_dir()
        .ok_or_else(|| Error::new("RUNTIMEERROR", "Could not determine home directory."))?;
    Ok(state_dir(
        &home,
        std::env::consts::OS,
        std::env::var_os("XDG_STATE_HOME").as_deref().map(Path::new),
    ))
}

// peer_link.py: def linux_status_file()
pub fn linux_state_dir(
    state: Option<PathBuf>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, Error> {
    let base = state
        .filter(|path| path.is_absolute())
        .or_else(|| home().map(|path| path.join(".local/state")))
        .ok_or_else(|| Error::new("RUNTIMEERROR", "Could not determine home directory."))?;
    Ok(base.join("agiw"))
}

// peer_link.py: def default_state_dir()
pub fn state_dir(home: &Path, platform: &str, base: Option<&Path>) -> PathBuf {
    let absolute = base.filter(|path| path.is_absolute());
    if platform == "windows" {
        absolute
            .map_or_else(|| home.join("AppData/Local"), Path::to_owned)
            .join("AGIW/peer-link")
    } else if platform.starts_with("linux") {
        absolute
            .map_or_else(|| home.join(".local/state"), Path::to_owned)
            .join("agiw/peer-link")
    } else {
        home.join("Library/Application Support/AGIW/peer-link")
    }
}

// peer_link.py: def _is_reparse(info)
pub fn is_reparse(attributes: u32) -> bool {
    attributes & 0x400 != 0
}

// peer_link.py: def _ace_allow_sid(ace)
pub fn ace_allow_sid(ace: &[u8]) -> Result<Option<&[u8]>, Error> {
    let malformed = || Error::new("LOOSESECRET", "malformed access entry");
    let bad_sid = || Error::new("LOOSESECRET", "malformed SID in an access entry");
    let size = ace.get(2..4).ok_or_else(malformed)?;
    let size = u16::from_le_bytes([size[0], size[1]]) as usize;
    let entry = ace
        .get(..size)
        .filter(|_| size >= 8)
        .ok_or_else(malformed)?;
    let offset = match entry[0] {
        1 | 6 | 10 | 12 => return Ok(None),
        0 | 9 => 8,
        5 | 11 if size < 12 => return Err(malformed()),
        5 | 11 => 12 + 16 * (entry[8] & 3).count_ones() as usize,
        kind => {
            return Err(Error::new(
                "LOOSESECRET",
                format!("unrecognised access entry type {kind}"),
            ))
        }
    };
    let header = entry.get(offset..offset + 8).ok_or_else(bad_sid)?;
    if header[0] != 1 || header[1] > 15 {
        return Err(bad_sid());
    }
    let end = offset + 8 + 4 * usize::from(header[1]);
    Ok(Some(entry.get(offset..end).ok_or_else(bad_sid)?))
}

// peer_link.py: def _win_check_private(target, label, dacl=True)
pub fn win_check_private(
    me: &str,
    owner: &str,
    sids: Option<&[&str]>,
    label: &str,
    dacl: bool,
) -> Result<(), Error> {
    if owner != me {
        return Err(Error::new(
            "LOOSESECRET",
            format!("{label} is owned by {owner}, not by this account"),
        ));
    }
    if dacl {
        let sids = sids.ok_or_else(|| {
            Error::new(
                "LOOSESECRET",
                format!("{label} has no access list, so anyone can open it"),
            )
        })?;
        for sid in sids {
            if ![me, "S-1-5-18", "S-1-5-32-544", "S-1-3-4"].contains(sid) {
                return Err(Error::new(
                    "LOOSESECRET",
                    format!("{label} is also accessible to {sid}"),
                ));
            }
        }
    }
    Ok(())
}

// peer_link.py: def _secret_kind(path)
pub fn secret_kind(path: &str) -> Option<&'static str> {
    let name = casefold(path.rsplit('/').next().expect("basename"));
    if name == "control-token" {
        Some("token")
    } else if name.strip_suffix(".json").is_some_and(is_uuid) {
        Some("trust")
    } else {
        None
    }
}

// peer_link.py: def _case_variants(folder, canonical)
pub fn case_variants(folder: &Path, canonical: &str) -> Result<Vec<String>, Error> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.map_err(|error| Error::io(&error, folder))?,
    };
    let folded = casefold(canonical);
    let mut variants = Vec::new();
    for entry in entries {
        let file = entry.map_err(|error| Error::io(&error, folder))?;
        if let Some(name) = file.file_name().to_str() {
            if name != canonical && casefold(name) == folded {
                variants.push(name.to_owned());
            }
        }
    }
    Ok(variants)
}

// peer_link.py: def _trust_folder_genuine(folder)
pub fn trust_folder_genuine(folder: &Path) -> Result<bool, Error> {
    let parent = parent_dir(folder);
    let name = basename(folder);
    if !case_variants(parent, &name)?.is_empty() {
        return Ok(false);
    }
    match folder.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(Error::io(&error, folder)),
        Ok(info) if info.is_symlink() => return Ok(false),
        _ => {}
    }
    let (Ok(real), Ok(root)) = (folder.canonicalize(), parent.canonicalize()) else {
        return Ok(false);
    };
    Ok(real.file_name() == folder.file_name() && real.parent() == Some(root.as_path()))
}

// peer_link.py: def _quarantine_trust_record(path)
pub(super) fn quarantine_trust_record(path: &Path) -> Result<(), Error> {
    let name = basename(path);
    let now = super::wall_time() as i128;
    replace(
        path,
        &path.with_file_name(format!("{name}.quarantined-{now}")),
    )?;
    let mut folders = QUARANTINED.lock().expect("quarantine lock");
    let nodes = folders.entry(parent_dir(path).to_owned()).or_default();
    nodes.push(
        name.chars()
            .take(name.chars().count().saturating_sub(5))
            .collect(),
    );
    nodes.drain(..nodes.len().saturating_sub(16));
    Ok(())
}

// peer_link.py: def _only_me(path, is_dir)
fn basename(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

// peer_link.py: def _write_private(path, text)
fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

// peer_link.py: def _only_me(path, is_dir)
pub fn has_extended_acl(output: &str) -> bool {
    crate::python_str::splitlines(output)
        .into_iter()
        .skip(1)
        .any(|line| {
            let line = crate::python_str::lstrip(line);
            let rest = line.trim_start_matches(|c| crate::python_str::decimal_value(c).is_some());
            rest.len() < line.len() && rest.starts_with(": ")
        })
}

#[cfg(target_os = "macos")]
// peer_link.py: def _only_me(path, is_dir)
fn access_command(program: &str, arg: &str, path: &Path) -> Result<(Option<i32>, String), Error> {
    use std::process::{Command, Stdio};
    #[cfg(test)]
    if super::r6_b::DENY_LIST.get() == arg {
        return Err(Error::new("PERMISSIONERROR", "fixture"));
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::value("embedded null byte"));
    }
    let mut command = Command::new(program);
    command
        .arg(arg)
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = crate::process::BoundedChild::spawn(|| {
        agiw_posix_sys::subprocess::spawn(command, &[PathBuf::from(program)], true)
    })
    .map_err(|error| Error::io(&error, Path::new(program)))?;
    let text = program == "/bin/ls";
    let limit = if text { usize::MAX } else { 0 };
    let output = crate::jev_connection::capture_helper(
        child,
        std::time::Duration::from_secs(10),
        limit,
        limit,
    )
    .map_err(|error| {
        if error.raw_os_error().is_none() {
            return Error::os_error(crate::http::socket_code(&error), error.to_string());
        }
        let issue = os_error(&error, None, None);
        Error::os_error(issue.code(), issue.text())
    })?
    .ok_or_else(|| {
        Error::new(
            "TIMEOUTEXPIRED",
            format!(
                "Command '[{0}, {1}, {2}]' timed out after 10 seconds",
                crate::python_str::repr(program),
                crate::python_str::repr(arg),
                filename(path)
            ),
        )
    })?;
    let code = output.status.code();
    if !text {
        return Ok((code, String::new()));
    }
    let decode = |bytes: &[u8]| {
        utf8_decode(bytes).map_err(|message| Error::new("UNICODEDECODEERROR", message))
    };
    let stdout = decode(&output.stdout)?;
    decode(&output.stderr)?;
    Ok((code, universal_newlines(&stdout)))
}

// peer_link.py: def _only_me(path, is_dir)
pub(crate) fn only_me(path: &Path, is_dir: bool) -> Result<(), Error> {
    #[cfg(target_os = "macos")]
    {
        let (code, output) = access_command("/bin/ls", if is_dir { "-led" } else { "-le" }, path)?;
        if code != Some(0) {
            return Err(Error::new(
                "PERMISSIONERROR",
                format!("could not read the access list of {}", basename(path)),
            ));
        }
        if has_extended_acl(&output) {
            return Err(Error::new(
                "LOOSESECRET",
                format!(
                    "{} has an extended ACL granting other access",
                    basename(path)
                ),
            ));
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (path, is_dir);
    Ok(())
}

// peer_link.py: def _restrict_dir(directory)
fn signature(info: &Metadata) -> Signature {
    (info.ino(), info.ctime(), info.ctime_nsec())
}

// peer_link.py: def _read_private(path, secret=True)
pub(crate) fn verify_access(path: &Path, info: &Metadata) -> Result<(), Error> {
    let cache = if info.is_dir() {
        &CHECKED_DIRS
    } else {
        &VERIFIED
    };
    let mut cache = cache.lock().expect("verification lock");
    if cache.get(path) != Some(&signature(info)) {
        only_me(path, info.is_dir())?;
        cache.insert(path.to_owned(), signature(info));
    }
    Ok(())
}

// peer_link.py: def _restrict_dir(directory)
pub fn restrict_dir(directory: &Path) -> Result<(), Error> {
    fs::create_dir_all(directory).map_err(|error| Error::io(&error, directory))?;
    let metadata = || {
        directory
            .symlink_metadata()
            .map_err(|error| Error::io(&error, directory))
    };
    let info = metadata()?;
    if !info.is_dir() {
        return Err(Error::new(
            "PERMISSIONERROR",
            format!("{} is not a plain folder", directory.display()),
        ));
    }
    let mut cache = VERIFIED.lock().expect("verification lock");
    if cache.get(directory) == Some(&signature(&info)) {
        return Ok(());
    }
    if info.uid() != agiw_posix_sys::getuid() {
        return Err(Error::new(
            "PERMISSIONERROR",
            format!("{} belongs to another user", directory.display()),
        ));
    }
    fs::set_permissions(directory, Permissions::from_mode(0o700))
        .map_err(|error| Error::io(&error, directory))?;
    #[cfg(target_os = "macos")]
    {
        access_command("/bin/chmod", "-N", directory)?;
        only_me(directory, true)?;
    }
    cache.insert(directory.to_owned(), signature(&metadata()?));
    Ok(())
}

// peer_link.py: def _write_private(path, text)
fn replace(from: &Path, to: &Path) -> Result<(), Error> {
    fs::rename(from, to).map_err(|error| {
        if error.raw_os_error().is_none() {
            return Error::io(&error, to);
        }
        let issue = os_error(&error, Some(filename(from)), Some(filename(to)));
        Error::new(issue.code(), issue.text())
    })
}

// peer_link.py: def _write_private(path, text)
pub fn write_private(path: &Path, text: &str) -> Result<(), Error> {
    write_private_with(path, text, agiw_posix_sys::peer_feed::finish_write, only_me)
}

// peer_link.py: def _write_private(path, text)
pub(super) fn write_private_with(
    path: &Path,
    text: &str,
    close: impl FnOnce(File) -> std::io::Result<()>,
    check: impl FnOnce(&Path, bool) -> Result<(), Error>,
) -> Result<(), Error> {
    restrict_dir(parent_dir(path))?;
    let temp = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        basename(path),
        std::process::id(),
        super::random_hex::<4>()?
    ));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| Error::io(&error, &temp))?;
    let written = file
        .write_all(text.as_bytes())
        .map_err(|error| Error::io(&error, &temp));
    let installed = close(file)
        .map_err(|error| {
            let (code, message) = crate::mem_guard_common::io_error_parts(&error, None);
            Error::new(code, message)
        })
        .and(written)
        .and_then(|()| check(&temp, false))
        .and_then(|()| replace(&temp, path));
    if installed.is_err() {
        let _ = fs::remove_file(temp);
    }
    installed
}

// peer_link.py: def _read_private(path, secret=True)
pub fn read_private(path: &Path, secret: bool) -> Result<String, Error> {
    let io = |error| Error::io(&error, path);
    let file = File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(io)?;
    let info = file.metadata().map_err(io)?;
    if !info.is_file() {
        return Err(Error::new(
            "PERMISSIONERROR",
            format!("{} is not a regular file", basename(path)),
        ));
    }
    if info.uid() != agiw_posix_sys::getuid() {
        return Err(Error::new(
            "LOOSESECRET",
            format!("{} belongs to another user", basename(path)),
        ));
    }
    if secret {
        if info.mode() & 0o077 != 0 {
            return Err(Error::new(
                "LOOSESECRET",
                format!("{} was readable by other users", basename(path)),
            ));
        }
        verify_access(path, &info)?;
    }
    read_private_text(file, path)
}

// CPython 3.13, Modules/_io/textio.c: textiowrapper_read_chunk(self, size_hint)
pub(crate) fn read_private_text(file: File, path: &Path) -> Result<String, Error> {
    let mut file = file.try_clone().map_err(|e| {
        let (code, message) = crate::mem_guard_common::io_error_parts(&e, None);
        Error::os_error(code, message)
    })?;
    let mut bytes = Vec::new();
    let mut text = String::new();
    let mut pending_cr = false;
    let mut remaining = MAX_STATUS_BYTES;
    let mut size_hint = remaining;
    loop {
        let pending = bytes.len();
        bytes.resize(pending + size_hint.max(8192), 0);
        let read = loop {
            match file.read(&mut bytes[pending..]) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::io(&error, path)),
                Ok(n) => break n,
            }
        };
        bytes.truncate(pending + read);
        let mut end = bytes.len();
        if read != 0 {
            if let Err(error) = std::str::from_utf8(&bytes) {
                let tail = &bytes[error.valid_up_to()..];
                if error.error_len().is_none() || matches!(tail, [0xed, 0xa0..=0xbf]) {
                    end = error.valid_up_to();
                }
            }
        }
        let mut chunk = utf8_decode(&bytes[..end])
            .map_err(|message| Error::new("UNICODEDECODEERROR", message))?;
        bytes.drain(..end);
        if pending_cr {
            chunk.insert(0, '\r');
        }
        pending_cr = read != 0 && chunk.ends_with('\r');
        if pending_cr {
            chunk.pop();
        }
        let chunk = universal_newlines(&chunk);
        let count = chunk.chars().count();
        text.extend(chunk.chars().take(remaining));
        if read == 0 || count >= remaining {
            return Ok(text);
        }
        remaining -= count;
        size_hint = if count == 0 || count >= read {
            remaining
        } else {
            (read as f64 / count as f64 * remaining as f64) as usize
        };
    }
}

// peer_link.py: def strict_json(raw)
fn private_json(text: &str) -> Result<Value, Error> {
    json::decode_with_hooks(text, json::LOADS_UNIQUE_FINITE, 0).map_err(super::json_error)
}

// peer_link.py: def _read_identity(path)
fn read_identity(path: &Path) -> Result<(String, String), Error> {
    let damaged = |kind: &str| {
        Error::new(
            "IDENTITYDAMAGED",
            format!(
                "{} is unreadable ({kind}); run `agiw restore-identity`",
                basename(path)
            ),
        )
    };
    let text = read_private(path, false).map_err(|error| match error.code {
        "FILENOTFOUNDERROR" => error,
        "LOOSESECRET" => damaged("LooseSecret"),
        "PERMISSIONERROR" => damaged("PermissionError"),
        "NOTADIRECTORYERROR" => damaged("NotADirectoryError"),
        "UNICODEDECODEERROR" => damaged("UnicodeDecodeError"),
        "VALUEERROR" => damaged("ValueError"),
        _ => damaged("OSError"),
    })?;
    if text.starts_with('\u{feff}') {
        return Err(damaged("JSONDecodeError"));
    }
    let parsed = private_json(&text).map_err(|error| match error.code {
        "JSONDECODEERROR" => damaged("JSONDecodeError"),
        "VALUEERROR" => damaged("ValueError"),
        _ => error,
    })?;
    if !matches!(parsed, Value::Object(_)) {
        return Err(damaged("AttributeError"));
    }
    match parsed.get("nodeUuid").and_then(Value::as_str) {
        Some(uuid) if is_uuid(uuid) => Ok((uuid.to_owned(), text)),
        _ => Err(Error::new(
            "IDENTITYDAMAGED",
            format!(
                "{} holds no node UUID; run `agiw restore-identity`",
                basename(path)
            ),
        )),
    }
}

// peer_link.py: def _identity_or_none(path)
fn identity_or_none(path: &Path) -> Result<Option<(String, String)>, Error> {
    match read_identity(path) {
        Err(error) if error.code == "FILENOTFOUNDERROR" => Ok(None),
        result => result.map(Some),
    }
}

// peer_link.py: def _identity_or_damaged(path)
pub(super) fn identity_or_damaged(path: &Path) -> Result<Option<(String, String)>, Error> {
    match identity_or_none(path) {
        Err(error) if error.code == "IDENTITYDAMAGED" => Ok(None),
        result => result,
    }
}

// peer_link.py: def load_identity(state_dir)
fn uuid4() -> Result<String, Error> {
    let mut bytes = super::random_bytes::<16>()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let raw = hex(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &raw[..8],
        &raw[8..12],
        &raw[12..16],
        &raw[16..20],
        &raw[20..]
    ))
}

// peer_link.py: def load_identity(state_dir)
fn milliseconds() -> Value {
    Value::integer((super::wall_time() * 1000.) as i128)
}

// peer_link.py: def load_identity(state_dir)
fn mismatch() -> Error {
    Error::new(
        "IDENTITYDAMAGED",
        format!("{IDENTITY_FILE} and {IDENTITY_BACKUP} name different nodes; nothing was changed"),
    )
}

// peer_link.py: def load_identity(state_dir)
pub fn load_identity(state_dir: &Path) -> Result<String, Error> {
    let _guard = STORAGE_LOCK.lock().expect("storage lock");
    let main = state_dir.join(IDENTITY_FILE);
    let copy = state_dir.join(IDENTITY_BACKUP);
    let primary = identity_or_none(&main)?;
    let backup = identity_or_none(&copy)?;
    let (node, text) = match primary {
        Some(pair) => pair,
        None if backup.is_some() => return Err(Error::new("IDENTITYDAMAGED", format!("{IDENTITY_FILE} is missing but {IDENTITY_BACKUP} exists; run `agiw restore-identity`"))),
        None => {
            let node = uuid4()?;
            let text = json::dumps(&Value::object(vec![("nodeUuid", Value::string(&node)), ("createdAt", milliseconds())]), DUMPS);
            write_private(&main, &text)?;
            (node, text)
        }
    };
    match backup {
        Some((id, _)) if id != node => return Err(mismatch()),
        None => write_private(&copy, &text)?,
        _ => {}
    }
    Ok(node)
}

// peer_link.py: def restore_identity(state_dir)
pub fn restore_identity(state_dir: &Path) -> Result<String, Error> {
    let _guard = STORAGE_LOCK.lock().expect("storage lock");
    let main = state_dir.join(IDENTITY_FILE);
    let copy = state_dir.join(IDENTITY_BACKUP);
    match (identity_or_damaged(&main)?, identity_or_damaged(&copy)?) {
        (None, None) => Err(Error::new("IDENTITYDAMAGED", format!("neither {IDENTITY_FILE} nor {IDENTITY_BACKUP} holds a node UUID; nothing was changed"))),
        (Some((node, _)), Some((other, _))) if node != other => Err(mismatch()),
        (Some((node, _)), Some(_)) => Ok(node),
        (Some((node, text)), None) => {
            write_private(&copy, &text)?;
            Ok(node)
        }
        (None, Some((node, text))) => {
            write_private(&main, &text)?;
            Ok(node)
        }
    }
}

// peer_link.py: def load_control_token(state_dir)
fn unlink(path: &Path) -> Result<bool, Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::io(&error, path)),
    }
}

// peer_link.py: def load_control_token(state_dir)
fn clear_case_variants(dir: &Path, name: &str) -> Result<(), Error> {
    for variant in case_variants(dir, name)? {
        unlink(&dir.join(variant))?;
    }
    Ok(())
}

// peer_link.py: def load_control_token(state_dir)
pub fn load_control_token(state_dir: &Path) -> Result<String, Error> {
    let _guard = STORAGE_LOCK.lock().expect("storage lock");
    restrict_dir(state_dir)?;
    let path = state_dir.join("control-token");
    clear_case_variants(state_dir, "control-token")?;
    match read_private(&path, true) {
        Ok(text) if super::lower_hex(strip(&text), 64) => return Ok(strip(&text).to_owned()),
        Err(error) if error.code == "TIMEOUTEXPIRED" => return Err(error),
        Err(error) if error.code != "FILENOTFOUNDERROR" => {
            unlink(&path)?;
        }
        _ => {}
    }
    let value = super::random_hex::<32>()?;
    write_private(&path, &format!("{value}\n"))?;
    Ok(value)
}

#[derive(Clone)]
pub struct Pin {
    pub node: String,
    pub name: json::PyStr,
    pub host: String,
    pub key: [u8; 32],
    pub record: Value,
}

// peer_link.py: def _load(self)
fn link_bytes(text: &str) -> Option<[u8; 32]> {
    let mut output = [0; 32];
    let mut bytes = text.bytes().peekable();
    let whitespace = |byte: &u8| matches!(byte, b' ' | b'\t'..=b'\r');
    for slot in &mut output {
        while bytes.peek().is_some_and(whitespace) {
            bytes.next();
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        *slot = (high * 16 + low) as u8;
    }
    bytes.all(|byte| whitespace(&byte)).then_some(output)
}

// peer_link.py: def _load(self)
fn read_pin(path: &Path) -> Result<Option<Pin>, Error> {
    let name = basename(path);
    if casefold(&name) != name && secret_kind(&name) == Some("trust") {
        let _ = quarantine_trust_record(path);
        return Ok(None);
    }
    let text = match read_private(path, true) {
        Err(error) if error.code == "LOOSESECRET" => {
            let _ = quarantine_trust_record(path);
            return Ok(None);
        }
        Err(_) => return Ok(None),
        Ok(text) => text,
    };
    match private_json(&text) {
        Err(error) if matches!(error.code, "JSONDECODEERROR" | "VALUEERROR") => Ok(None),
        Err(error) => Err(error),
        Ok(record) => Ok(parse_pin(path, record)),
    }
}

// peer_link.py: def _load(self)
fn parse_pin(path: &Path, record: Value) -> Option<Pin> {
    let node = path.file_stem()?.to_str()?;
    if !is_uuid(node) || super::text(&record, "nodeUuid") != Some(node) {
        return None;
    }
    let host = super::text(&record, "host").filter(|label| HOST_KINDS.contains(label))?;
    Some(Pin {
        node: node.to_owned(),
        name: record
            .get("name")
            .and_then(Value::as_pystr)
            .cloned()
            .unwrap_or_default(),
        host: host.to_owned(),
        key: link_bytes(super::text(&record, "linkKey")?)?,
        record,
    })
}

#[derive(Clone)]
// peer_link.py: class TrustStore
pub struct TrustStore {
    pub dir: PathBuf,
}

impl TrustStore {
    // peer_link.py: def __init__(self, state_dir)
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("trusted"),
        }
    }

    // peer_link.py: def quarantined(self)
    pub fn quarantined(&self) -> Vec<String> {
        QUARANTINED
            .lock()
            .expect("quarantine lock")
            .get(&self.dir)
            .cloned()
            .unwrap_or_default()
    }

    // peer_link.py: def load(self)
    pub fn load(&self) -> Result<BTreeMap<String, Pin>, Error> {
        let _guard = STORAGE_LOCK.lock().expect("storage lock");
        self.load_locked()
    }

    // peer_link.py: def _load(self)
    fn load_locked(&self) -> Result<BTreeMap<String, Pin>, Error> {
        let mut pins = BTreeMap::new();
        if self.dir.symlink_metadata().is_err()
            || !trust_folder_genuine(&self.dir)?
            || restrict_dir(&self.dir).is_err()
        {
            return Ok(pins);
        }
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Ok(pins);
        };
        let mut files = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else { return Ok(pins) };
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| casefold(name).ends_with(".json"))
            {
                files.push(entry.path());
            }
        }
        files.sort_unstable();
        for path in files {
            if let Some(pin) = read_pin(&path)? {
                pins.insert(pin.node.clone(), pin);
            }
        }
        Ok(pins)
    }

    // peer_link.py: def pin(self, node, name, host, key)
    fn record_path(&self, node: &str) -> Result<PathBuf, Error> {
        if node.contains('/') {
            return Err(Error::value("invalid node UUID"));
        }
        Ok(self.dir.join(format!("{node}.json")))
    }

    // peer_link.py: def pin(self, node, name, host, key)
    pub fn pin(
        &self,
        node: &str,
        name: impl Into<json::PyStr>,
        host: &str,
        key: &[u8],
    ) -> Result<(), Error> {
        let _guard = STORAGE_LOCK.lock().expect("storage lock");
        let path = self.record_path(node)?;
        if !trust_folder_genuine(&self.dir)? {
            return Err(Error::new("PERMISSIONERROR", "the pairing folder is not the one this program made (a differently cased, aliased or linked 'trusted'); remove it, then pair again"));
        }
        restrict_dir(&self.dir)?;
        if !trust_folder_genuine(&self.dir)? {
            return Err(Error::new(
                "PERMISSIONERROR",
                "the pairing folder changed while it was being checked; pair again",
            ));
        }
        clear_case_variants(&self.dir, &basename(&path))?;
        if path.exists()
            && self
                .load_locked()?
                .get(node)
                .is_some_and(|old| !compare_digest(&old.key, key))
        {
            return Err(Error::new(
                "PERMISSIONERROR",
                "this machine is already paired with a different key; unpair it first",
            ));
        }
        let record = Value::object(vec![
            ("nodeUuid", Value::string(node)),
            ("name", Value::String(json::text::take(&name.into(), 64))),
            ("host", Value::string(host)),
            ("linkKey", Value::string(hex(key))),
            ("pinnedAt", milliseconds()),
        ]);
        write_private(&path, &json::dumps(&record, DUMPS))?;
        if let Some(nodes) = QUARANTINED
            .lock()
            .expect("quarantine lock")
            .get_mut(&self.dir)
        {
            nodes.retain(|peer| !peer.eq_ignore_ascii_case(node));
        }
        Ok(())
    }

    // peer_link.py: def remove(self, node)
    pub fn remove(&self, node: &str) -> Result<bool, Error> {
        let _guard = STORAGE_LOCK.lock().expect("storage lock");
        unlink(&self.record_path(node)?)
    }
}

// peer_link.py: def write_snapshot(path)
pub fn write_snapshot(path: &Path, doc: &Value) -> Result<(), Error> {
    match write_private(path, &json::dumps(doc, json::DUMPS_INDENT_1)) {
        Err(error) if matches!(error.code, "TIMEOUTEXPIRED" | "VALUEERROR") => Err(error),
        _ => Ok(()),
    }
}
