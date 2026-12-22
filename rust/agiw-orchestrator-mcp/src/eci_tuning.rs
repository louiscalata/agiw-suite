use crate::eci_fast_check::{
    self as fast,
    values::{array, at, get, num, pairs, s},
};
use crate::fleet_state::equal;
use crate::inference_stats::type_name;
use crate::json::{self, Value};
use crate::{mem_guard_common, posix_path, python_str, python_sum};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

mod cli;
mod dataset;
mod ingest;
mod input;
mod normalize;
mod policy;
mod ranking;
pub use cli::*;
pub use dataset::*;
pub use ingest::*;
pub use input::*;
pub use normalize::*;
pub use policy::*;
pub use ranking::*;

pub const CLASSES: [&str; 4] = [
    "baseline_protocol",
    "pipeline_configured",
    "published_reference",
    "unclassified",
];
pub const SETTINGS: [&str; 10] = [
    "temperature",
    "max_tokens",
    "ctx",
    "n_gpu_layers",
    "reasoning_budget",
    "stop",
    "system_message",
    "n_epochs",
    "prompt_template_id",
    "scorer_id",
];
pub const IDENTITY: [&str; 4] = ["quant", "backend", "backend_version", "machine"];
pub const METRICS: [&str; 6] = [
    "latency_s",
    "tokens_per_s",
    "cost_usd",
    "memory_bytes",
    "peak_memory_bytes",
    "gpu_memory_bytes",
];
pub(crate) const INDENT: json::Dumps = json::Dumps {
    indent: Some(2),
    separators: json::INDENTED,
    sort_keys: false,
};

// eci_tuning.py: def status(data=None)
pub fn catalog(root: &Path) -> PathBuf {
    root.join("eci_tuning_catalog.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub class: &'static str,
    pub message: json::PyStr,
    fast_validation: bool,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    // eci_tuning.py: def main(argv=None)
    pub fn new(class: &'static str, message: impl Into<json::PyStr>) -> Self {
        Self {
            class,
            message: message.into(),
            fast_validation: false,
        }
    }

    // eci_tuning.py: def number(value, field, minimum=None, maximum=None)
    pub fn validation(message: impl Into<json::PyStr>) -> Self {
        Self::new("ValidationError", message)
    }

    // eci_tuning.py: def main(argv=None)
    pub fn code(&self) -> String {
        self.class.to_ascii_uppercase()
    }

    // CPython 3.13, Lib/tempfile.py: def _mkstemp_inner(dir, pre, suf, flags, output_type)
    pub(crate) fn entropy(error: std::io::Error) -> Self {
        let (_, message) = mem_guard_common::io_error_parts(&error, None);
        Self::new(crate::http::socket_class(&error), message)
    }

    // eci_tuning.py: def load(path)
    pub(crate) fn io(error: std::io::Error, path: &Path) -> Self {
        if error.raw_os_error().is_none() && path.as_os_str().as_encoded_bytes().contains(&0) {
            return Self::new("ValueError", "embedded null byte");
        }
        let error =
            mem_guard_common::os_error(&error, Some(mem_guard_common::filename(path)), None);
        let class = match error.code() {
            "FILENOTFOUNDERROR" => "FileNotFoundError",
            "PERMISSIONERROR" => "PermissionError",
            "ISADIRECTORYERROR" => "IsADirectoryError",
            "NOTADIRECTORYERROR" => "NotADirectoryError",
            "FILEEXISTSERROR" => "FileExistsError",
            "INTERRUPTEDERROR" => "InterruptedError",
            "BLOCKINGIOERROR" => "BlockingIOError",
            "TIMEOUTERROR" => "TimeoutError",
            "BROKENPIPEERROR" => "BrokenPipeError",
            "OSERROR" => "OSError",
            code => panic!("unexpected file error {code}"),
        };
        Self::new(class, error.text())
    }

    // eci_tuning.py: def _dataset_failure(error)
    fn is_os_error(&self) -> bool {
        matches!(
            self.class,
            "FileNotFoundError"
                | "PermissionError"
                | "IsADirectoryError"
                | "NotADirectoryError"
                | "FileExistsError"
                | "InterruptedError"
                | "BlockingIOError"
                | "TimeoutError"
                | "BrokenPipeError"
                | "OSError"
        )
    }
}

impl std::fmt::Display for Error {
    // eci_tuning.py: def main(argv=None)
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&python_str::fs_text(&self.message, None))
    }
}

impl std::error::Error for Error {}

impl From<fast::ValidationError> for Error {
    // eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
    fn from(error: fast::ValidationError) -> Self {
        let class = match error.code() {
            "VALIDATIONERROR" => "ValidationError",
            "ATTRIBUTEERROR" => "AttributeError",
            "RECURSIONERROR" => "RecursionError",
            "JSONDECODEERROR" => "JSONDecodeError",
            "OVERFLOWERROR" => "OverflowError",
            "TYPEERROR" => "TypeError",
            "VALUEERROR" => "ValueError",
            "UNICODEDECODEERROR" => "UnicodeDecodeError",
            other => crate::service::os_error_class(other)
                .unwrap_or_else(|| panic!("unexpected fast-check error {other}")),
        };
        Self {
            class,
            message: error.0.into(),
            fast_validation: class == "ValidationError",
        }
    }
}

impl From<python_sum::FloatError> for Error {
    // eci_tuning.py: def performance(rows, items, metric)
    fn from(error: python_sum::FloatError) -> Self {
        fast::ValidationError::from(error).into()
    }
}

// eci_tuning.py: def comparability(row, hint=None)
fn py_str(value: &Value) -> json::PyStr {
    mem_guard_common::py_unicode(Some(value))
}

// eci_tuning.py: def validate_manifest(manifest)
fn mapping(value: &Value) -> Result<&Value> {
    if matches!(value, Value::Object(_)) {
        Ok(value)
    } else {
        Err(Error::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(value)),
        ))
    }
}

// eci_tuning.py: def rank(data)
pub(crate) fn required<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    match value {
        Value::Object(_) => value
            .get(key)
            .ok_or_else(|| Error::new("KeyError", python_str::repr(key))),
        Value::Array(_) => Err(Error::new(
            "TypeError",
            "list indices must be integers or slices, not str",
        )),
        Value::String(_) => Err(Error::new(
            "TypeError",
            "string indices must be integers, not 'str'",
        )),
        _ => Err(Error::new(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(value)),
        )),
    }
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn iter(value: &Value) -> Result<Cow<'_, [Value]>> {
    match value {
        Value::Array(rows) => Ok(Cow::Borrowed(rows)),
        Value::Object(fields) => Ok(Cow::Owned(fields.iter().map(|(k, _)| s(k)).collect())),
        Value::String(chars) => Ok(Cow::Owned(
            json::text::characters(chars).map(Value::String).collect(),
        )),
        _ => Err(Error::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(value)),
        )),
    }
}

// eci_tuning.py: def main(argv=None)
pub(crate) fn ensure_finite(value: &Value) -> Result<()> {
    match value {
        Value::Float(n) if !n.is_finite() => Err(Error::new(
            "ValueError",
            json::PyStr::from("Out of range float values are not JSON compliant: ")
                + &py_str(value),
        )),
        Value::Array(items) => items.iter().try_for_each(ensure_finite),
        Value::Object(entries) => entries.iter().try_for_each(|(_, v)| ensure_finite(v)),
        _ => Ok(()),
    }
}
