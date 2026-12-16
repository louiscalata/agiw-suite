use super::*;
use agiw_posix_sys::{getuid, O_NOFOLLOW, O_NONBLOCK};
use mem_guard_common::{filename, int_in, os_error};
use std::fs::{self, DirBuilder, OpenOptions, Permissions, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

#[cfg(test)]
#[path = "../../tests/auto_unload_parity/file_races.rs"]
mod file_races;

const SAFE_OPEN: i32 = O_NOFOLLOW | O_NONBLOCK;
const CONFIG_KEYS: [&str; 5] = [
    "enabled",
    "idleMinutes",
    "tightIdleMinutes",
    "protect",
    "maxPerHour",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
    pub idle_minutes: i128,
    pub tight_idle_minutes: i128,
    pub protect: Vec<String>,
    pub max_per_hour: i128,
}

impl Default for Config {
    // auto_unload.py: def validate_config(value)
    fn default() -> Self {
        Self {
            enabled: false,
            idle_minutes: 20,
            tight_idle_minutes: 5,
            protect: Vec::new(),
            max_per_hour: 6,
        }
    }
}

impl Config {
    // auto_unload.py: def validate_config(value)
    pub fn value(&self) -> Value {
        Value::object(vec![
            ("enabled", Value::Bool(self.enabled)),
            ("idleMinutes", Value::integer(self.idle_minutes)),
            ("tightIdleMinutes", Value::integer(self.tight_idle_minutes)),
            (
                "protect",
                Value::Array(self.protect.iter().cloned().map(Value::String).collect()),
            ),
            ("maxPerHour", Value::integer(self.max_per_hour)),
        ])
    }
}

type StringOrigins = HashMap<String, Vec<(usize, u32)>>;

struct Decoded {
    value: Value,
    origins: StringOrigins,
    collision: bool,
}

// auto_unload.py: def _strict_json(raw)
pub fn strict_json(raw: &[u8]) -> Result<Value, Error> {
    let decoded = decode_strict(raw)?;
    if decoded.collision {
        return Err(Error::invalid("distinct JSON strings decode identically"));
    }
    Ok(decoded.value)
}

// auto_unload.py: def _strict_json(raw)
fn decode_strict(raw: &[u8]) -> Result<Decoded, Error> {
    let text = python_str::utf8_decode(raw).map_err(|message| Error {
        code: "UNICODEDECODEERROR",
        message,
    })?;
    let mut origins = HashMap::new();
    let mut collision = false;
    let mut observe = |decoded: &str, lone: &[(usize, u32)]| {
        let previous = origins
            .entry(decoded.to_owned())
            .or_insert_with(|| lone.to_vec());
        collision |= previous != lone;
    };
    let value =
        json::decode_with_replacements(&text, json::LOADS_UNIQUE_FINITE, Some(&mut observe))
            .map_err(|(code, reason, at)| {
                if code == "OBJECT_PAIRS_HOOK" {
                    return Error::invalid("duplicate key");
                }
                if code == "JSONDECODEERROR" && reason == "Expecting value" {
                    let rest: String = text.chars().skip(at).take(9).collect();
                    if ["NaN", "Infinity", "-Infinity"]
                        .iter()
                        .any(|name| rest.starts_with(name))
                    {
                        return Error::invalid("non-finite number");
                    }
                }
                let message = json::loads_with_message(&text).expect_err("JSON decoding failed");
                Error { code, message }
            })?;
    Ok(Decoded {
        value,
        origins,
        collision,
    })
}

// auto_unload.py: def validate_config(value)
pub fn validate_config(value: &Value) -> Result<Config, Error> {
    let Value::Object(items) = value else {
        return Err(Error::invalid("config must be a JSON object"));
    };
    if let Some(key) = items
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| !CONFIG_KEYS.contains(key))
        .min()
    {
        return Err(Error::invalid(format!(
            "unknown key {}",
            python_str::repr(&key.chars().take(40).collect::<String>())
        )));
    }
    let mut config = Config::default();
    if let Some(enabled) = value.get("enabled") {
        let Value::Bool(enabled) = enabled else {
            return Err(Error::invalid("enabled must be true or false"));
        };
        config.enabled = *enabled;
    }
    for (key, slot, low, high) in [
        ("idleMinutes", &mut config.idle_minutes, 5, 240),
        ("tightIdleMinutes", &mut config.tight_idle_minutes, 1, 60),
        ("maxPerHour", &mut config.max_per_hour, 1, 60),
    ] {
        if let Some(item) = value.get(key) {
            *slot = int_in(Some(item), low, high).ok_or_else(|| {
                Error::invalid(format!("{key} must be a whole number from {low} to {high}"))
            })?;
        }
    }
    if let Some(items) = value.get("protect") {
        let invalid = || {
            Error::invalid(format!(
                "protect must be a list of at most {PROTECT_MAX} exact model ids"
            ))
        };
        let items = array(items)
            .filter(|items| items.len() <= PROTECT_MAX)
            .ok_or_else(invalid)?;
        let mut seen = HashSet::new();
        for item in items {
            let id = model_id(item).ok_or_else(invalid)?;
            if seen.insert(id) {
                config.protect.push(id.to_owned());
            }
        }
    }
    Ok(config)
}

