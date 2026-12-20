use crate::eci_fast_check::values::s;
use crate::inference_collect::{iso, Outcome, ProbeError};
use crate::inference_stats::{record, records, required};
use crate::json::Value::{self, Array, Float, Null, Object};
use crate::live_feed::Sources;
use crate::live_feed_sources::LiveFeedSources;
use crate::machine_state::machines_summary;
use crate::py_int::PyInt;
use crate::telemetry::{afm_source, windows_live_feed};
use crate::telemetry_canary::canary;
use crate::telemetry_inventory::{
    flag_oversized_inventory, inventory_complete, API_HOST, API_PORT_ENV,
};
use crate::telemetry_inventory_collect::{collect_lmstudio_inventory, FetchError};
use crate::telemetry_jev::{last_jev_judgment, JevCache};
use crate::telemetry_live::{
    afm_status, collect_lms_activity, inventory_listener, listener_executable,
    lms_server_status_with_path, system_run, CommandOutcome, CommandSpec, LmsStatusCache,
    TelemetryRoots,
};
use crate::telemetry_records::{integer, json_object, TelemetryError};
use crate::telemetry_route_components::{route_components_with, RouteContext};
use crate::telemetry_windows_worker_live::WindowsWorker;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Row = (Value, Value);
type FeedReader<T> = Box<dyn Fn(&mut LiveFeedSources, &Value) -> Outcome<T> + Send + Sync>;
type InventoryHttp = Box<dyn Fn(u16) -> Result<Value, FetchError> + Send + Sync>;
type NisiReader = Box<dyn Fn(&Value) -> Outcome<Row> + Send + Sync>;
pub type Sampler = Arc<dyn Fn(&mut LiveFeedSources) -> Outcome<Value> + Send + Sync>;

pub struct Readers {
    pub roots: TelemetryRoots,
    pub wall: Box<dyn Fn() -> f64 + Send + Sync>,
    pub monotonic: Box<dyn Fn() -> f64 + Send + Sync>,
    pub path: Box<dyn Fn() -> Option<OsString> + Send + Sync>,
    pub port_env: Box<dyn Fn() -> Option<String> + Send + Sync>,
    pub run: Box<dyn Fn(&CommandSpec) -> CommandOutcome + Send + Sync>,
    pub executable: Box<dyn Fn(PyInt) -> Option<PathBuf> + Send + Sync>,
    pub http: InventoryHttp,
    pub worker: Box<dyn Fn(f64) -> Row + Send + Sync>,
    pub headless: FeedReader<Value>,
    pub peers: Box<dyn Fn(f64) -> Outcome<Vec<Value>> + Send + Sync>,
    pub jobs: FeedReader<Row>,
    pub nisi: NisiReader,
}

pub struct Collector {
    readers: Readers,
    status: Mutex<LmsStatusCache>,
    jev: Mutex<JevCache>,
}

// telemetry.py: def _bounded_http(endpoint=None)
fn fetch_error(kind: ErrorKind) -> FetchError {
    match kind {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => FetchError::Timeout,
        ErrorKind::ConnectionRefused => FetchError::Refused,
        ErrorKind::InvalidData => FetchError::Other,
        _ => FetchError::Os,
    }
}

// telemetry.py: def _bounded_http(endpoint=None)
pub(crate) fn bounded_http(port: u16) -> Result<Value, FetchError> {
    const LIMIT: usize = 2 * 1024 * 1024;
    let timeout = Duration::from_secs(1);
    let deadline = Instant::now() + timeout;
    let result = (|| {
        let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)
            .map_err(|e| fetch_error(e.kind()))?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(FetchError::Timeout)?;
        stream
            .set_write_timeout(Some(remaining))
            .map_err(|e| fetch_error(e.kind()))?;
        let authority = if port == 80 {
            API_HOST.to_owned()
        } else {
            format!("{API_HOST}:{port}")
        };
        let request = format!(
            "GET /api/v1/models HTTP/1.1\r\nHost: {authority}\r\nAccept-Encoding: identity\r\nAccept: application/json\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| fetch_error(e.kind()))?;
        let response = crate::http_client::read_response(stream, LIMIT + 1, Some(deadline))
            .map_err(fetch_error)?;
        if response.status != 200 {
            return Err(FetchError::Os);
        }
        if response.body.len() > LIMIT {
            return Err(FetchError::Oversize);
        }
        json_object(&response.body, LIMIT).map_err(|error| match error {
            TelemetryError("JSONDECODEERROR" | "UNICODEDECODEERROR") => FetchError::NonJson,
            _ => FetchError::Other,
        })
    })();
    if Instant::now() >= deadline {
        Err(FetchError::Timeout)
    } else {
        result
    }
}

impl Readers {
    // telemetry.py: def collect_snapshot()
    pub fn system(roots: TelemetryRoots) -> Outcome<Self> {
        Ok(Self::with_worker(roots, WindowsWorker::production()?))
    }

