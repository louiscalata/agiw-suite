mod registry;

use crate::eci_fast_check::{
    fields, unique_object,
    values::{at, s},
};
use crate::eci_job_routes::{ReadOnlyRoutes, STATUS_PATH};
use crate::eci_jobs::{
    adapter_runner, job_path, sample_set_id, valid_path, DatasetSink, Engine, EngineOptions,
    JobError, Policy,
};
use crate::json::{self, Value};
use crate::posix_path;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const MAX_CONFIG_BYTES: usize = 65536;
pub const MAX_SAMPLE_SETS: usize = 8;
pub const MAX_SAMPLE_FILES: usize = 16;
pub const MAX_TARGETS: usize = 64;
pub const MAX_PATH_CHARS: usize = 1024;
const FIELDS: &str =
    "state_dir dataset_dir sample_sets allowed_targets max_wall_budget_s default_wall_budget_s";
pub const UNREADABLE: &str = "The check-job configuration cannot be read safely.";
pub const INVALID: &str = "The check-job configuration is not valid.";
pub const ENGINE_FAILED: &str = "The check-job engine cannot be opened.";

pub type ConfigError = JobError;
pub type Registry = Arc<dyn Fn() -> Value + Send + Sync>;

// eci_job_host.py: def _unique(pairs)
pub fn unique(pairs: &[(String, Value)]) -> Result<Value, JobError> {
    unique_object(pairs).map_err(|_| JobError::new("ValueError", "duplicate key"))
}

// eci_job_host.py: def _reject_constant(name)
pub fn reject_constant(_name: &str) -> Result<Value, JobError> {
    Err(JobError::new("ValueError", "non-finite number"))
}

// eci_job_host.py: def _read_bytes(path)
fn owned_file(path: &Path) -> Result<Vec<u8>, ConfigError> {
    let unreadable = || ConfigError::new("ConfigError", UNREADABLE);
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ConfigError::new(
            "ValueError",
            "open: embedded null character in path",
        ));
    }
    let file = File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path.components().collect::<PathBuf>())
        .map_err(|_| unreadable())?;
    let info = file.metadata().map_err(|_| unreadable())?;
    if !info.is_file()
        || info.uid() != agiw_posix_sys::getuid()
        || info.mode() & 0o022 != 0
        || info.len() > MAX_CONFIG_BYTES as u64
    {
        return Err(unreadable());
    }
    let mut raw = Vec::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| unreadable())?;
    if raw.len() > MAX_CONFIG_BYTES {
        return Err(unreadable());
    }
    Ok(raw)
}

// eci_job_host.py: def _read_bytes(path)
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, ConfigError> {
    if !valid_path(path) {
        return Err(ConfigError::new("ConfigError", UNREADABLE));
    }
    owned_file(path)
}

// eci_job_host.py: def read_config(path)
fn invalid() -> ConfigError {
    ConfigError::new("ConfigError", INVALID)
}

// eci_job_host.py: def _directory(value)
pub fn directory(value: &Value) -> Result<&json::PyStr, ConfigError> {
    match value {
        Value::String(path)
            if json::text::codepoints(path).count() <= MAX_PATH_CHARS
                && path.starts_with("/")
                && !path.split('/').any(|part| part == "..") =>
        {
            Ok(path)
        }
        _ => Err(invalid()),
    }
}

// eci_job_host.py: def read_config(path)
fn document(raw: &[u8]) -> Result<Value, ConfigError> {
    if !crate::eci_fast_check_adapter::within_depth(raw, 6) {
        return Err(invalid());
    }
    json::decode(
        std::str::from_utf8(raw).map_err(|_| invalid())?,
        json::LOADS_UNIQUE_FINITE,
    )
    .map_err(|_| invalid())
}

// eci_job_host.py: def read_config(path)
fn distinct_strings(value: &Value, limit: usize) -> Result<&[Value], ConfigError> {
    let Value::Array(values) = value else {
        return Err(invalid());
    };
    let mut seen = BTreeSet::new();
    if values.len() > limit
        || !values
            .iter()
            .all(|v| matches!(v, Value::String(key) if seen.insert(key)))
    {
        return Err(invalid());
    }
    Ok(values)
}

