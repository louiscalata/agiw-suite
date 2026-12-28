use crate::http_client::{self, illegal_header_value};
use crate::json::{Parsed, PyStr, Value, LOADS_UNIQUE_FINITE};
use crate::json_bytes;
use crate::posix_path;
use crate::python_str::int_from_str;
use crate::url_split::{urlsplit, VALUE_ERROR};
use std::ffi::OsString;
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
pub const KEYCHAIN_PREFIX: &str = "keychain:";
pub const ROUTER_CONFIG: &str = "preview-pilot/fleet-workers.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    pub name: String,
    pub url: PyStr,
    pub model: Option<PyStr>,
    pub token: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub model_ready: bool,
    pub busy: bool,
}

// CPython 3.13, Objects/exceptions.c: static PyObject *OSError_new(PyTypeObject *type, PyObject *args, PyObject *kwds) errno_map
pub fn os_error_code(error: &std::io::Error) -> &'static str {
    io_error_code(error.kind()).unwrap_or_else(|| {
        error.raw_os_error().expect("file errors carry an errno");
        "OSERROR"
    })
}

// CPython 3.13, Objects/exceptions.c: OSError_new(type, args, kwds)
pub(crate) fn io_error_code(kind: ErrorKind) -> Option<&'static str> {
    Some(match kind {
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
        _ => return None,
    })
}

// agiw-suite, agiw/windows_worker.py: def load_token(path)
fn keychain_reference(path: &PyStr) -> bool {
    path.len() >= KEYCHAIN_PREFIX.len()
        && path.slice(0, KEYCHAIN_PREFIX.len()).as_str() == Some(KEYCHAIN_PREFIX)
}

// agiw-suite, agiw/windows_worker.py: def find_generic_password(service)
fn service_valid(service: &str) -> bool {
    let width = service.chars().count();
    (1..=128).contains(&width)
        && service
            .chars()
            .all(|c| matches!(c, 'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-'))
}

// agiw-suite, agiw/windows_worker.py: def find_generic_password(service)
fn keychain_account() -> Result<OsString, &'static str> {
    if let Some(user) = std::env::var_os("USER").filter(|user| !user.is_empty()) {
        return Ok(user);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| agiw_posix_sys::passwd_home(None))
        .filter(|home| !home.as_encoded_bytes().starts_with(b"~"))
        .ok_or("RUNTIMEERROR")?;
    Ok(match Path::new(&home).components().next_back() {
        Some(std::path::Component::Normal(name)) => name.to_owned(),
        Some(std::path::Component::ParentDir) => "..".into(),
        _ => OsString::new(),
    })
}

// agiw/orchestrator_mcp.py: def _error_code(exc: BaseException) -> str
fn process_error(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::NotFound
        | ErrorKind::PermissionDenied
        | ErrorKind::IsADirectory
        | ErrorKind::NotADirectory
        | ErrorKind::AlreadyExists
        | ErrorKind::Interrupted
        | ErrorKind::WouldBlock
        | ErrorKind::TimedOut
        | ErrorKind::BrokenPipe
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted => os_error_code(&std::io::Error::new(kind, "security")),
        _ => "OSERROR",
    }
}

// agiw-suite, agiw/windows_worker.py: def load_token(path)
fn bounded_token(raw: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    if raw.len() > TOKEN_LIMIT {
        return Err(REFUSED);
    }
    let token = http_client::bytes_strip(&raw);
    if token.len() < TOKEN_MINIMUM {
        return Err(REFUSED);
    }
    Ok(token.to_vec())
}

// agiw-suite, agiw/windows_worker.py: def find_generic_password(service)
fn keychain_token(
    service: &str,
    run: impl FnMut(&[OsString], Duration) -> crate::process::Output<Vec<u8>>,
) -> Result<Vec<u8>, &'static str> {
    bounded_token(find_generic_password(service, run)?)
}

