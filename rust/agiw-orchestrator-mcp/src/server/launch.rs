use super::handler::{self, MonitorServer};
use super::*;
use crate::argparse::{self, Parsed};
use crate::auto_unload::{self, AutoUnloader, CallbackError};
use crate::inference_collect::Outcome;
use crate::json;
use crate::mem_guard_cli::level_file;
use crate::mem_guard_probes::LevelFile;
use crate::py_int::PyInt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_millis(450);

// server.py: def write_endpoint(port, path=None)
pub fn write_endpoint(port: u16, path: &Path, now: f64) {
    let write = || -> io::Result<()> {
        let parent = path.parent().unwrap();
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(parent)?;
        let pid = std::process::id();
        let tmp = path.with_file_name(format!(".endpoint-{pid}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW)
            .mode(0o600)
            .open(&tmp)?;
        let record = Value::object(vec![
            ("port", num(port.into())),
            ("pid", Value::integer(pid.into())),
            ("startedUnix", Float(format!("{now:.3}").parse().unwrap())),
        ]);
        let body = json::dumps(
            &record,
            json::Dumps {
                separators: json::DEFAULT,
                ..json::DUMPS_COMPACT
            },
        );
        file.write_all(body.as_bytes())?;
        drop(file);
        fs::rename(tmp, path)
    };
    drop(write());
}

pub struct JobHost {
    pub routes: handler::CheckJobs,
    pub available: bool,
    pub close: Box<dyn FnOnce()>,
}

pub struct SampleContext {
    pub stop: Arc<AtomicBool>,
    pub server: Weak<MonitorServer>,
    pub auto: Option<Arc<AutoUnloader>>,
    pub publisher: Option<Publisher>,
}

pub trait Services: PeerFeed {
    // server.py: def main()
    fn options(&self, store: &Arc<SnapshotStore>, l2_open: bool) -> handler::Options;
    // server.py: def open_check_jobs(path)
    fn open_host(&self, path: &Path) -> JobHost;
    // server.py: def memory_guard(**options)
    fn guard(&self, level: LevelFile) -> Result<(), &'static str>;
    // server.py: def shutdown(*_)
    fn close_guard(&self);
    // server.py: def main()
    fn runtime(&self, context: SampleContext) -> impl sample::Runtime + Send + 'static;
    // server.py: def fresh_route()
    fn route_read(&self) -> Outcome<Value>;
    // server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
    fn install_read(&self, root: &Path) -> Value;
    // server.py: def shutdown(*_)
    fn cancel_probe(&self);
    // server.py: def main()
    fn stop_probe(&self, timeout: Duration);
}

// server.py: def main()
fn auto_unloader(
    home: &Path,
    server: &Arc<MonitorServer>,
    services: Arc<impl Services>,
) -> Arc<AutoUnloader> {
    let lock = home.join(".local/state/codemode-router/owner.lock");
    let weak = Arc::downgrade(server);
    let owner = Arc::clone(&services);
    let closed = || CallbackError::Exception("RuntimeError".into());
    let mut options = auto_unload::Options::new(home, move |instance| {
        let server = weak.upgrade().ok_or_else(closed)?;
        let owner = Arc::clone(&owner);
        let lock = lock.clone();
        let guard = Box::new(move || {
            router_unload_guard(
                &lock,
                || owner.route_read(),
                |root| owner.install_read(root),
            )
        });
        server
            .model_control
            .request(&s("unload"), &s(instance), Some(guard), None)
            .map_err(|e| match e.status {
                Some(status) => CallbackError::Refused {
                    status: PyInt::from_i128(status.into()),
                    message: e.message,
                },
                None => CallbackError::Exception(e.class.into()),
            })
    });
    let status = Arc::downgrade(server);
    options.status_fn = Some(Box::new(move || {
        Ok(status.upgrade().ok_or_else(closed)?.model_control.read())
    }));
    let busy = Arc::downgrade(server);
    options.busy_fn = Some(Box::new(move || {
        let server = busy.upgrade().ok_or_else(closed)?;
        Ok(handler::monitor_busy(&server).map_or(Null, s))
    }));
    options.route_check_fn = Some(Box::new(move || {
        services
            .route_read()
            .map_err(|err| CallbackError::Exception(err.code.to_owned()))
    }));
    let auto = Arc::new(AutoUnloader::new(options));
    server.set_auto_unloader(auto.clone());
    auto
}

#[derive(Default)]
struct LinkSlot {
    closed: bool,
    link: Option<LockedPeerLink>,
}

impl LinkSlot {
    // server.py: def bring_up_link()
    fn bring_up(
        slot: Arc<Mutex<Self>>,
        feed: Arc<impl PeerFeed>,
        store: Arc<SnapshotStore>,
        publisher: Option<Publisher>,
    ) {
        let link = start_peer_link(feed, store, publisher.as_deref(), drop);
        let mut guard = slot.lock().unwrap();
        if guard.closed {
            drop(guard);
            if let Some(link) = link {
                drop(stop_peer_link(link));
            }
        } else {
            guard.link = link;
        }
    }

    // server.py: def main()
    fn close(slot: &Mutex<Self>) {
        let mut guard = slot.lock().unwrap();
        guard.closed = true;
        let link = guard.link.take();
        drop(guard);
        if let Some(link) = link {
            drop(stop_peer_link(link));
        }
    }
}

// server.py: def shutdown(*_)
fn cancel(server: &MonitorServer) {
    if let Some(repair) = &server.repair {
        repair.cancel();
    }
    server
        .model_control
        .cancel(None)
        .expect("cancel current operation");
}

// server.py: def shutdown(*_)
fn shutdown(server: &MonitorServer, services: &impl Services, stop: &AtomicBool, guard: bool) {
    stop.store(true, Ordering::Release);
    server.stop_streams();
    services.cancel_probe();
    cancel(server);
    if guard {
        services.close_guard();
    }
    server.shutdown();
}

// server.py: def watch_parent()
pub fn watch_parent(parent: i32, elapsed: Duration, current: impl FnOnce() -> i32) -> bool {
    parent != 0 && elapsed >= Duration::from_secs(2) && current() != parent
}

// server.py: def main()
pub fn bind_error(port: u16, error: io::Error) -> Parsed {
    let reason = error
        .raw_os_error()
        .map(agiw_posix_sys::strerror)
        .unwrap_or_else(|| error.to_string());
    Parsed::Exit {
        code: 1,
        stdout: String::new(),
        stderr: format!(
            "server.py: cannot bind to 127.0.0.1:{port} ({reason}); try another --port\n"
        ),
    }
}

// server.py: def main()
pub fn launch_options(
    mut options: handler::Options,
    home: &Path,
    l2_open: bool,
    capability: Option<String>,
    durable: bool,
    jobs: Option<&JobHost>,
) -> handler::Options {
    options.home = Some(PathBuf::from(home));
    options.l2_open = l2_open;
    options.control_capability = capability;
    options.controls_enabled = Arc::new(mac_online_code_controls_enabled);
    options.journal_path =
        durable.then(|| home.join(".local/state/inference-monitor/model-operation.json"));
    options.check_jobs = jobs.map(|host| host.routes.clone());
    options
}

// server.py: def main()
pub fn main(
    args: &[String],
    columns: Option<&str>,
    home: &Path,
    stream: impl BufRead,
    mut startup: impl Write,
    mut status: impl Write,
    services: Arc<impl Services>,
) -> Parsed {
    let parsed = cli::parse_args(args, columns);
    let Parsed::Namespace(ns) = parsed else {
        return parsed;
    };
    let parent = match &ns["parent_pid"] {
        argparse::Value::None => 0,
        value => value.as_int().lexeme().parse().unwrap_or(-1),
    };
    let port = ns["port"].as_int().lexeme().parse().unwrap();
    let store = Arc::new(SnapshotStore::new());
    let l2_open = ns["l2_open"].as_bool();
    let capability = cli::read_native_capability(parent, stream);
    let jobs = handler::open_check_jobs(ns["check_jobs_config"].as_str().map(Path::new), |path| {
        services.open_host(path)
    });
    let options = launch_options(
        services.options(&store, l2_open),
        home,
        l2_open,
        capability,
        ns["durable_model_control"].as_bool(),
        jobs.as_ref(),
    );
    let server = match MonitorServer::new(port, store.clone(), options) {
        Ok(server) => server,
        Err(e) => {
            if let Some(host) = jobs {
                (host.close)();
            }
            return bind_error(port, e);
        }
    };
    let port = server.port();
    let Ok((peers, publisher)) = peer_options(
        services.as_ref(),
        ns["publish_status"].as_bool(),
        ns["peer_link"].as_bool(),
        ns["config"].as_str().map(Path::new),
        Some(port),
    ) else {
        drop(server);
        if let Some(host) = jobs {
            (host.close)();
        }
        return cli::config_error(columns);
    };
    if let Some(host) = &jobs {
        let state = if host.available { "ok" } else { "error" };
        writeln!(status, "{{\"checkJobs\": \"{state}\"}}").expect("check-job status");
        status.flush().expect("check-job status");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let level = level_file(
        &home.join(".local/state/agiw/mem-guard"),
        store::wall_time,
        &Null,
    );
    let guard = memory_guard(|| services.guard(level), drop).is_some();
    let auto =
        (parent != 0 && parent == agiw_posix_sys::getppid() && mac_online_code_controls_enabled())
            .then(|| auto_unloader(home, &server, services.clone()));
    let mut runtime = services.runtime(SampleContext {
        stop: stop.clone(),
        server: Arc::downgrade(&server),
        auto: auto.clone(),
        publisher: publisher.clone(),
    });
    let samples = store.clone();
    thread::spawn(move || {
        sample(
            &samples,
            &mut runtime,
            None,
            sample::TICK,
            sample::FULL_INTERVAL,
        )
    });
    agiw_posix_sys::server::record_shutdown();
    let weak = Arc::downgrade(&server);
    let watching = stop.clone();
    let owner = services.clone();
    thread::spawn(move || {
        let mut last = Instant::now();
        while !watching.load(Ordering::Acquire) {
            let elapsed = last.elapsed();
            if agiw_posix_sys::interrupted()
                || watch_parent(parent, elapsed, agiw_posix_sys::getppid)
            {
                if let Some(server) = weak.upgrade() {
                    shutdown(&server, owner.as_ref(), &watching, guard);
                }
                return;
            }
            if elapsed >= Duration::from_secs(2) {
                last = Instant::now();
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    writeln!(
        startup,
        "{{\"port\": {port}, \"pid\": {}}}",
        std::process::id()
    )
    .expect("startup protocol");
    startup.flush().expect("startup protocol");
    write_endpoint(
        port,
        &home.join(".local/state/inference-monitor/endpoint.json"),
        store::wall_time(),
    );
    let slot = Arc::new(Mutex::new(LinkSlot::default()));
    if get(&peers, "lanLink").truthy() {
        let (feed, publisher, slot) = (services.clone(), publisher.clone(), slot.clone());
        thread::Builder::new()
            .name("agiw-peer-link-start".into())
            .spawn(move || LinkSlot::bring_up(slot, feed, store, publisher))
            .expect("peer startup");
    }
    server.serve_forever();
    stop.store(true, Ordering::Release);
    if let Some(auto) = auto {
        auto.close();
    }
    if guard {
        services.close_guard();
    }
    cancel(&server);
    LinkSlot::close(&slot);
    if let Some(publisher) = publisher {
        publisher.close();
    }
    services.stop_probe(WAIT);
    if let Some(repair) = &server.repair {
        repair.join(WAIT);
    }
    server
        .model_control
        .join(&Float(0.45), None)
        .expect("model cleanup");
    drop(server);
    if let Some(host) = jobs {
        (host.close)();
    }
    Parsed::Exit {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    }
}
