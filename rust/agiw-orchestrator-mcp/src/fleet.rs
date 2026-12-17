use crate::http_client::{self, illegal_header_value};
use crate::json::{Parsed, Value, LOADS, LOADS_UNIQUE_FINITE};
use crate::json_bytes;
use crate::posix_path;
use crate::python_str::int_from_str;
use crate::url_split::{urlsplit, VALUE_ERROR};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

pub const WORKERS: [&str; 3] = ["m5-macbook-pro", "dual-gpu-pc", "monterey-mac-pro"];
pub const RESPONSE_FORMATS: [&str; 2] = ["json-object", "json-schema"];
pub const REQUEST_MODES: [&str; 2] = ["chat", "completion-grammar"];
pub const REFUSED: &str = "REFUSEDERROR";
pub const TIMEOUT: Duration = Duration::from_secs(3);
pub const READ_LIMIT: usize = 65537;
pub const TOKEN_LIMIT: usize = 4096;
pub const TOKEN_MINIMUM: usize = 32;
pub const ROUTER_CONFIG: &str = "preview-pilot/fleet-workers.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    pub name: String,
    pub url: String,
    pub token: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub model_ready: bool,
    pub busy: bool,
}

// CPython 3.13, Objects/exceptions.c: static PyObject *OSError_new(PyTypeObject *type, PyObject *args, PyObject *kwds) errno_map
pub fn os_error_code(error: &std::io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::NotFound => "FILENOTFOUNDERROR",
        ErrorKind::PermissionDenied => "PERMISSIONERROR",
        ErrorKind::IsADirectory => "ISADIRECTORYERROR",
        ErrorKind::NotADirectory => "NOTADIRECTORYERROR",
        ErrorKind::AlreadyExists => "FILEEXISTSERROR",
        ErrorKind::Interrupted => "INTERRUPTEDERROR",
        ErrorKind::WouldBlock => "BLOCKINGIOERROR",
        ErrorKind::TimedOut => "TIMEOUTERROR",
        ErrorKind::BrokenPipe => "BROKENPIPEERROR",
        ErrorKind::ConnectionRefused => "CONNECTIONREFUSEDERROR",
        ErrorKind::ConnectionReset => "CONNECTIONRESETERROR",
        ErrorKind::ConnectionAborted => "CONNECTIONABORTEDERROR",
        _ => {
            error.raw_os_error().expect("file errors carry an errno");
            "OSERROR"
        }
    }
}

// agiw-suite, agiw/windows_worker.py: def load_token(path)
pub fn load_token(path: &str) -> Result<Vec<u8>, &'static str> {
    if path.contains('\0') {
        return Err(VALUE_ERROR);
    }
    let path = crate::python_str::fsencode(&posix_path::pure(path))?;
    let info = std::fs::symlink_metadata(&path).map_err(|error| os_error_code(&error))?;
    if !info.file_type().is_file() || info.permissions().mode() & 0o7777 != 0o600 {
        return Err(REFUSED);
    }
    let raw = std::fs::read(&path).map_err(|error| os_error_code(&error))?;
    if raw.len() > TOKEN_LIMIT {
        return Err(REFUSED);
    }
    let token = http_client::bytes_strip(&raw);
    if token.len() < TOKEN_MINIMUM {
        return Err(REFUSED);
    }
    Ok(token.to_vec())
}

// agiw-suite, agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
pub fn worker_url(value: Option<&Value>, allow_lan: bool) -> Result<String, &'static str> {
    let Some(Value::String(text)) = value else {
        return Err(REFUSED);
    };
    if text.is_empty() {
        return Err(REFUSED);
    }
    let parts = urlsplit(text)?;
    let refused = parts.scheme != "http"
        || parts.username().is_some_and(|user| !user.is_empty())
        || parts
            .password()
            .is_some_and(|password| !password.is_empty())
        || !parts.query.is_empty()
        || !parts.fragment.is_empty()
        || !(parts.path.is_empty() || parts.path == "/");
    if refused {
        return Err(REFUSED);
    }
    let port = match parts.port()? {
        None | Some(0) => return Err(REFUSED),
        Some(port) => port,
    };
    let loopback = parts.hostname().as_deref() == Some("127.0.0.1");
    if !loopback && !allow_lan {
        return Err(REFUSED);
    }
    Ok(if loopback {
        format!("http://127.0.0.1:{port}")
    } else {
        text.trim_end_matches('/').to_string()
    })
}

// agiw-suite, agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
pub fn lane_defaults(root: &Path, name: &str) -> Result<Value, &'static str> {
    let raw = std::fs::read(root.join(ROUTER_CONFIG)).map_err(|error| os_error_code(&error))?;
    let text = String::from_utf8(raw).map_err(|_| "UNICODEDECODEERROR")?;
    let config = match crate::json::loads(&text, LOADS) {
        Parsed::Value(config) => config,
        Parsed::Invalid => return Err("JSONDECODEERROR"),
        Parsed::TooDeep => return Err("RECURSIONERROR"),
    };
    let lanes = match &config {
        Value::Object(_) => config
            .get("lanes")
            .cloned()
            .unwrap_or(Value::Object(Vec::new())),
        _ => Value::Object(Vec::new()),
    };
    if !matches!(lanes, Value::Object(_)) {
        return Err(REFUSED);
    }
    let lane = lanes
        .get(name)
        .cloned()
        .unwrap_or(Value::Object(Vec::new()));
    if !matches!(lane, Value::Object(_)) {
        return Err(REFUSED);
    }
    Ok(lane)
}