// windows_worker.py: def find_generic_password(service)
pub(crate) fn find_generic_password(
    service: &str,
    mut run: impl FnMut(&[OsString], Duration) -> crate::process::Output<Vec<u8>>,
) -> Result<Vec<u8>, &'static str> {
    if !service_valid(service) {
        return Err(REFUSED);
    }
    let argv = vec![
        "/usr/bin/security".into(),
        "find-generic-password".into(),
        "-a".into(),
        keychain_account()?,
        "-s".into(),
        service.into(),
        "-w".into(),
    ];
    let raw = match run(&argv, Duration::from_secs(15)) {
        crate::process::Output::Exited {
            code: Some(0),
            stdout,
            ..
        } => stdout,
        crate::process::Output::Exited { .. } => return Err("CALLEDPROCESSERROR"),
        crate::process::Output::TimedOut => return Err("TIMEOUTEXPIRED"),
        crate::process::Output::NotStarted(kind) => return Err(process_error(kind)),
        crate::process::Output::Undecodable => return Err("UNICODEDECODEERROR"),
    };
    Ok(raw)
}

// agiw-suite, agiw/windows_worker.py: def load_token(path)
pub fn load_token(path: impl Into<PyStr>) -> Result<Vec<u8>, &'static str> {
    let path = path.into();
    if keychain_reference(&path) {
        if !cfg!(target_os = "macos") {
            return Err(REFUSED);
        }
        let rest = path.slice(KEYCHAIN_PREFIX.len(), path.len());
        let Some(service) = rest.as_str() else {
            return Err(REFUSED);
        };
        return keychain_token(service, crate::process::run_inherited_bytes);
    }
    if path.contains("\0") {
        return Err(VALUE_ERROR);
    }
    let path = crate::python_str::fsencode(&posix_path::pure_text(&path))?;
    load_token_file(Path::new(&path)).map_err(|e| e.code)
}

// windows_worker.py: def load_token(path)
pub(crate) fn load_token_file(path: &Path) -> Result<Vec<u8>, crate::fleet_state::FleetError> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let error = |e| crate::windows_worker_receipt_check::path_error(e, path);
    let check = |info: std::fs::Metadata| {
        crate::windows_worker::validate_token_file(info.is_file(), Some(info.permissions().mode()))
    };
    check(std::fs::symlink_metadata(path).map_err(error)?)?;
    let input = std::fs::File::options()
        .read(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK)
        .open(path)
        .map_err(error)?;
    check(input.metadata().map_err(error)?)?;
    let mut bytes = Vec::new();
    input
        .take(TOKEN_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    crate::windows_worker::load_token_bytes(true, None, &bytes).map(Vec::from)
}

// agiw-suite, agiw/fleet_router_client.py: def worker_url(value, allow_lan=False)
pub fn worker_url(value: Option<&Value>, allow_lan: bool) -> Result<PyStr, &'static str> {
    let Some(text) = value.and_then(Value::as_pystr) else {
        return Err(REFUSED);
    };
    if text.is_empty() {
        return Err(REFUSED);
    }
    let parts = crate::url_split::urlsplit_text(text)?;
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
        format!("http://127.0.0.1:{port}").into()
    } else {
        let slashes = text
            .codepoints()
            .rev()
            .take_while(|&c| c == u32::from('/'))
            .count();
        text.slice(0, text.len() - slashes)
    })
}

// agiw-suite, agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
pub fn lane_defaults(root: &Path, name: &str) -> Result<Value, &'static str> {
    crate::fleet_local_pilot::lane_defaults(root, name, None).map_err(|error| error.code)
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
pub fn job_timeout(
    root: impl AsRef<Path>,
    name: &str,
    value: Option<&Value>,
) -> Result<(), &'static str> {
    check_timeout(value, || lane_defaults(root.as_ref(), name))
}

// agiw/fleet_router_client.py: def job_timeout(name, value=None)
fn check_timeout(
    value: Option<&Value>,
    defaults: impl FnOnce() -> Result<Value, &'static str>,
) -> Result<(), &'static str> {
    let chosen = match value {
        None | Some(Value::Null) => {
            let lane = defaults()?;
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
        Value::Integer(ref lexeme) => {
            (1..=1200).contains(&int_from_str(lexeme).expect("JSON integer"))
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
    root: impl AsRef<Path>,
    name: &str,
    value: Option<&Value>,
    key: &str,
    allowed: &[&str],
) -> Result<(), &'static str> {
    check_choice(value, key, allowed, || lane_defaults(root.as_ref(), name))
}

// agiw/fleet_local_pilot.py: def response_format(worker_id, value=None) and def request_mode(worker_id, value=None)
fn check_choice(
    value: Option<&Value>,
    key: &str,
    allowed: &[&str],
    defaults: impl FnOnce() -> Result<Value, &'static str>,
) -> Result<(), &'static str> {
    let chosen = match value {
        None | Some(Value::Null) => defaults()?.get(key).cloned().unwrap_or(Value::Null),
        Some(value) => value.clone(),
    };
    match &chosen {
        Value::Null => Ok(()),
        Value::String(text) if text.as_str().is_some_and(|s| allowed.contains(&s)) => Ok(()),
        _ => Err(REFUSED),
    }
}