// auto_unload.py: def read_config(path)
fn check_path(path: &Path, operation: &str) -> Result<(), Error> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::invalid(format!(
            "{operation}: embedded null character in path"
        )));
    }
    Ok(())
}

// auto_unload.py: def read_config(path)
fn open_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(SAFE_OPEN)
        .open(path)
}

// auto_unload.py: def read_config(path)
pub fn read_config(path: &Path) -> Result<(Config, Option<String>), Error> {
    check_path(path, "open")?;
    let invalid = |reason: &str| Ok((Config::default(), Some(reason.into())));
    let mut file = match open_read(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Config::default(), None)),
        Err(_) => return invalid("config unreadable or a symlink"),
    };
    let Ok(info) = file.metadata() else {
        return invalid("config unreadable");
    };
    if !info.is_file() {
        return invalid("config is not a regular file");
    }
    if info.uid() != getuid() {
        return invalid("config is not owned by this user");
    }
    if info.mode() & 0o022 != 0 {
        return invalid("config is writable by other users");
    }
    let too_large = || invalid(&format!("config is larger than {CONFIG_MAX_BYTES} bytes"));
    if info.len() > CONFIG_MAX_BYTES as u64 {
        return too_large();
    }
    let mut buf = [0; CONFIG_MAX_BYTES + 1];
    let Ok(len) = file.read(&mut buf) else {
        return invalid("config unreadable");
    };
    if len > CONFIG_MAX_BYTES {
        return too_large();
    }
    let Ok(value) = strict_json(&buf[..len]) else {
        return invalid("config is not valid JSON with unique keys");
    };
    match validate_config(&value) {
        Ok(config) => Ok((config, None)),
        Err(error) => invalid(&error.message),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Signature {
    Missing,
    Error,
    File(u64, i128, u64, u32, u32),
}

// auto_unload.py: def _config_signature(path)
pub fn config_signature(path: &Path) -> Result<Signature, Error> {
    check_path(path, "lstat")?;
    Ok(match fs::symlink_metadata(path) {
        Ok(info) => Signature::File(
            info.ino(),
            i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec()),
            info.len(),
            info.mode(),
            info.uid(),
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Signature::Missing,
        Err(_) => Signature::Error,
    })
}

// auto_unload.py: def _private_dir(directory)
pub(super) fn os_class(code: &str) -> &'static str {
    match code {
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "PERMISSIONERROR" => "PermissionError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "FILEEXISTSERROR" => "FileExistsError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "BLOCKINGIOERROR" => "BlockingIOError",
        "TIMEOUTERROR" => "TimeoutError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
        "CONNECTIONRESETERROR" => "ConnectionResetError",
        "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
        "OSERROR" => "OSError",
        _ => panic!("unexpected refusal {code}"),
    }
}

// auto_unload.py: def _write_config(self, config)
fn io_error(error: io::Error, path: Option<&Path>, target: Option<&Path>) -> Error {
    let error = os_error(&error, path.map(filename), target.map(filename));
    Error {
        code: error.code(),
        message: error.text(),
    }
}