// CPython 3.13, Objects/abstract.c: PyObject *PyNumber_Add(PyObject *v, PyObject *w) with w = 60
fn plus_sixty(value: &Value) -> Result<Value, &'static str> {
    match value {
        Value::Integer(lexeme) => Ok(Value::integer(
            int_from_str(lexeme)
                .expect("JSON integer")
                .saturating_add(60),
        )),
        Value::Float(number) => Ok(Value::Float(number + 60.0)),
        Value::Bool(flag) => Ok(Value::integer(60 + i128::from(*flag))),
        _ => Err("TYPEERROR"),
    }
}

// agiw-suite, agiw/fleet_router_client.py: def job_timeout(name, value=None)
pub fn job_timeout(root: &Path, name: &str, value: Option<&Value>) -> Result<(), &'static str> {
    let chosen = match value {
        None | Some(Value::Null) => {
            let lane = lane_defaults(root, name)?;
            if let Some(configured) = lane.get("job_timeout_s") {
                configured.clone()
            } else if let Some(model) = lane.get("model_timeout_s") {
                plus_sixty(model)?
            } else {
                return Ok(());
            }
        }
        Some(value) => value.clone(),
    };
    let valid = match chosen {
        Value::Integer(lexeme) => {
            (1..=1200).contains(&int_from_str(&lexeme).expect("JSON integer"))
        }
        Value::Float(number) => (1.0..=1200.0).contains(&number),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(REFUSED)
    }
}

// agiw-suite, agiw/fleet_local_pilot.py: def response_format(worker_id, value=None) and def request_mode(worker_id, value=None)
pub fn lane_choice(
    root: &Path,
    name: &str,
    value: Option<&Value>,
    key: &str,
    allowed: &[&str],
) -> Result<(), &'static str> {
    let chosen = match value {
        None | Some(Value::Null) => lane_defaults(root, name)?
            .get(key)
            .cloned()
            .unwrap_or(Value::Null),
        Some(value) => value.clone(),
    };
    match chosen {
        Value::Null => Ok(()),
        Value::String(text) if allowed.contains(&text.as_str()) => Ok(()),
        _ => Err(REFUSED),
    }
}

// agiw-suite, agiw/fleet_router_client.py: def load_workers(path)
pub fn load_workers(root: &Path, path: &str) -> Result<Vec<Worker>, &'static str> {
    let raw = std::fs::read(posix_path::pure(path)).map_err(|error| os_error_code(&error))?;
    let config = match json_bytes::loads(&raw, LOADS_UNIQUE_FINITE) {
        Parsed::Value(config @ Value::Object(_)) => config,
        _ => return Err(REFUSED),
    };
    match config.get("jev_preanalysis") {
        None => {}
        Some(Value::String(mode)) if mode == "required" || mode == "off" => {}
        Some(_) => return Err(REFUSED),
    }
    let rows = match config.get("workers") {
        Some(Value::Object(rows)) if !rows.is_empty() => rows,
        _ => return Err(REFUSED),
    };
    let mut workers = Vec::new();
    for (name, row) in rows {
        if name.is_empty() || !matches!(row, Value::Object(_)) || !WORKERS.contains(&name.as_str())
        {
            return Err(REFUSED);
        }
        let token_file = match row.get("token_file") {
            Some(Value::String(token_file)) if !token_file.is_empty() => token_file,
            _ => return Err(REFUSED),
        };
        let token = load_token(token_file)?;
        let url = worker_url(
            row.get("url"),
            row.get("allow_lan") == Some(&Value::Bool(true)),
        )?;
        job_timeout(root, name, row.get("job_timeout_s"))?;
        lane_choice(
            root,
            name,
            row.get("response_format"),
            "response_format",
            &RESPONSE_FORMATS,
        )?;
        lane_choice(
            root,
            name,
            row.get("request_mode"),
            "request_mode",
            &REQUEST_MODES,
        )?;
        workers.push(Worker {
            name: name.clone(),
            url,
            token,
        });
    }
    Ok(workers)
}

// CPython 3.13, Lib/http/client.py: def putheader(self, header, *values) one_value.encode('latin-1')
fn latin_1(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect()
}

// agiw-suite, agiw/fleet_router_client.py: FleetRouterClient.probe(self) one worker
pub fn probe(worker: &Worker) -> Option<Evidence> {
    let token = std::str::from_utf8(&worker.token).ok()?;
    let authorization = latin_1(&format!("Bearer {token}"))?;
    if illegal_header_value(&authorization) {
        return None;
    }
    let url = crate::json::text::utf8(&worker.url).ok()?;
    let parts = urlsplit(&url).expect("validated worker URL");
    let port = parts
        .port()
        .expect("validated port")
        .expect("validated port");
    let hostname = parts.hostname().expect("validated host");
    let host = hostname.trim_start_matches('[').trim_end_matches(']');
    let response = http_client::get(
        host,
        &parts.netloc,
        port,
        "/v1/ready",
        &[("Authorization", &authorization)],
        TIMEOUT,
        READ_LIMIT,
    )?;
    if response.status != 200 {
        return None;
    }
    let ready = match json_bytes::loads(&response.body, LOADS_UNIQUE_FINITE) {
        Parsed::Value(ready @ Value::Object(_)) => ready,
        _ => return None,
    };
    if ready.get("worker_id") != Some(&Value::String(worker.name.clone())) {
        return None;
    }
    let Some(Value::Bool(busy)) = ready.get("busy") else {
        return None;
    };
    Some(Evidence {
        model_ready: ready.get("model_ready") == Some(&Value::Bool(true)),
        busy: *busy,
    })
}