// eci_job_host.py: def read_config(path)
fn validated(path: &Path) -> Result<(Value, Policy), ConfigError> {
    let value = document(&read_bytes(path)?)?;
    fields(&value, FIELDS).map_err(|_| invalid())?;
    let state = directory(at(&value, "state_dir"))?;
    let dataset = directory(at(&value, "dataset_dir"))?;
    if posix_path::pure_text(state) == posix_path::pure_text(dataset) {
        return Err(invalid());
    }
    let Value::Object(sets) = at(&value, "sample_sets") else {
        return Err(invalid());
    };
    if !(1..=MAX_SAMPLE_SETS).contains(&sets.len()) {
        return Err(invalid());
    }
    for (name, files) in sets {
        let files = distinct_strings(files, MAX_SAMPLE_FILES)?;
        if !name.as_str().is_some_and(sample_set_id) || files.is_empty() {
            return Err(invalid());
        }
        for file in files {
            directory(file)?;
        }
    }
    let targets = at(&value, "allowed_targets");
    distinct_strings(targets, MAX_TARGETS)?;
    let max = at(&value, "max_wall_budget_s");
    let default = at(&value, "default_wall_budget_s");
    if !matches!((max, default), (Value::String(_), Value::String(_))) {
        return Err(invalid());
    }
    let policy = Policy::new(targets, max, default).map_err(|_| invalid())?;
    Ok((value, policy))
}

// eci_job_host.py: def read_config(path)
pub fn read_config(path: &Path) -> Result<Value, ConfigError> {
    validated(path).map(|(config, _)| config)
}

// eci_job_host.py: def _registry_targets(registry)
pub fn registry_targets(registry: Registry) -> impl Fn() -> Result<Value, JobError> {
    move || registry::lane_targets(&registry())
}

pub struct Unavailable {
    pub reason: json::PyStr,
}

impl Unavailable {
    // eci_job_host.py: def __init__(self, reason)
    pub fn new(reason: impl Into<json::PyStr>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    // eci_job_host.py: def __call__(self, path, query)
    pub fn call(&self, path: &Value, _query: &Value) -> (u16, Value) {
        let mut body = Value::object(vec![("status", s("unknown")), ("reason", s(&self.reason))]);
        if path == &s(STATUS_PATH) {
            body.set("owner", Value::Bool(false));
            body.set("gate", s("closed"));
            body.set("jobs", Value::Array(Vec::new()));
            body.set("active", Value::Null);
            (200, body)
        } else {
            (503, body)
        }
    }
}

pub enum Host {
    Available(ReadOnlyRoutes),
    Unavailable(Unavailable),
}

impl Host {
    // eci_job_host.py: def __init__(self, routes, engine=None)
    pub fn new(routes: Result<ReadOnlyRoutes, Unavailable>) -> Self {
        match routes {
            Ok(routes) => Self::Available(routes),
            Err(unavailable) => Self::Unavailable(unavailable),
        }
    }

    // eci_job_host.py: def __init__(self, routes, engine=None)
    pub fn engine(&self) -> Option<&Engine> {
        match self {
            Self::Available(routes) => Some(&routes.engine),
            Self::Unavailable(_) => None,
        }
    }

    // eci_job_host.py: def __init__(self, routes, engine=None)
    pub fn routes(&self, path: &Value, query: &Value) -> Result<(u16, Value), JobError> {
        match self {
            Self::Available(routes) => routes.call(path, query),
            Self::Unavailable(unavailable) => Ok(unavailable.call(path, query)),
        }
    }

    // eci_job_host.py: def close(self)
    pub fn close(&self) {
        if let Some(engine) = self.engine() {
            engine.close();
        }
    }
}

// eci_job_host.py: def open_host(path, *, registry=None)
fn configured_routes(
    config: &Value,
    policy: Policy,
    registry: Option<Registry>,
) -> Result<ReadOnlyRoutes, JobError> {
    let sink = job_path(at(config, "dataset_dir")).and_then(|path| DatasetSink::new(&path));
    let targets = registry_targets(registry.unwrap_or_else(|| Arc::new(registry::load_config)));
    let options = EngineOptions {
        policy,
        targets: Some(Arc::new(targets)),
        sample_sets: at(config, "sample_sets").clone(),
        runner: Some(Arc::new(adapter_runner)),
        sink: Some(Arc::new(move |record| {
            sink.as_ref()
                .map_err(|_| ())?
                .ingest(record)
                .map(|_| ())
                .map_err(|_| ())
        })),
        ..EngineOptions::default()
    };
    ReadOnlyRoutes::new(Engine::new(&job_path(at(config, "state_dir"))?, options)?)
}

// eci_job_host.py: def open_host(path, *, registry=None)
pub fn open_host(path: &Path, registry: Option<Registry>) -> Result<Host, JobError> {
    let routes = match validated(path) {
        Ok((config, policy)) => configured_routes(&config, policy, registry)
            .map_err(|_| Unavailable::new(ENGINE_FAILED)),
        Err(error) if error.class == "ConfigError" => Err(Unavailable::new(error.message)),
        Err(error) => return Err(error),
    };
    Ok(Host::new(routes))
}
