mod diagnostic;
mod startup;
pub use diagnostic::bring_up_link;
pub use startup::announce_port;

use super::handler::{self, MonitorServer};
use super::*;
use crate::agiw_monitor::Program;
use crate::argparse::{self, Parsed};
use crate::auto_unload::{self, AutoUnloader, CallbackError};
use crate::inference_collect::Outcome;
use crate::json;
use crate::mem_guard_cli::level_file;
use crate::mem_guard_probes::LevelFile;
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
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing endpoint directory"))?;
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

#[derive(Clone)]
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
    // server.py: def open_check_jobs(path)
    fn open_monitor_host(&self, path: &Path) -> JobHost {
        self.open_host(path)
    }
    // server.py: def memory_guard(**options)
    fn guard(&self, level: LevelFile) -> Result<(), &'static str>;
    // server.py: def shutdown(*_)
    fn close_guard(&self);
    // server.py: def main()
    fn sampler(
        &self,
        context: SampleContext,
    ) -> impl FnOnce(&SnapshotStore) -> Outcome<()> + Send + 'static;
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
        server.request_auto_unload(instance, guard)
    });
    let status = Arc::downgrade(server);
    options.status_fn = Some(Box::new(move || {
        Ok(status.upgrade().ok_or_else(closed)?.model_control.read())
    }));
    let busy = Arc::downgrade(server);
    options.busy_fn = Some(Box::new(move || {
        let server = busy.upgrade().ok_or_else(closed)?;
        handler::monitor_busy(&server)
            .map(|reason| reason.map_or(Null, s))
            .map_err(|error| CallbackError::Exception(error.class.into()))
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
        let link = bring_up_link(feed, store, publisher.as_deref(), io::stderr());
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            drop(guard);
            if let Some(row) = link.and_then(stop_peer_link) {
                stderr_diagnostic(row);
            }
        } else {
            guard.link = link;
        }
    }

    // server.py: def main()
    fn close(slot: &Mutex<Self>) {
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        let link = guard.link.take();
        drop(guard);
        if let Some(row) = link.and_then(stop_peer_link) {
            stderr_diagnostic(row);
        }
    }
}

// server.py: def shutdown(*_)
fn cancel(server: &MonitorServer) {
    if let Some(repair) = &server.repair {
        repair.cancel();
    }
    drop(server.model_control.cancel(None));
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

fn watch_shutdown(
    stop: &AtomicBool,
    mut requested: impl FnMut(Duration) -> bool,
    close: impl FnOnce(),
) {
    let mut last = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let elapsed = last.elapsed();
        if crate::catch_panic(|| requested(elapsed)).unwrap_or(false) {
            // Shutdown may have stopped sampling or partially closed the guard.
            crate::catch_panic(close).unwrap_or_else(|_| std::process::exit(1));
            return;
        }
        if elapsed >= Duration::from_secs(2) {
            last = Instant::now();
        }
        thread::sleep(Duration::from_millis(20));
    }
}

// A panic outside sample's per-tick boundary needs a new runtime.
fn run_sampler(store: &SnapshotStore, stop: &AtomicBool, mut run: impl FnMut() -> Outcome<()>) {
    while crate::catch_panic(&mut run).is_err() {
        store.invalidate();
        thread::sleep(Duration::from_secs_f64(sample::TICK));
        if stop.load(Ordering::Acquire) {
            break;
        }
    }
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
    mut stream: impl BufRead,
    mut startup: impl Write,
    mut status: impl Write,
    services: Arc<impl Services>,
) -> Parsed {
    let parsed = cli::parse_args(args, columns);
    let Parsed::Namespace(ns) = parsed else {
        return parsed;
    };
    let mut program = Program {
        home,
        columns,
        stdin: &mut stream,
        stdout: &mut startup,
        stderr: &mut status,
        stop: None,
    };
    launch(&mut program, ns, services).unwrap_or_else(|error| Parsed::Exit {
        code: 1,
        stdout: String::new(),
        stderr: format!("{}\n", crate::agiw_monitor::startup_error(&error)),
    })
}

