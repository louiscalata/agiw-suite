mod controller;
mod error;
pub(crate) use controller::SampleController;

use super::{
    cached_readiness, depth, mac_online_code_controls_enabled, read_only_diagnosis,
    store::control_error, SnapshotStore,
};
use crate::auto_unload::{self, AutoUnloader};
use crate::eci_fast_check::values::{get, s};
use crate::http::{self, Connection};
use crate::jev_connection::JevConnection;
use crate::json::{self, Parsed, PyStr, Value};
use crate::model_control::{self, ControlError, ModelControl};
use crate::orchestrator_http::RequestError;
use crate::suite_lanes_local::ProbeContext;
use crate::{civil_time, eci_tuning, machine_state, python_str, url_split};
use std::fs;
use std::io::{self, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const JOBS: &str = "/api/eci-jobs";
const JOB_PREFIX: &str = "/api/eci-jobs/jobs/";
const JSON: &str = "application/json";
const JS: &str = "text/javascript; charset=utf-8";
const EVENT_STREAM: &str = "text/event-stream; charset=utf-8";
const CONTROL: &str = "/api/models/control";
const AUTO_UNLOAD: &str = "/api/models/auto-unload";
const JEVCHECK: &str = "/api/components/jev/check";
const NISICHECK: &str = "/api/components/nisi/check";
const OWNER_ONLY: &str = "Online Code Mode controls belong to the Mac owner.";
const APP_ONLY: &str = "Auto-unload runs only in the Monitor app.";
const INVALID_JSON: &str = "Request body must be valid JSON with unique fields.";
const UNKNOWN: &[u8] = br#"{"status":"unknown"}"#;
const SECURITY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
const DUMPS: json::Dumps = json::Dumps {
    separators: json::DEFAULT,
    ..json::DUMPS_COMPACT
};

pub type Headers = Vec<(String, String)>;
pub type CheckJobs = Arc<dyn Fn(&str, &str) -> Option<(u16, Value)> + Send + Sync>;
pub type Component = Arc<dyn Fn(bool) -> Value + Send + Sync>;
pub type Collector = Arc<dyn Fn() -> Option<Value> + Send + Sync>;

pub trait Repair: Send + Sync {
    // server.py: def do_GET(self)
    fn read(&self) -> model_control::Outcome<Value>;
    // server.py: def monitor_busy(server)
    fn read_busy(&self) -> model_control::Outcome<Value> {
        self.read()
    }
    // server.py: def do_POST(self)
    fn request_fix(&self, scope: &str) -> model_control::Outcome<Value>;
    // server.py: def do_POST(self)
    fn request_headless(&self, action: &str) -> model_control::Outcome<Value>;
    // server.py: def shutdown(*_)
    fn cancel(&self);
    // server.py: def main()
    fn join(&self, timeout: Duration);
}

pub trait Unload: Send + Sync {
    // server.py: def do_GET(self)
    fn state(&self) -> Value;
    // server.py: def do_POST(self)
    fn set_enabled(&self, enabled: &Value) -> Result<Value, auto_unload::Error>;
}

impl Unload for AutoUnloader {
    // server.py: def do_GET(self)
    fn state(&self) -> Value {
        self.state()
    }

    // server.py: def do_POST(self)
    fn set_enabled(&self, enabled: &Value) -> Result<Value, auto_unload::Error> {
        self.set_enabled(enabled)
    }
}

pub struct Options {
    pub control_capability: Option<String>,
    pub l2_open: bool,
    pub journal_path: Option<PathBuf>,
    pub check_jobs: Option<CheckJobs>,
    pub controls_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub repair: Option<Arc<dyn Repair>>,
    pub components: Option<Component>,
    pub jev: Option<Component>,
    pub suite:
        Arc<dyn Fn(ProbeContext) -> crate::suite_monitor::Outcome<Option<Value>> + Send + Sync>,
    pub tuning: Arc<dyn Fn() -> eci_tuning::Result<Option<Value>> + Send + Sync>,
    pub root: PathBuf,
    pub home: Option<PathBuf>,
    pub clock: Arc<dyn Fn() -> f64 + Send + Sync>,
}

impl Options {
    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    pub fn new(root: &Path) -> Self {
        const HANDLER_FRAMES: usize = 3;
        Self::with_tuning_frames(root, HANDLER_FRAMES)
    }

    // server.py: def do_GET(self)
    pub(crate) fn with_tuning_frames(root: &Path, callers: usize) -> Self {
        let tuning_root = root.to_owned();
        Self {
            control_capability: None,
            l2_open: false,
            journal_path: None,
            check_jobs: None,
            controls_enabled: Arc::new(mac_online_code_controls_enabled),
            repair: None,
            components: None,
            jev: None,
            suite: Arc::new(|_| Ok(None)),
            tuning: Arc::new(move || eci_tuning::status_in(None, &tuning_root, callers).map(Some)),
            root: root.to_owned(),
            home: None,
            clock: Arc::new(super::store::wall_time),
        }
    }
}

// server.py: def jaryo_root()
pub fn jaryo_root(root: &Path) -> Result<PathBuf, &'static str> {
    machine_state::find_jaryo_root(&root.join("server.py"))
}