// auto_unload.py: def _private_dir(directory)
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// auto_unload.py: def _private_dir(directory)
fn mkdir(directory: &Path) -> Result<(), Error> {
    check_path(directory, "mkdir")?;
    match DirBuilder::new().mode(0o700).create(directory) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let ancestor = parent(directory);
            fs::create_dir_all(ancestor).map_err(|e| io_error(e, Some(ancestor), None))?;
            match DirBuilder::new().mode(0o700).create(directory) {
                Err(e) if !directory.is_dir() => Err(io_error(e, Some(directory), None)),
                _ => Ok(()),
            }
        }
        Err(e) if !directory.is_dir() => Err(io_error(e, Some(directory), None)),
        _ => Ok(()),
    }
}

// auto_unload.py: def _private_dir(directory)
pub fn private_dir(directory: &Path) -> Result<Option<String>, Error> {
    let info = match mkdir(directory).and_then(|()| {
        fs::symlink_metadata(directory).map_err(|e| io_error(e, Some(directory), None))
    }) {
        Ok(info) => info,
        Err(e) if e.code == "VALUEERROR" => return Err(e),
        Err(e) => return Ok(Some(format!("state directory unavailable ({})", e.class()))),
    };
    Ok(
        (!info.is_dir() || info.uid() != getuid() || info.mode() & 0o022 != 0)
            .then(|| "state directory is not a private directory owned by this user".into()),
    )
}

pub(super) enum OpenError {
    Path(Error),
    Problem(String),
}

// auto_unload.py: def _take_lock(self)
fn private_file(path: &Path, name: &str, options: &mut OpenOptions) -> Result<File, OpenError> {
    if let Some(problem) = private_dir(parent(path)).map_err(OpenError::Path)? {
        return Err(OpenError::Problem(problem));
    }
    check_path(path, "open").map_err(OpenError::Path)?;
    #[cfg(test)]
    file_races::swap_if_scheduled(path);
    let file = options
        .create(true)
        .mode(0o600)
        .custom_flags(SAFE_OPEN)
        .open(path)
        .map_err(|e| {
            OpenError::Problem(format!(
                "{name} cannot be opened ({})",
                os_class(crate::fleet::os_error_code(&e))
            ))
        })?;
    let invalid = || OpenError::Problem(format!("{name} is not a private regular file"));
    let info = file.metadata().map_err(|_| invalid())?;
    if !info.is_file() || info.uid() != getuid() || info.nlink() != 1 {
        return Err(invalid());
    }
    if info.mode() & 0o7777 != 0o600 {
        file.set_permissions(Permissions::from_mode(0o600))
            .map_err(|_| invalid())?;
    }
    Ok(file)
}

// auto_unload.py: def _take_lock(self)
pub(super) fn take_lock(path: &Path) -> Result<File, OpenError> {
    let file = private_file(
        path,
        "auto-unload lock",
        OpenOptions::new().read(true).write(true),
    )?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::Error(error))
            if !matches!(
                error.kind(),
                ErrorKind::WouldBlock | ErrorKind::PermissionDenied
            ) =>
        {
            Err(OpenError::Problem(format!(
                "auto-unload lock failed ({})",
                os_class(crate::fleet::os_error_code(&error))
            )))
        }
        Err(_) => Err(OpenError::Problem(
            "another Monitor owns auto-unload".into(),
        )),
    }
}

// auto_unload.py: def _write_config(self, config)
fn replace(path: &Path, temp: &Path, data: &[u8]) -> Result<(), Error> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(temp)
        .map_err(|e| io_error(e, Some(temp), None))?;
    let result = file
        .write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(e, None, None));
    drop(file);
    let result = result
        .and_then(|()| fs::rename(temp, path).map_err(|e| io_error(e, Some(temp), Some(path))));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

// auto_unload.py: def _write_config(self, config)
fn temp_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().expect("file path"));
    name.push(format!(".{}.{suffix}.tmp", std::process::id()));
    path.with_file_name(name)
}