    // telemetry.py: def collect_snapshot()
    pub fn with_worker(roots: TelemetryRoots, worker: Arc<WindowsWorker>) -> Self {
        let start = Instant::now();
        let home = roots.home.clone();
        Self {
            roots,
            wall: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64())
            }),
            monotonic: Box::new(move || start.elapsed().as_secs_f64()),
            path: Box::new(|| std::env::var_os("PATH")),
            port_env: Box::new(|| {
                std::env::var_os(API_PORT_ENV).map(|s| s.into_string().unwrap_or_default())
            }),
            run: Box::new(system_run),
            executable: Box::new(listener_executable),
            http: Box::new(bounded_http),
            worker: Box::new(move |now| worker.windows_worker(now)),
            headless: Box::new(LiveFeedSources::windows_headless),
            peers: Box::new(|now| Ok(crate::peer_feed::peer_feeds(now))),
            jobs: Box::new(LiveFeedSources::windows_jobs),
            nisi: Box::new(move |now| {
                crate::nisi_v02::collect_nisi_v02(now, &home).map_err(|e| ProbeError {
                    code: e.code,
                    message: e.message.into(),
                })
            }),
        }
    }

    // telemetry.py: def _inventory_listener(port)
    fn listener(&self, port: i128) -> Option<Value> {
        let (pid, kind, path) = inventory_listener(
            &mut &self.run,
            &mut &self.executable,
            &self.roots,
            u16::try_from(port).ok()?,
        )?;
        Some(Array(vec![Value::Integer(pid.lexeme()), s(kind), s(path)]))
    }
}

// telemetry.py: def _headless_or_unknown(sampled)
fn headless_or_unknown(result: Outcome<Value>) -> Value {
    result.unwrap_or_else(|_| {
        Value::object(vec![
            ("state", s("unknown")),
            ("reason", s("mode file unreadable")),
            ("expiresInSeconds", Null),
            ("grantedBy", Null),
        ])
    })
}

// telemetry.py: def _peers_or_error(sampled)
fn peers_or_error(result: Outcome<Vec<Value>>) -> Value {
    Array(result.unwrap_or_else(|_| {
        vec![Value::object(vec![
            ("feed", Null),
            (
                "source",
                Value::object(vec![
                    ("id", s("windows-telemetry")),
                    ("host", s("windows")),
                    ("platform", s("windows")),
                    ("state", s("error")),
                    ("trust", s("unverified")),
                    ("reasonCode", s("read_error")),
                    ("ageSeconds", Null),
                    ("detail", s("Peer feed reader failed")),
                ]),
            ),
        ])]
    }))
}

// telemetry.py: def _windows_jobs_or_error(sampled)
fn windows_jobs_or_error(result: Outcome<Row>) -> Row {
    result.unwrap_or_else(|_| {
        (
            Value::object(vec![
                ("schemaVersion", Value::integer(1)),
                ("journal", s("invalid")),
                ("inFlight", Array(vec![])),
                ("recent", Array(vec![])),
                ("lastSuccess", Null),
                ("clientsRecent", Object(vec![])),
            ]),
            Value::object(vec![
                ("id", s("windows-jobs")),
                ("label", s("Windows jobs")),
                ("state", s("error")),
                ("ageSeconds", Null),
                ("detail", s("Windows job journal reader failed")),
            ]),
        )
    })
}

// telemetry.py: def _nisi_v02_or_unknown(sampled, observed)
fn nisi_v02_or_unknown(result: Outcome<Row>, observed: &Value) -> Row {
    result.unwrap_or_else(|_| {
        (
            Value::object(vec![
                ("schemaVersion", Value::integer(1)),
                ("observedAt", observed.clone()),
                ("integration", s("private-local-orchestration-route")),
                ("version", Null),
                ("commit", Null),
                ("runtimeIntegrity", s("UNKNOWN")),
                ("hostBinding", s("UNKNOWN")),
                ("driftedHostFiles", Array(vec![])),
                ("activationStatus", s("UNKNOWN")),
                ("activationVerifiedAt", Null),
                ("activationAgeSeconds", Null),
                ("activationProbe", Null),
                ("liveInference", s("UNKNOWN")),
                ("workflowAcceptance", s("UNKNOWN")),
                ("releaseAcceptance", s("NOT_ESTABLISHED")),
            ]),
            Value::object(vec![
                ("id", s("nisi-v02-runtime")),
                ("label", s("Nisi Inference private runtime")),
                ("state", s("error")),
                ("ageSeconds", Null),
                (
                    "detail",
                    s("Private Nisi Inference evidence reader unavailable"),
                ),
            ]),
        )
    })
}

impl Collector {
    // telemetry.py: def collect_snapshot()
    pub fn new(readers: Readers) -> Self {
        Self {
            readers,
            status: Mutex::new(LmsStatusCache {
                next_check: f64::NEG_INFINITY,
                value: None,
            }),
            jev: Mutex::new(JevCache::new()),
        }
    }

    // telemetry.py: def collect_snapshot()
    pub fn into_sampler(self) -> Sampler {
        Arc::new(move |live| self.collect_snapshot(live))
    }