// server.py: def check_jobs_path(path)
pub fn check_jobs_path(path: &str) -> bool {
    matches!(path, JOBS | "/api/eci-jobs/preview")
        || path
            .strip_prefix(JOB_PREFIX)
            .is_some_and(|suffix| !suffix.is_empty())
}

// server.py: def open_check_jobs(path)
pub fn open_check_jobs<T>(path: Option<&Path>, open_host: impl FnOnce(&Path) -> T) -> Option<T> {
    path.map(open_host)
}

// server.py: def monitor_busy(server)
pub fn monitor_busy(server: &Handler) -> model_control::Outcome<Option<&'static str>> {
    Ok(busy_reason(
        server
            .repair
            .as_ref()
            .map(|repair| repair.read_busy())
            .transpose()?
            .as_ref(),
        || server.model_control.read(),
    ))
}

// server.py: def monitor_busy(server)
pub fn busy_reason(repair: Option<&Value>, model: impl FnOnce() -> Value) -> Option<&'static str> {
    if repair.is_some_and(|value| get(value, "status") == &s("running")) {
        return Some("an Online Code check or repair is running");
    }
    let model = model();
    (get(&model, "status") == &s("running")
        || get(&model, "workerActive") == &Value::Bool(true)
        || get(&model, "settlement") == &s("unconfirmed")
        || get(&model, "cleanupConfirmed") == &Value::Bool(false))
        .then_some("a model load or unload is running or unconfirmed")
}

// server.py: def do_GET(self)
fn asset(root: &Path, path: &str) -> Response {
    let missing = || Response::reply(404, b"Not found", "text/plain");
    let unavailable = || Response::reply(503, b"Asset unavailable", "text/plain");
    let (file, mime) = match path {
        "/" => ("index.html".to_owned(), "text/html; charset=utf-8"),
        "/eci-tuning" | "/components" | "/monitor" | "/suite" | "/setup" | "/machines"
        | "/identity" => (format!("{}.html", &path[1..]), "text/html; charset=utf-8"),
        "/eci-tuning.mjs"
        | "/components.js"
        | "/app.js"
        | "/online-code-mode.mjs"
        | "/map-layout.mjs"
        | "/model-control-view.mjs"
        | "/simple-view.mjs"
        | "/monitor.mjs"
        | "/suite.mjs"
        | "/monitor-store.mjs"
        | "/monitor-tabs.mjs"
        | "/monitor-board.mjs"
        | "/monitor-map.mjs"
        | "/jaryo.mjs"
        | "/setup.mjs"
        | "/machines.mjs"
        | "/fleet-state.mjs"
        | "/identity.mjs"
        | "/usage-format.mjs"
        | "/jaryo/theme.mjs" => (path[1..].to_owned(), JS),
        "/eci-tuning.css"
        | "/components.css"
        | "/simple-view.css"
        | "/style.css"
        | "/monitor.css"
        | "/suite.css"
        | "/jaryo.css"
        | "/jaryo/primitives.css" => (path[1..].to_owned(), "text/css; charset=utf-8"),
        "/fonts/ibm-plex-sans-400.woff2"
        | "/fonts/ibm-plex-sans-700.woff2"
        | "/fonts/ibm-plex-mono-400.woff2"
        | "/fonts/ibm-plex-mono-700.woff2" => (path[1..].to_owned(), "font/woff2"),
        "/jaryo/tokens.json" => (path[1..].to_owned(), JSON),
        "/jaryo/marks/d1-stamp.svg"
        | "/jaryo/marks/d2-ledger.svg"
        | "/jaryo/marks/d3-schematic.svg"
        | "/jaryo/marks/d4-split.svg"
        | "/jaryo/marks/d4-split-before.svg"
        | "/jaryo/marks/d4-split-wordmark.svg"
        | "/jaryo/marks/d4-split-on-dark.svg"
        | "/jaryo/marks/d4-split-on-light.svg"
        | "/jaryo/marks/d5-signal.svg"
        | "/jaryo/marks/favicon.svg" => (path[1..].to_owned(), "image/svg+xml"),
        _ => return missing(),
    };
    if let Some(shared) = file.strip_prefix("jaryo/") {
        return jaryo_root(root)
            .ok()
            .and_then(|directory| fs::read(directory.join(shared)).ok())
            .map_or_else(missing, |body| Response::reply(200, body, mime));
    }
    let directory = if path == "/usage-format.mjs" {
        root.to_owned()
    } else {
        root.join("web")
    };
    fs::read(directory.join(file))
        .map_or_else(|_| unavailable(), |body| Response::reply(200, body, mime))
}

// server.py: def same_origin(self, *, require_origin=False)
fn all<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.as_str()))
        .collect()
}