// auto_unload.py: def _write_config(self, config)
pub(super) fn write_config(path: &Path, config: &Value) -> Result<(), Error> {
    mkdir(parent(path))?;
    check_path(path, "open")?;
    let temp = temp_path(path, &format!("{:?}", std::thread::current().id()));
    let mut payload = json::dumps(
        config,
        json::Dumps {
            indent: Some(2),
            sort_keys: true,
            separators: json::INDENTED,
        },
    );
    payload.push('\n');
    replace(path, &temp, payload.as_bytes())
}

impl Engine {
    // auto_unload.py: def _reload_config(self)
    pub(super) fn reload_config(&mut self) -> Result<(), Error> {
        let signature = config_signature(&self.options.config_path)?;
        if self.config_sig.as_ref() != Some(&signature) {
            #[cfg(test)]
            file_races::swap_if_scheduled(&self.options.config_path);
            (self.config, self.config_error) = read_config(&self.options.config_path)?;
            self.config_sig = Some(signature);
        }
        Ok(())
    }

    // auto_unload.py: def _open_journal(self)
    pub(super) fn open_journal(&mut self) -> Result<Option<File>, Error> {
        match private_file(
            &self.options.journal_path,
            "journal",
            OpenOptions::new().append(true),
        ) {
            Ok(file) => {
                self.journal_error = None;
                Ok(Some(file))
            }
            Err(OpenError::Path(error)) => Err(error),
            Err(OpenError::Problem(error)) => {
                self.journal_error = Some(error);
                Ok(None)
            }
        }
    }

    // auto_unload.py: def _append(self, fd, rows, prefix=b"")
    fn append<'a>(
        &mut self,
        mut file: File,
        rows: impl IntoIterator<Item = &'a Value>,
        prefix: &[u8],
    ) -> bool {
        let mut data = prefix.to_vec();
        for row in rows {
            if !mem_guard_common::finite(row) {
                self.journal_error = Some("journal write failed (ValueError)".into());
                return false;
            }
            data.extend_from_slice(json::dumps(row, json::DUMPS_COMPACT_SORTED).as_bytes());
            data.push(b'\n');
        }
        let result = file
            .write_all(&data)
            .and_then(|()| file.sync_all())
            .and_then(|()| file.metadata());
        drop(file);
        match result {
            Err(e) => {
                self.journal_error = Some(format!(
                    "journal write failed ({})",
                    os_class(crate::fleet::os_error_code(&e))
                ));
                false
            }
            Ok(info) => {
                if info.len() > self.options.journal_cap as u64 {
                    self.compact();
                }
                true
            }
        }
    }

    // auto_unload.py: def _record(self, row, fd=None)
    pub(super) fn record(&mut self, row: Value, file: Option<File>) -> Result<(), Error> {
        let file = match file {
            Some(file) => Some(file),
            None => self.open_journal()?,
        };
        if !file.is_some_and(|file| self.append(file, [&row], b"")) {
            if self.unwritten.len() == UNWRITTEN_MAX {
                self.unwritten.pop_front();
            }
            self.unwritten.push_back(row.clone());
        }
        self.remember(row);
        Ok(())
    }

    // auto_unload.py: def _record(self, row, fd=None)
    fn remember(&mut self, row: Value) {
        if self.recent.len() == RECENT_LIMIT {
            self.recent.pop_front();
        }
        self.recent.push_back(row);
    }

    // auto_unload.py: def _flush_unwritten(self)
    pub(super) fn flush_unwritten(&mut self) -> Result<(), Error> {
        if self.unwritten.is_empty() {
            return Ok(());
        }
        if let Some(file) = self.open_journal()? {
            let rows = std::mem::take(&mut self.unwritten);
            if !self.append(file, &rows, b"\n") {
                self.unwritten = rows;
            }
        }
        Ok(())
    }

    // auto_unload.py: def _compact(self)
    fn compact(&mut self) {
        let path = &self.options.journal_path;
        let temp = temp_path(path, "compact");
        let result = compact_payload(path, self.options.journal_cap)
            .and_then(|data| replace(path, &temp, &data));
        if let Err(e) = result {
            self.journal_error = Some(format!("journal compaction failed ({})", e.class()));
            let _ = fs::remove_file(&temp);
        }
    }
}