// server.py: def main()
pub(crate) fn launch(
    program: &mut Program<'_>,
    ns: argparse::Namespace,
    services: Arc<impl Services>,
) -> io::Result<Parsed> {
    let home = program.home;
    let path = |key: &str| {
        ns[key]
            .as_pystr()
            .map(crate::python_str::fsencode)
            .transpose()
            .map_err(io::Error::other)
            .map(|name| name.map(PathBuf::from))
    };
    let config = path("config")?;
    let jobs_config = path("check_jobs_config")?;
    let parent = cli::parent_pid(&ns);
    let port = ns["port"]
        .as_int()
        .lexeme()
        .parse()
        .map_err(io::Error::other)?;
    let store = Arc::new(SnapshotStore::new());
    let l2_open = ns["l2_open"].as_bool();
    let capability = cli::try_read_native_capability(parent, &mut *program.stdin)?;
    let jobs = handler::open_check_jobs(jobs_config.as_deref(), |path| {
        services.open_monitor_host(path)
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
            return Ok(bind_error(port, e));
        }
    };
    let port = server.port();
    let Ok((peers, publisher)) = peer_options(
        services.as_ref(),
        ns["publish_status"].as_bool(),
        ns["peer_link"].as_bool(),
        config.as_deref(),
        Some(port),
    ) else {
        drop(server);
        if let Some(host) = jobs {
            (host.close)();
        }
        return Ok(cli::config_error(program.columns));
    };
    if let Some(host) = &jobs {
        let state = if host.available { "ok" } else { "error" };
        if let Err(error) = writeln!(program.stderr, "{{\"checkJobs\": \"{state}\"}}")
            .and_then(|()| program.stderr.flush())
        {
            drop(server);
            if let Some(host) = jobs {
                (host.close)();
            }
            return Err(error);
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let null = Null;
    let level = level_file(
        &home.join(".local/state/agiw/mem-guard"),
        store::wall_time,
        &null,
    );
    let guard = memory_guard(
        || services.guard(level),
        |row| write_diagnostic(program.stderr, row),
    )
    .is_some();
    let auto =
        (parent != 0 && parent == agiw_posix_sys::getppid() && mac_online_code_controls_enabled())
            .then(|| auto_unloader(home, &server, services.clone()));
    let slot = Arc::new(Mutex::new(LinkSlot::default()));
    let result = (|| -> io::Result<Option<Parsed>> {
        let thread_error = |_| io::Error::other("RuntimeError: can't start new thread");
        let context = SampleContext {
            stop: stop.clone(),
            server: Arc::downgrade(&server),
            auto: auto.clone(),
            publisher: publisher.clone(),
        };
        let owner = services.clone();
        let sampler = owner.sampler(context.clone());
        let samples = store.clone();
        thread::Builder::new()
            .stack_size(crate::http::THREAD_STACK)
            .spawn(move || {
                let mut next = Some(sampler);
                run_sampler(&samples, &context.stop, || match next.take() {
                    Some(run) => run(&samples),
                    None => owner.sampler(context.clone())(&samples),
                });
            })
            .map_err(thread_error)?;
        let manual = program.stop.clone();
        if manual.is_none() {
            agiw_posix_sys::server::record_shutdown()?;
        }
        let weak = Arc::downgrade(&server);
        let watching = stop.clone();
        let owner = services.clone();
        thread::Builder::new()
            .spawn(move || {
                watch_shutdown(
                    &watching,
                    |elapsed| {
                        manual.as_ref().map_or_else(
                            agiw_posix_sys::interrupted,
                            crate::agiw_monitor::Stop::requested,
                        ) || watch_parent(parent, elapsed, agiw_posix_sys::getppid)
                    },
                    || {
                        if let Some(server) = weak.upgrade() {
                            shutdown(&server, owner.as_ref(), &watching, guard);
                        }
                    },
                );
            })
            .map_err(thread_error)?;
        if let Some(exit) = announce_port(&mut *program.stdout, port)? {
            return Ok(Some(exit));
        }
        write_endpoint(
            port,
            &home.join(".local/state/inference-monitor/endpoint.json"),
            store::wall_time(),
        );
        if get(&peers, "lanLink").truthy() {
            let (feed, publisher, slot) = (services.clone(), publisher.clone(), slot.clone());
            thread::Builder::new()
                .name("agiw-peer-link-start".into())
                .spawn(move || LinkSlot::bring_up(slot, feed, store, publisher))
                .map_err(thread_error)?;
        }
        server.serve(Duration::from_millis(250)).map(|()| None)
    })();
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
    let joined = server.model_control.join(&Float(0.45), None);
    server.server_close();
    drop(server);
    if let Some(host) = jobs {
        (host.close)();
    }
    if let Some(exit) = result? {
        return Ok(exit);
    }
    joined.map_err(|err| {
        io::Error::other(format!(
            "{}: {}",
            err.class,
            crate::python_str::fs_text(&err.message, None)
        ))
    })?;
    Ok(Parsed::Exit {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    })
}

#[test]
fn sampler_panic_outside_tick_invalidates_before_restart() {
    let store = SnapshotStore::new().with_retained_snapshot(s("previous"));
    let start = Instant::now();
    let mut attempts = 0;
    let mut recovered = false;
    run_sampler(&store, &AtomicBool::new(false), || {
        attempts += 1;
        if attempts == 1 {
            panic!("wait");
        }
        recovered = store.latest().unwrap().is_none();
        Ok(())
    });
    assert!(recovered);
    assert!(start.elapsed() >= Duration::from_secs_f64(sample::TICK));
    assert_eq!(attempts, 2);
}

#[test]
fn panic_during_watcher_shutdown_exits_process() {
    if std::env::var_os("AGIW_TEST_SHUTDOWN_PANIC").is_some() {
        watch_shutdown(
            &AtomicBool::new(false),
            |_| true,
            || panic!("guard shutdown"),
        );
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "server::launch::panic_during_watcher_shutdown_exits_process",
        ])
        .env("AGIW_TEST_SHUTDOWN_PANIC", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[test]
fn watcher_retries_panicking_parent_check_after_delay() {
    let mut calls = 0;
    let mut closed = false;
    let start = Instant::now();
    watch_shutdown(
        &AtomicBool::new(false),
        |_| {
            calls += 1;
            assert_ne!(calls, 1);
            true
        },
        || closed = true,
    );
    assert!(closed && calls == 2);
    assert!(start.elapsed() >= Duration::from_millis(20));
}