// server.py: def same_origin(self, *, require_origin=False)
pub fn same_origin(port: u16, headers: &[(String, String)], require_origin: bool) -> bool {
    let hosts = all(headers, "Host");
    let [host] = hosts.as_slice() else {
        return false;
    };
    if *host != format!("127.0.0.1:{port}") && *host != format!("localhost:{port}") {
        return false;
    }
    match all(headers, "Origin").as_slice() {
        [] => !require_origin,
        [origin] => *origin == format!("http://{host}"),
        _ => false,
    }
}

// server.py: def do_POST(self)
fn owner_route(path: &str) -> Option<(&'static str, &'static [&'static str])> {
    match path {
        "/api/online-code-mode/repair" | "/api/eci-tuning/repair" | "/api/inference/fix" => {
            Some(("scope", &["local", "route", "nisi"]))
        }
        "/api/online-code-mode/headless" => Some(("action", &["on", "off"])),
        _ => None,
    }
}

// server.py: def do_GET(self)
fn check_json(data: &Value, allow_nan: bool) -> model_control::Outcome<()> {
    const MAX_CONTAINERS: usize = 9996;
    let mut pending = vec![(data, 0)];
    while let Some((value, depth)) = pending.pop() {
        match value {
            Value::Array(_) | Value::Object(_) if depth == MAX_CONTAINERS => {
                return Err(ControlError::exception(
                    "RecursionError",
                    "maximum recursion depth exceeded while encoding a JSON object",
                ));
            }
            Value::Float(n) if !allow_nan && !n.is_finite() => {
                if depth == MAX_CONTAINERS {
                    return Err(ControlError::exception(
                        "RecursionError",
                        "maximum recursion depth exceeded while getting the repr of an object",
                    ));
                }
                return Err(ControlError::exception("ValueError", "non-finite JSON"));
            }
            Value::Array(items) => pending.extend(items.iter().rev().map(|v| (v, depth + 1))),
            Value::Object(fields) => {
                pending.extend(fields.iter().rev().map(|(_, v)| (v, depth + 1)))
            }
            _ => {}
        }
    }
    Ok(())
}

// server.py: def do_GET(self)
fn finite_collector(data: Option<Value>) -> model_control::Outcome<Option<Value>> {
    if let Some(value) = &data {
        match check_json(value, false) {
            Err(error) if error.class == "ValueError" => return Ok(None),
            result => result?,
        }
    }
    Ok(data)
}

pub struct Response {
    pub status: u16,
    pub mime: &'static str,
    pub payload: Vec<u8>,
    stream: Option<Permit>,
    error: Option<(String, usize)>,
}

impl Response {
    fn internal_error() -> Self {
        Self::send_error(RequestError {
            status: 500,
            message: reason(500).into(),
            explain: "Request failed",
            head: false,
        })
    }

    // server.py: def reply(self, status, payload, mime)
    fn reply(status: u16, payload: impl Into<Vec<u8>>, mime: &'static str) -> Self {
        Self {
            status,
            mime,
            payload: payload.into(),
            stream: None,
            error: None,
        }
    }

    // server.py: def reply(self, status, payload, mime)
    fn json(status: u16, value: &Value) -> Self {
        Self::reply(status, json::dumps(value, DUMPS), JSON)
    }

    // server.py: def do_GET(self)
    fn default_json(status: u16, value: &Value) -> model_control::Outcome<Self> {
        check_json(value, true)?;
        Ok(Self::json(status, value))
    }

    // server.py: def control_error(self, status, message)
    fn control_error(status: u16, message: impl Into<PyStr>) -> Self {
        Self::json(
            status,
            &Value::object(vec![("status", s("error")), ("message", s(message))]),
        )
    }

    // server.py: def reply(self, status, payload, mime)
    pub fn headers(&self) -> Headers {
        if let Some((_, length)) = &self.error {
            return vec![
                ("Connection".into(), "close".into()),
                ("Content-Type".into(), self.mime.into()),
                ("Content-Length".into(), length.to_string()),
            ];
        }
        let mut fields = vec![("Content-Type".to_owned(), self.mime.to_owned())];
        if self.stream.is_none() {
            fields.push(("Content-Length".to_owned(), self.payload.len().to_string()));
        }
        fields.extend([
            ("Cache-Control".to_owned(), "no-store".to_owned()),
            ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
            ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ]);
        if self.stream.is_none() {
            fields.push(("Content-Security-Policy".to_owned(), SECURITY.to_owned()));
        }
        fields
    }
}

pub struct Handler {
    pub model_control: ModelControl,
    pub repair: Option<Arc<dyn Repair>>,
    pub(super) store: Arc<SnapshotStore>,
    port: u16,
    options: Options,
    auto_unloader: OnceLock<Arc<dyn Unload>>,
    action: Mutex<Option<String>>,
    jev: Component,
    streams: Arc<Slots>,
}

impl Handler {
    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    pub fn new(port: u16, store: Arc<SnapshotStore>, options: Options) -> Self {
        Self::try_new(port, store, options).expect("model control")
    }

    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    fn try_new(port: u16, store: Arc<SnapshotStore>, mut options: Options) -> io::Result<Self> {
        if !(options.controls_enabled)() {
            options.repair = None;
        }
        let snapshots = store.clone();
        let home = options
            .home
            .take()
            .or_else(std::env::home_dir)
            .ok_or_else(|| io::Error::other("home directory unavailable"))?;
        let config = home.join(".config/agiw/mem-guard.json");
        let cli = model_control::Cli::new(home, |path| std::process::Command::new(path));
        let mut control = model_control::Options::new(
            move || snapshots.read_model(),
            model_control::Runner::Cli(cli),
        );
        control.journal_path = options.journal_path.take();
        if control
            .journal_path
            .as_ref()
            .is_some_and(|path| path.parent().is_none())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid journal path",
            ));
        }
        control.memory_config = Box::new(move || Some(model_control::memory_config(&config)));
        let clock = options.clock.clone();
        control.now = Box::new(move || clock());
        let jev = options.jev.take().unwrap_or_else(|| {
            let client = JevConnection::new(&options.root, None);
            Arc::new(move |check| {
                if check {
                    client.request_check()
                } else {
                    client.status()
                }
            })
        });
        Ok(Self {
            port,
            store,
            model_control: ModelControl::new(control).map_err(io::Error::other)?,
            repair: options.repair.take(),
            options,
            action: Mutex::new(None),
            jev,
            auto_unloader: OnceLock::new(),
            streams: Slots::new(3),
        })
    }

    // server.py: def main()
    pub fn set_auto_unloader(&self, auto: Arc<dyn Unload>) {
        assert!(self.auto_unloader.set(auto).is_ok());
    }

    // server.py: def do_GET(self)
    fn component(&self, jev: bool, check: bool) -> model_control::Outcome<Response> {
        let data = if jev {
            (self.jev)(check)
        } else if let Some(callback) = &self.options.components {
            callback(check)
        } else {
            return Ok(Response::reply(503, UNKNOWN, JSON));
        };
        Response::default_json(if check { 202 } else { 200 }, &data)
    }

    // server.py: def do_GET(self)
    fn owner_repair(&self) -> Option<&dyn Repair> {
        if (self.options.controls_enabled)() {
            self.repair.as_deref()
        } else {
            None
        }
    }

    // server.py: def do_GET(self)
    fn do_get(
        &self,
        target: &str,
        headers: &[(String, String)],
        extend_deadline: Option<&mut dyn FnMut(Duration)>,
    ) -> model_control::Outcome<Response> {
        if !same_origin(self.port, headers, false) {
            return Ok(Response::reply(
                403,
                b"Invalid host or origin",
                "text/plain",
            ));
        }
        let split = url_split::urlsplit(target)
            .map_err(|_| ControlError::exception("ValueError", "invalid URL"))?;
        Ok(match split.path.as_str() {
            "/api/eci-tuning" => finite_collector(match (self.options.tuning)() {
                Ok(value) => value,
                Err(e) if e.class == "RecursionError" => return Err(ControlError::exception(e.class, e.message)),
                Err(_) => None,
            })?.map_or_else(
                || Response::reply(503, UNKNOWN, JSON), |data| Response::json(200, &data)),
            path if check_jobs_path(path) => self.check_jobs(path, &split.query),
            "/api/components" => self.component(false, false)?,
            "/api/components/jev" => self.component(true, false)?,
            "/api/stream" => self.stream(),
            path @ ("/api/inference" | "/api/snapshot") => {
                let data = self.store.read_with_limit(depth::HTTP_EDGES).map_err(control_error)?;
                let data = if path == "/api/inference" {
                    data.as_ref().and_then(|row|row.get("inference")).filter(|v| matches!(v, Value::Object(_))).cloned().map(|mut view| {
                        view.set("suitePageAvailable", Value::Bool(true));
                        view
                    })
                } else {
                    data
                };
                match data {
                    Some(data) => {
                        check_json(&data, false)?;
                        Response::json(200, &data)
                    }
                    None => {
                        let diagnostics = self.store.diagnostics();
                        depth::check_copy_depth_with_limit(&diagnostics, depth::HTTP_EDGES).map_err(control_error)?;
                        Response::json(503, &Value::object(vec![("status",s("starting")),("collectorDiagnostics", diagnostics)]))
                    }
                }
            }
            "/api/suite" => finite_collector(self.collect_suite(extend_deadline))?.map_or_else(
                || Response::reply(503, br#"{"schema":"agiw-suite-monitor/1","lanes":[],"errors":[{"lane":"suite","error":"collector failed"}]}"#, JSON),
                |data| Response::json(200, &data)),
            "/api/online-code-mode/readiness" => {
                let data = self.request_snapshot()?;
                let readiness = cached_readiness(&data, (self.options.clock)()).map_err(control_error)?;
                Response::json(200, &readiness)
            }
            CONTROL => Response::default_json(200, &self.model_control.read())?,
            AUTO_UNLOAD => match self.auto_unloader.get() {
                Some(auto) => Response::default_json(200, &auto.state())?,
                None => Response::control_error(501, APP_ONLY),
            },
            path if owner_route(path).is_some() || path == "/api/online-code-mode/entry" => {
                let Some(repair) = self.owner_repair() else {
                    return Ok(Response::control_error(501, OWNER_ONLY));
                };
                let action = self.action.lock().expect("owner action").clone();
                let diagnosis = match action {
                    Some(action) => self.diagnosis(&action)?,
                    None => repair.read()?,
                };
                Response::default_json(200, &diagnosis)?
            }
            path => asset(&self.options.root, path),
        })
    }

    // server.py: def do_GET(self)
    fn collect_suite(&self, extend_deadline: Option<&mut dyn FnMut(Duration)>) -> Option<Value> {
        // Share the limit across handlers, like server.py's _SUITE_WAITERS.
        // Keep one of eight request slots free even with three streams.
        static SUITE_WAITERS: LazyLock<Arc<Slots>> = LazyLock::new(|| Slots::new(4));
        let _waiter = SUITE_WAITERS.claim(Duration::ZERO)?;
        if let Some(extend) = extend_deadline {
            extend(crate::suite_monitor::suite_request_deadline());
        }
        // The suite worker parses probe JSON on its own stack.
        (self.options.suite)(ProbeContext::DIRECT).ok().flatten()
    }

    // server.py: def check_jobs(self, path)
    fn check_jobs(&self, path: &str, query: &str) -> Response {
        let Some(routes) = &self.options.check_jobs else {
            let mut data = Value::object(vec![
                ("status", s("unknown")),
                ("reason", s("Check jobs are not configured.")),
            ]);
            if path != JOBS {
                return Response::json(503, &data);
            }
            data.set("owner", Value::Bool(false));
            data.set("gate", s("closed"));
            data.set("jobs", Value::Array(Vec::new()));
            data.set("active", Value::Null);
            return Response::json(200, &data);
        };
        match routes(path, query) {
            Some((status @ 200..=599, data @ Value::Object(_)))
                if check_json(&data, false).is_ok() =>
            {
                Response::json(status, &data)
            }
            _ => Response::reply(503, UNKNOWN, JSON),
        }
    }

    // server.py: def read(self)
    fn request_snapshot(&self) -> model_control::Outcome<Value> {
        Ok(self
            .store
            .read_http()
            .map_err(control_error)?
            .unwrap_or(Value::Null))
    }

    // server.py: def owner_action(self, action, request)
    fn diagnosis(&self, action: &str) -> model_control::Outcome<Value> {
        Ok(read_only_diagnosis(
            Some(action),
            &self.request_snapshot()?,
            (self.options.clock)(),
        ))
    }

    // server.py: def owner_action(self, action, request)
    fn owner_action(
        &self,
        action: String,
        request: impl FnOnce() -> model_control::Outcome<Value>,
    ) -> model_control::Outcome<Value> {
        if !self.options.l2_open {
            let diagnosis = self.diagnosis(&action)?;
            *self.action.lock().expect("owner action") = Some(action);
            return Ok(diagnosis);
        }
        *self.action.lock().expect("owner action") = None;
        request()
    }

    // server.py: def do_POST(self)
    fn do_post(
        &self,
        path: &str,
        headers: &[(String, String)],
        read: impl FnOnce(usize) -> Option<Vec<u8>>,
    ) -> model_control::Outcome<Response> {
        let error = |status, message: &str| Ok(Response::control_error(status, message));
        let owner = owner_route(path);
        if owner.is_none() && !matches!(path, CONTROL | AUTO_UNLOAD | NISICHECK | JEVCHECK) {
            return Ok(Response::reply(
                404,
                br#"{"status":"error","message":"Not found."}"#,
                JSON,
            ));
        }
        if !same_origin(self.port, headers, true) {
            return error(403, "Exact same-origin Origin and Host are required.");
        }
        let controls = all(headers, "X-AGIW-Control");
        if !matches!((self.options.control_capability.as_deref(), controls.as_slice()),(Some(expected), [given]) if !expected.is_empty() && given.is_ascii() && http::compare_digest(given.as_bytes(), expected.as_bytes()))
        {
            return error(403, "Native control capability required.");
        }
        let owner = if let Some((field, choices)) = owner {
            let Some(repair) = self.owner_repair() else {
                return error(501, OWNER_ONLY);
            };
            Some((field, choices, repair))
        } else {
            None
        };
        if path == AUTO_UNLOAD && self.auto_unloader.get().is_none() {
            return error(501, APP_ONLY);
        }
        if !all(headers, "Transfer-Encoding").is_empty() {
            return error(400, "Transfer encoding is not accepted.");
        }
        if all(headers, "Content-Type") != [JSON] {
            return error(415, "Content-Type must be application/json.");
        }
        let lengths = all(headers, "Content-Length");
        let length = match lengths.as_slice() {
            [raw] if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) => {
                python_str::int_from_str(raw).ok_or_else(|| {
                    ControlError::exception("ValueError", "invalid Content-Length")
                })?
            }
            _ => return error(411, "A valid Content-Length is required."),
        };
        if !(2..=1024).contains(&length) {
            return error(413, "Request body must be between 2 and 1024 bytes.");
        }
        let Some(raw) = read(length as usize).filter(|v| v.len() == length as usize) else {
            return error(400, "Incomplete request body.");
        };
        self.post_body(path, owner, &raw)
    }

    // server.py: def do_POST(self)
    fn post_body(
        &self,
        path: &str,
        owner: Option<(&str, &[&str], &dyn Repair)>,
        raw: &[u8],
    ) -> model_control::Outcome<Response> {
        let parsed =
            std::str::from_utf8(raw).map(|text| json::loads(text, json::LOADS_UNIQUE_FINITE));
        let Ok(Parsed::Value(data)) = parsed else {
            return Ok(Response::control_error(400, INVALID_JSON));
        };
        if matches!(path, JEVCHECK | NISICHECK) {
            let jev = path == JEVCHECK;
            let action = if jev {
                "connection-check"
            } else {
                "self-check"
            };
            if data != Value::object(vec![("action", s(action))]) {
                return Ok(Response::control_error(
                    400,
                    format!("Body must contain only action: {action}."),
                ));
            }
            return self.component(jev, true);
        }
        let fields = match &data {
            Value::Object(fields) => fields.len(),
            _ => 0,
        };
        let accepted = if let Some((field, choices, repair)) = owner {
            let choice = choices.iter().find(|value| {
                get(&data, field) == &s(*value)
                    && fields == 2
                    && get(&data, "reviewed") == &Value::Bool(true)
            });
            let Some(choice) = choice else {
                return Ok(Response::control_error(
                    400,
                    format!(
                        "Body must contain only reviewed: true and {field}: {}.",
                        choices.join(", ")
                    ),
                ));
            };
            if field == "scope" {
                self.owner_action(format!("fix-{choice}"), || repair.request_fix(choice))
            } else {
                self.owner_action(format!("headless-{choice}"), || {
                    repair.request_headless(choice)
                })
            }
        } else if path == AUTO_UNLOAD {
            if fields != 1 || !matches!(get(&data, "enabled"), Value::Bool(_)) {
                return Ok(Response::control_error(
                    400,
                    "Body must contain only enabled: true or false.",
                ));
            }
            return Ok(
                match self
                    .auto_unloader
                    .get()
                    .expect("auto-unload enabled")
                    .set_enabled(get(&data, "enabled"))
                {
                    Ok(state) => Response::default_json(200, &state)?,
                    Err(error) if error.code == "VALUEERROR" => {
                        Response::control_error(409, &error.message)
                    }
                    Err(_) => {
                        Response::control_error(503, "Could not save the auto-unload setting.")
                    }
                },
            );
        } else {
            let reviewed_key = if fields == 3
                && get(&data, "action") == &s("unload")
                && data.contains_key("modelId")
                && data.contains_key("modelKey")
            {
                let key = get(&data, "modelKey").as_str();
                if !key.is_some_and(crate::telemetry_inventory::valid_model_id) {
                    return Ok(Response::control_error(
                        400,
                        "A valid exact model key is required.",
                    ));
                }
                key
            } else if fields == 2 && data.contains_key("action") && data.contains_key("modelId") {
                None
            } else {
                return Ok(Response::control_error(
                    400,
                    "Body must contain only action and modelId.",
                ));
            };
            self.model_control.request_with_store(
                get(&data, "action"),
                get(&data, "modelId"),
                model_control::RequestSource::Explicit(None),
                None,
                reviewed_key,
                || self.request_snapshot(),
            )
        };
        Ok(match accepted {
            Ok(data) => Response::default_json(
                if get(&data, "reasonCode") == &s("l2_closed") {
                    423
                } else {
                    202
                },
                &data,
            )?,
            Err(ControlError {
                status: Some(status),
                message,
                ..
            }) => Response::control_error(status, &message),
            Err(error)
                if matches!(
                    error.class,
                    "ValueError" | "JSONDecodeError" | "UnicodeDecodeError"
                ) =>
            {
                Response::control_error(400, INVALID_JSON)
            }
            Err(error) => return Err(error),
        })
    }

    // server.py: def do_GET(self)
    pub fn dispatch(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        read: impl FnOnce(usize) -> Option<Vec<u8>>,
    ) -> Option<Response> {
        self.try_dispatch(method, path, headers, read, None).ok()
    }

    // server.py: def process_request_thread(self, request, client_address)
    pub fn try_dispatch(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        read: impl FnOnce(usize) -> Option<Vec<u8>>,
        extend_deadline: Option<&mut dyn FnMut(Duration)>,
    ) -> model_control::Outcome<Response> {
        crate::catch_panic(|| match method {
            "GET" => self.do_get(path, headers, extend_deadline),
            "POST" => self.do_post(path, headers, read),
            _ => Ok(Response::send_error(RequestError::unsupported(method))),
        })
        .unwrap_or_else(|_| Ok(Response::internal_error()))
    }

    // server.py: def stream(self)
    fn stream(&self) -> Response {
        let Some(permit) = self.claim_stream() else {
            return Response::reply(
                503,
                br#"{"status":"busy","message":"Too many live streams"}"#,
                JSON,
            );
        };
        Response {
            stream: Some(permit),
            ..Response::reply(200, b"", EVENT_STREAM)
        }
    }

    // server.py: def claim_stream(self)
    fn claim_stream(&self) -> Option<Permit> {
        self.streams.claim(Duration::ZERO)
    }
}