impl AutoUnloader {
    // auto_unload.py: def _seed_from_journal(self)
    pub(super) fn seed_from_journal(&self) -> Result<(), Error> {
        check_path(&self.options.journal_path, "open")?;
        let mut file = match open_read(&self.options.journal_path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => {
                self.engine.lock().expect("unloader").journal_error =
                    Some("journal is unreadable or a symlink".into());
                return Ok(());
            }
        };
        let bare = |e| io_error(e, None, None);
        let info = file.metadata().map_err(bare)?;
        if !info.is_file() {
            self.engine.lock().expect("unloader").journal_error =
                Some("journal is not a regular file".into());
            return Ok(());
        }
        file.seek(SeekFrom::Start(
            info.len().saturating_sub(JOURNAL_SEED_BYTES as u64),
        ))
        .map_err(bare)?;
        let mut data = vec![0; JOURNAL_SEED_BYTES];
        let n = file.read(&mut data).map_err(bare)?;
        drop(file);
        data.truncate(n);
        let skip = usize::from(n == JOURNAL_SEED_BYTES && data.contains(&b'\n'));
        let mono = (self.options.clock)()?;
        let wall = (self.options.now)()?;
        let mut engine = self.engine.lock().expect("unloader");
        let mut seen = StringOrigins::new();
        for line in data.split(|b| *b == b'\n').skip(skip) {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let decoded = match decode_strict(line) {
                Ok(decoded) => decoded,
                Err(e) if e.code == "RECURSIONERROR" => return Err(e),
                Err(_) => continue,
            };
            let row = decoded.value;
            if !valid_journal_row(&row)? {
                continue;
            }
            let attempt = field(&row, "attemptTs");
            let age = wall - number(attempt).expect("valid attemptTs");
            if gates::timestamp_order(attempt, field(&row, "ts")).is_eq()
                && ATTEMPT_RESULTS.contains(&string(field(&row, "result")).expect("valid result"))
                && age < HOUR_SECONDS
            {
                let at = mono - age.max(0.0);
                engine.attempts.push_back(at);
                let key = string(field(&row, "model")).expect("valid model");
                let id = string(field(&row, "instanceId")).expect("valid instance");
                for name in [id.to_owned(), format!("key:{key}")] {
                    engine
                        .cooldown
                        .entry(name)
                        .and_modify(|last| *last = last.max(at))
                        .or_insert(at);
                }
            }
            if !decoded.collision
                && decoded
                    .origins
                    .iter()
                    .all(|(key, origin)| seen.get(key).is_none_or(|previous| previous == origin))
            {
                seen.extend(decoded.origins);
                engine.remember(row);
            }
        }
        engine.attempts.make_contiguous().sort_by(f64::total_cmp);
        Ok(())
    }
}

// auto_unload.py: def _compact(self)
fn compact_payload(path: &Path, cap: usize) -> Result<Vec<u8>, Error> {
    let bare = |e| io_error(e, None, None);
    let mut file = open_read(path).map_err(bare)?;
    if !file.metadata().map_err(bare)?.is_file() {
        return Err(Error {
            code: "OSERROR",
            message: "journal is not a regular file".into(),
        });
    }
    let mut data = Vec::new();
    let mut part = vec![0; 65536];
    loop {
        let n = file.read(&mut part).map_err(bare)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&part[..n]);
        #[cfg(test)]
        file_races::swap_if_scheduled(path);
        if data.len() > cap.saturating_mul(4) {
            data.drain(..data.len() - 2 * cap);
        }
    }
    let mut budget = cap / 2;
    let mut keep = Vec::new();
    for line in data.rsplit(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        if line.len() >= budget {
            break;
        }
        keep.push(line);
        budget -= line.len() + 1;
    }
    let mut payload = Vec::with_capacity(cap / 2 - budget);
    for line in keep.into_iter().rev() {
        payload.extend_from_slice(line);
        payload.push(b'\n');
    }
    Ok(payload)
}