    // telemetry.py: def _collect_lmstudio_inventory(sampled, sources, models_by_id)
    fn inventory(&self, sampled: f64, models: &mut Value) -> Value {
        let r = &self.readers;
        let status = lms_server_status_with_path(
            &mut &r.run,
            &mut &r.monotonic,
            &r.roots,
            &r.path,
            &mut self.status.lock().expect("LMS status cache"),
        );
        let mut rows = Vec::new();
        collect_lmstudio_inventory(
            sampled,
            &mut rows,
            models,
            status.as_ref(),
            (r.port_env)().as_deref(),
            &mut |port| r.listener(port),
            &mut |endpoint| {
                if endpoint.get("host").and_then(Value::as_str) != Some(API_HOST) {
                    return Err(FetchError::Other);
                }
                let port = integer(endpoint.get("port"), 1, 65535).ok_or(FetchError::Other)?;
                (r.http)(port as u16)
            },
        );
        Array(rows)
    }

    // telemetry.py: def collect_snapshot()
    pub fn collect_snapshot(&self, live: &mut LiveFeedSources) -> Outcome<Value> {
        let r = &self.readers;
        let roots = &r.roots;
        let sampled = (r.wall)();
        let now = Float(sampled);
        let observed = iso(&now)?;
        let mut models = Object(vec![]);
        let mut sources = self.inventory(sampled, &mut models);
        let instances = collect_lms_activity(
            &mut &r.run,
            roots,
            (r.path)().as_deref(),
            sampled,
            &mut sources,
            &mut models,
        );
        flag_oversized_inventory(&mut sources, &models);
        let Array(rows) = &mut sources else {
            return Err(ProbeError::new("expected inventory sources"));
        };
        let afm = afm_status(&roots.home.join("bin/afm"), roots.uid).map_err(|e| ProbeError {
            code: e.0,
            message: "invalid AFM path".into(),
        })?;
        rows.push(afm_source(&afm));

        let router_at = Float((r.wall)());
        let router = live.observe_router(&router_at)?;
        let (mut pipeline, mut source) = live.pipeline(&router_at, &router)?;
        let mut mode = live.online_code_mode(&now, &observed, &router)?;
        live.mark_live_route(&mut pipeline, &mut source, &mut mode)?;
        rows.push(source);
        let (mut worker, worker_source) = (r.worker)(sampled);
        let headless = headless_or_unknown((r.headless)(live, &now));
        record(&worker)?;
        worker.set("headless", headless);
        rows.push(worker_source);
        let peers = peers_or_error((r.peers)(sampled));
        for entry in records(&peers)? {
            let source = required(entry, "source")?;
            record(source)?;
            rows.push(source.clone());
        }
        let windows_live = windows_live_feed(&peers).unwrap_or(Null);
        let (jobs, jobs_source) = windows_jobs_or_error((r.jobs)(live, &now));
        let (ledger, ledger_source) = canary(
            &roots.home.join(".local/state/nisi-canary"),
            roots.uid,
            sampled,
        );
        rows.push(ledger_source);
        let (nisi, nisi_source) = nisi_v02_or_unknown((r.nisi)(&now), &observed);
        rows.push(nisi_source);
        rows.push(jobs_source);
        let complete = inventory_complete(&mut sources, &models);
        let Object(entries) = &models else {
            return Err(ProbeError::new("expected model inventory"));
        };
        let mut snapshot = Value::object(vec![
            ("schemaVersion", Value::integer(1)),
            ("host", s("mac")),
            ("observedAt", observed),
            ("sampledAt", now),
            (
                "models",
                Array(entries.iter().take(256).map(|(_, v)| v.clone()).collect()),
            ),
            ("localInstanceObservations", instances),
            ("afm", afm),
            ("sources", sources),
            ("pipeline", pipeline),
            ("onlineCodeMode", mode),
            ("windowsWorker", worker),
            ("windowsLive", windows_live),
            ("windowsJobs", jobs),
            ("canary", ledger),
            ("nisiV02", nisi),
            ("pair", Null),
        ]);
        let machines = machines_summary(&snapshot, &peers).map_err(|code| ProbeError {
            code,
            message: "invalid machine summary".into(),
        })?;
        let local = records(&machines)?
            .first()
            .ok_or_else(|| ProbeError::new("missing local summary"))?;
        let context = RouteContext {
            jev_opt_in: &roots.home.join(".config/chami-intake/typesafe.env"),
            uid: roots.uid,
            inventory_complete: complete,
            models_complete: required(local, "modelsComplete")?.truthy(),
        };
        snapshot.set("machines", machines);
        let components = route_components_with(
            &context,
            required(&snapshot, "pipeline")?,
            required(&snapshot, "nisiV02")?,
            &models,
            || {
                last_jev_judgment(
                    &mut self.jev.lock().expect("Jev archive cache"),
                    &roots.router_root,
                    roots.uid,
                    sampled,
                )
            },
        )
        .map_err(|e| ProbeError {
            code: e.code,
            message: e.message.into(),
        })?;
        snapshot.set("components", Array(components));
        Ok(snapshot)
    }
}