// The count changes only by a single increment or decrement.
struct Slots {
    free: Mutex<usize>,
    ready: Condvar,
}

struct Permit(Arc<Slots>);

impl Slots {
    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            free: Mutex::new(limit),
            ready: Condvar::new(),
        })
    }

    // server.py: def process_request(self, request, client_address)
    fn claim(self: &Arc<Self>, wait: Duration) -> Option<Permit> {
        let (mut free, _) = self
            .ready
            .wait_timeout_while(
                self.free.lock().unwrap_or_else(PoisonError::into_inner),
                wait,
                |free| *free == 0,
            )
            .unwrap_or_else(PoisonError::into_inner);
        *free = free.checked_sub(1)?;
        Some(Permit(self.clone()))
    }
}

impl Drop for Permit {
    // server.py: def release_stream(self)
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0.ready.notify_one();
    }
}

pub struct MonitorServer {
    listener: Mutex<Option<TcpListener>>,
    handler: Handler,
    slots: Arc<Slots>,
    stopping: AtomicBool,
    streams_stopped: AtomicBool,
}

impl std::ops::Deref for MonitorServer {
    type Target = Handler;

    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    fn deref(&self) -> &Self::Target {
        &self.handler
    }
}

// server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
pub fn validate_options(
    host: &str,
    durable: &Value,
    l2_open: &Value,
    jobs_callable: bool,
) -> Result<(), ControlError> {
    let reason = if host != "127.0.0.1" {
        "Monitor must bind to IPv4 loopback"
    } else if !matches!(durable, Value::Bool(_)) {
        "Durable model control flag must be boolean"
    } else if !matches!(l2_open, Value::Bool(_)) {
        "L2-open flag must be boolean"
    } else if !jobs_callable {
        "Check-job routes must be callable"
    } else {
        return Ok(());
    };
    Err(ControlError::exception("ValueError", reason))
}