// agiw-suite, agiw/fleet_router_client.py: def load_workers(path)
pub fn load_workers(
    root: impl AsRef<Path>,
    path: impl AsRef<Path>,
) -> Result<Vec<Worker>, &'static str> {
    load_workers_with(path, |name| lane_defaults(root.as_ref(), name))
}

// agiw/fleet_router_client.py: def load_workers(path)
pub(crate) fn load_workers_with(
    path: impl AsRef<Path>,
    defaults: impl Fn(&str) -> Result<Value, &'static str>,
) -> Result<Vec<Worker>, &'static str> {
    let name = crate::python_str::fsdecode(path.as_ref().as_os_str());
    let path = crate::python_str::fsencode(&posix_path::pure_text(&name))?;
    let raw =
        std::fs::read(path).map_err(|error| io_error_code(error.kind()).unwrap_or("OSERROR"))?;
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
        let name = name.as_str().ok_or(REFUSED)?;
        if name.is_empty() || !matches!(row, Value::Object(_)) || !WORKERS.contains(&name) {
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
        let lane = || defaults(name);
        check_timeout(row.get("job_timeout_s"), lane)?;
        check_choice(
            row.get("response_format"),
            "response_format",
            &RESPONSE_FORMATS,
            lane,
        )?;
        check_choice(
            row.get("request_mode"),
            "request_mode",
            &REQUEST_MODES,
            lane,
        )?;
        workers.push(Worker {
            name: name.to_owned(),
            model: expected_model(row),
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

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
pub(crate) fn expected_model(row: &Value) -> Option<PyStr> {
    match row.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => Some(PyStr::new()),
    }
}

pub(crate) fn model_ready(ready: &Value, expected: Option<&PyStr>) -> bool {
    if ready.get("model_ready") != Some(&Value::Bool(true)) {
        return false;
    }
    let Some(expected) = expected else {
        return true;
    };
    // Older workers expose only the loaded models.
    let actual = match ready.get("model") {
        Some(model) => model.as_pystr(),
        None => match ready.get("models") {
            Some(Value::Array(ids)) if ids.len() == 1 => ids[0].as_pystr(),
            _ => None,
        },
    };
    !expected.is_empty() && actual == Some(expected)
}

// agiw-suite, agiw/fleet_router_client.py: FleetRouterClient.probe(self) one worker
pub fn probe(worker: &Worker) -> Option<Evidence> {
    let token = std::str::from_utf8(&worker.token).ok()?;
    let authorization = latin_1(&format!("Bearer {token}"))?;
    if illegal_header_value(&authorization) {
        return None;
    }
    let url = crate::json::text::utf8(&worker.url).ok()?;
    let parts = urlsplit(url).expect("validated worker URL");
    let port = parts
        .port()
        .expect("validated port")
        .expect("validated port");
    let host = parts
        .netloc
        .rsplit_once(':')
        .expect("validated port")
        .0
        .trim_start_matches('[')
        .trim_end_matches(']');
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
    if ready.get("worker_id") != Some(&Value::string(worker.name.clone())) {
        return None;
    }
    let Some(Value::Bool(busy)) = ready.get("busy") else {
        return None;
    };
    Some(Evidence {
        model_ready: model_ready(&ready, worker.model.as_ref()),
        busy: *busy,
    })
}

#[cfg(test)]
#[path = "../tests/fleet_account/mod.rs"]
mod fleet_account;

#[cfg(test)]
mod tests {
    use super::{keychain_account, keychain_token, load_token, KEYCHAIN_PREFIX, REFUSED};
    use crate::process::Output;
    use std::ffi::OsString;
    use std::time::Duration;

    type KeychainRun = (
        Result<Vec<u8>, &'static str>,
        Option<(Vec<OsString>, Duration)>,
    );

    #[test]
    // agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
    fn bundled_defaults_match_every_checkout_lane() -> Result<(), &'static str> {
        for name in super::WORKERS {
            let bundled =
                crate::fleet_local_pilot::bundled_lane_defaults(name).map_err(|e| e.code)?;
            assert_eq!(
                bundled,
                super::lane_defaults(crate::checkout::fixture::root(), name)?,
                "{name}"
            );
        }
        Ok(())
    }

    // agiw-suite, agiw/windows_worker.py: def find_generic_password(service)
    fn run_case(service: &str, output: Output<Vec<u8>>) -> KeychainRun {
        let mut seen = None;
        let result = keychain_token(service, |argv, timeout| {
            seen = Some((argv.to_vec(), timeout));
            output.clone()
        });
        (result, seen)
    }

    #[test]
    // agiw/windows_worker.py: def find_generic_password(service)
    fn keychain_user_bytes() {
        super::fleet_account::compare(
            "USER",
            &[
                b"lo\xffu",
                "élève".as_bytes(),
                b"",
                b"/",
                b".",
                b"..",
                b"a/b/",
            ],
        );
    }

    #[test]
    // agiw/windows_worker.py: def find_generic_password(service)
    fn keychain_home_bytes() {
        super::fleet_account::compare(
            "HOME",
            &[
                b"/tmp/h\xffome",
                b"home-\xff",
                b"~\xff/last",
                "/tmp/hôme/".as_bytes(),
                b"",
                b"/",
                b".",
                b"..",
                b"relative",
                b"relative/dir///",
                b"dir/./",
                b"./dir/../",
                b"../dir",
                b"/tmp/\xff/last/",
                b"//tmp//h\xffome///./",
            ],
        );
    }

    #[test]
    // agiw-suite, agiw/windows_worker.py: def find_generic_password(service)
    fn keychain_runner() {
        let service = "fleet.token-1";
        let body = vec![b'k'; 32];
        let mut padded = b" \t\x0b".to_vec();
        padded.extend_from_slice(&body);
        padded.extend_from_slice(b"\r\n\x0c");
        let (result, seen) = run_case(
            service,
            Output::Exited {
                code: Some(0),
                stdout: padded,
                stderr: Vec::new(),
            },
        );
        assert_eq!(result.expect("token"), body);
        let (argv, timeout) = seen.expect("runner");
        assert_eq!(timeout, Duration::from_secs(15));
        assert_eq!(
            argv,
            vec![
                "/usr/bin/security".into(),
                "find-generic-password".into(),
                "-a".into(),
                keychain_account().expect("account"),
                "-s".into(),
                service.into(),
                "-w".into(),
            ]
        );
        let (result, seen) = run_case(
            service,
            Output::Exited {
                code: Some(0),
                stdout: b"short\n".to_vec(),
                stderr: Vec::new(),
            },
        );
        assert_eq!(result, Err(REFUSED));
        assert!(seen.is_some());
        let (result, seen) = run_case(
            service,
            Output::Exited {
                code: Some(0),
                stdout: vec![b'a'; 4097],
                stderr: Vec::new(),
            },
        );
        assert_eq!(result, Err(REFUSED));
        assert!(seen.is_some());
        let (result, seen) = run_case(
            service,
            Output::Exited {
                code: Some(44),
                stdout: body,
                stderr: Vec::new(),
            },
        );
        assert_eq!(result, Err("CALLEDPROCESSERROR"));
        assert!(seen.is_some());
        let (result, seen) = run_case(service, Output::TimedOut);
        assert_eq!(result, Err("TIMEOUTEXPIRED"));
        assert!(seen.is_some());
        for reference in [
            "keychain:".to_string(),
            "keychain: ".to_string(),
            "keychain:a/b".to_string(),
            format!("keychain:{}", "a".repeat(129)),
            "keychain:service\n".to_string(),
        ] {
            let service = reference.strip_prefix(KEYCHAIN_PREFIX).expect("prefix");
            assert_eq!(
                keychain_token(service, |_, _| panic!("runner")),
                Err(REFUSED)
            );
            assert_eq!(load_token(reference), Err(REFUSED));
        }
    }
}