impl MonitorServer {
    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    pub fn new(port: u16, store: Arc<SnapshotStore>, options: Options) -> io::Result<Arc<Self>> {
        let mut handler = Handler::try_new(port, store, options)?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))?;
        handler.port = listener.local_addr()?.port();
        agiw_posix_sys::server::set_backlog(&listener)?;
        listener.set_nonblocking(true)?;
        Ok(Arc::new(Self {
            handler,
            listener: Mutex::new(Some(listener)),
            slots: Slots::new(http::MAX_CONNECTIONS),
            stopping: AtomicBool::new(false),
            streams_stopped: AtomicBool::new(false),
        }))
    }

    // server.py: def main()
    pub fn port(&self) -> u16 {
        self.handler.port
    }

    // server.py: def shutdown(*_)
    pub(super) fn stop_streams(&self) {
        self.streams_stopped.store(true, Ordering::Release);
    }

    // server.py: def shutdown(*_)
    pub fn shutdown(&self) {
        self.stop_streams();
        self.stopping.store(true, Ordering::Release);
    }

    // server.py: def main()
    pub fn serve_forever(self: &Arc<Self>) {
        drop(self.serve(Duration::from_millis(250)));
    }

    // server.py: def main()
    pub(super) fn server_close(&self) {
        self.listener.lock().expect("listener").take();
    }

    // server.py: def main()
    pub(super) fn serve(self: &Arc<Self>, interval: Duration) -> io::Result<()> {
        let listener = self.listener.lock().expect("listener");
        let Some(listener) = listener.as_ref() else {
            return Ok(());
        };
        while !self.stopping.load(Ordering::Acquire) {
            let start = Instant::now();
            loop {
                match agiw_posix_sys::pipe_ready(listener) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
                let remaining = interval.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            if self.stopping.load(Ordering::Acquire) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Err(error) = self.process_request(stream) {
                        Self::handle_error(error);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => http::accept_backoff(&error),
            }
        }
        Ok(())
    }

    // server.py: def process_request(self, request, client_address)
    fn process_request(self: &Arc<Self>, stream: TcpStream) -> io::Result<()> {
        let Some(slot) = self.slots.claim(Duration::from_millis(500)) else {
            drop(stream.shutdown(Shutdown::Write));
            return Ok(());
        };
        let server = self.clone();
        thread::Builder::new()
            .stack_size(http::THREAD_STACK)
            .spawn(move || {
                let _slot = slot;
                if let Err(error) = server.process_request_thread(stream) {
                    Self::handle_error(error);
                }
            })?;
        Ok(())
    }

    // server.py: def handle_error(self, *_)
    fn handle_error(_error: io::Error) {}

    // server.py: def process_request_thread(self, request, client_address)
    fn process_request_thread(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(http::SOCKET_TIMEOUT))?;
        let mut deadline = Deadline::new(stream.try_clone()?)?;
        let mut connection = Connection {
            stream,
            buffer: Vec::new(),
            deadline: Some(Instant::now() + http::REQUEST_DEADLINE),
            http09: false,
            error: None,
            log_context: None,
        };
        let response = match crate::catch_panic(|| http::parse_request(&mut connection)) {
            Err(_) => Some(Response::internal_error()),
            Ok(parsed) => match parsed {
                Ok(request) => Some(
                    self.try_dispatch(
                        &request.method,
                        &request.path,
                        &request.headers,
                        |length| connection.exact(length),
                        Some(&mut |duration| deadline.extend_deadline(duration)),
                    )
                    .map_err(|error| io::Error::other(error.code()))?,
                ),
                Err(error) => error.map(Response::send_error),
            },
        };
        if let Some(error) = connection.error.take() {
            return Err(error);
        }
        let Some(response) = response else {
            return Ok(());
        };
        if response.stream.is_some() {
            deadline.release_deadline();
            connection
                .stream
                .set_write_timeout(Some(Duration::from_secs(5)))?;
        }
        if !connection.http09 {
            let mut headers = format!(
                "HTTP/1.0 {} {}\r\nServer: agiw-monitor\r\nDate: {}\r\n",
                response.status,
                response.reason(),
                civil_time::now().imf_fixdate()
            );
            for (key, value) in response.headers() {
                headers.push_str(&format!("{key}: {value}\r\n"));
            }
            headers.push_str("\r\n");
            let bytes: Vec<u8> = headers.chars().map(|c| c as u8).collect();
            connection.stream.write_all(&bytes)?;
        }
        if response.stream.is_some() {
            let mut last = 0;
            while !self.streams_stopped.load(Ordering::Acquire) {
                let (data, sequence) = self
                    .store
                    .wait_for_stream(last)
                    .map_err(|error| io::Error::other(error.code))?;
                let Some(chunk) = stream_chunk(data.as_ref(), sequence) else {
                    break;
                };
                if data.is_some() {
                    last = sequence;
                }
                connection.stream.write_all(&chunk)?;
                connection.stream.flush()?;
            }
        } else {
            connection.stream.write_all(&response.payload)?;
        }
        Ok(())
    }
}

// A single timer owns the socket clone. Dropping its only sender cancels
// whichever deadline is armed, including on early returns from the handler.
pub(crate) struct Deadline(Option<mpsc::Sender<Instant>>);

impl Deadline {
    // server.py: def expire(), agiw/orchestrator_mcp.py: def _shutdown_connection(self)
    pub(crate) fn new(stream: TcpStream) -> io::Result<Self> {
        Self::arm(move || drop(stream.shutdown(Shutdown::Both)))
    }

    // server.py: def process_request_thread(self, request, client_address)
    fn arm(expire: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut expires = Instant::now() + http::REQUEST_DEADLINE;
        thread::Builder::new().spawn(move || loop {
            match rx.recv_timeout(expires.saturating_duration_since(Instant::now())) {
                Ok(next) => expires = next,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => break expire(),
            }
        })?;
        Ok(Self(Some(tx)))
    }

    // server.py: def extend_deadline(self, request, seconds)
    fn extend_deadline(&self, duration: Duration) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(Instant::now() + duration);
        }
    }

    // server.py: def release_deadline(self, request)
    pub(crate) fn release_deadline(&mut self) {
        self.0 = None;
    }
}

#[test]
// server.py: def extend_deadline(self, request, seconds)
fn replacement_deadline_expires_or_cancels() {
    let arm = || {
        let (tx, rx) = mpsc::channel();
        let timer = Deadline::arm(move || {
            let _ = tx.send(());
        })
        .unwrap();
        (timer, rx)
    };
    let (timer, expired) = arm();
    timer.extend_deadline(crate::suite_monitor::suite_request_deadline());
    drop(timer);
    // The timer thread must release the callback without waiting out the budget.
    assert_eq!(
        expired.recv_timeout(http::SOCKET_TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );

    let (timer, expired) = arm();
    timer.extend_deadline(Duration::ZERO);
    assert_eq!(expired.recv_timeout(http::SOCKET_TIMEOUT), Ok(()));
}

// server.py: def stream(self)
pub fn stream_chunk(data: Option<&Value>, sequence: u64) -> Option<Vec<u8>> {
    match data {
        None => Some(b": alive\n\n".to_vec()),
        Some(row) if check_json(row, false).is_ok() => Some(
            format!(
                "id: {sequence}\nevent: snapshot\ndata: {}\n\n",
                json::dumps(row, json::DUMPS_COMPACT)
            )
            .into_bytes(),
        ),
        Some(_) => None,
    }
}

// server.py: def reply(self, status, payload, mime)
fn reason(status: u16) -> &'static str {
    match status {
        200 | 202 | 400 | 401 | 403 | 404 | 405 | 413 | 414 | 431 | 501 | 505 => {
            http::reason(status)
        }
        201 => "Created",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        402 => "Payment Required",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a Teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => "",
    }
}
