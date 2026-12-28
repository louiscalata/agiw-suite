use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::json::Value;
use crate::online_code_repair::{count_stuck_readers, WINDOWS_WORKER_IO_LOCK};
use crate::remote_machines::wall_time;
use crate::telemetry_live::{bounded_command, system_run, system_run_os, CommandSpec};
use crate::telemetry_windows_probe::{windows_worker_probe_locked, ProbeObserved, ProbeSignal};
use crate::telemetry_windows_worker::{
    apply_probe_result, windows_worker_poll, windows_worker_projection,
    windows_worker_start_failed, worker_cache, RefreshOutcome,
};

static PRODUCTION: OnceLock<Arc<WindowsWorker>> = OnceLock::new();
static HOLD: AtomicBool = AtomicBool::new(false);
static WINDOWS_TOLERANCE: AtomicUsize = AtomicUsize::new(0);

struct Inner {
    cache: Value,
    thread: Option<Arc<JoinHandle<()>>>,
}

pub type ProbeClosure =
    dyn Fn(Arc<AtomicBool>) -> Result<Option<ProbeObserved>, ProbeSignal> + Send + Sync;
pub type ClockClosure = dyn Fn() -> f64 + Send + Sync;

pub struct WindowsWorker {
    probe: Box<ProbeClosure>,
    monotonic: Box<ClockClosure>,
    wall: Box<ClockClosure>,
    cancelled: Arc<AtomicBool>,
    state: Mutex<Inner>,
}

#[must_use]
pub struct WindowsWorkerHold {
    done: bool,
}

// telemetry.py: def _windows_worker_stuck_readers()
pub(crate) fn stuck_readers(
    home: &Path,
    uid: u32,
    cancel: Option<Arc<AtomicBool>>,
    budget: Duration,
) -> Option<usize> {
    let spec = CommandSpec {
        arguments: vec![
            "/bin/ps".into(),
            "-axo".into(),
            "uid=,state=,command=".into(),
            "-ww".into(),
        ],
        limit: 512 * 1024,
        timeout: budget.min(Duration::from_secs(1)),
        cancel,
        ok_codes: vec![0],
        merge_stderr: false,
        return_on_exit: false,
        kill_process_group: true,
        env_remove: vec![],
        env_set: vec![],
    };
    let listing = bounded_command(&mut system_run, &spec).ok()?;
    count_stuck_readers(&listing, home, uid)
}

// telemetry.py: def set_windows_worker_tolerance(count)
pub(crate) fn set_windows_worker_tolerance(count: Option<usize>) {
    WINDOWS_TOLERANCE.store(count.filter(|&n| n <= 10000).unwrap_or(0), Ordering::SeqCst);
}

// telemetry.py: def _windows_worker_reader_blocked()
pub(crate) fn reader_blocked(count: Option<usize>) -> bool {
    count.is_none_or(|count| count > WINDOWS_TOLERANCE.fetch_min(count, Ordering::SeqCst))
}

// telemetry.py: def _windows_worker(now)
pub fn windows_worker_held() -> bool {
    HOLD.load(Ordering::SeqCst)
}

// telemetry.py: def hold_windows_worker_probe(timeout)
pub(crate) fn hold_windows_worker_probe() -> WindowsWorkerHold {
    HOLD.store(true, Ordering::SeqCst);
    WindowsWorkerHold {
        done: PRODUCTION
            .get()
            .is_none_or(|worker| worker.wait_for_probe(Duration::from_secs(6), false)),
    }
}

impl WindowsWorker {
    // telemetry.py: def _windows_worker(now)
    pub fn new(
        probe: Box<ProbeClosure>,
        monotonic: Box<ClockClosure>,
        wall: Box<ClockClosure>,
    ) -> Arc<Self> {
        Arc::new(Self {
            probe,
            monotonic,
            wall,
            cancelled: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(Inner {
                cache: worker_cache(),
                thread: None,
            }),
        })
    }

    // telemetry.py: def _windows_worker_probe_locked()
    pub fn production() -> io::Result<Arc<Self>> {
        let home = std::env::home_dir()
            .ok_or_else(|| io::Error::other("RuntimeError: Could not determine home directory."))?;
        let home = worker_home(&home)?;
        Ok(Arc::clone(PRODUCTION.get_or_init(|| {
            let start = Instant::now();
            let command = home.join("bin/chami-dispatch");
            Self::new(
                Box::new(move |cancel| {
                    let uid = agiw_posix_sys::getuid();
                    let count = stuck_readers(
                        &home,
                        uid,
                        Some(Arc::clone(&cancel)),
                        Duration::from_secs(1),
                    );
                    windows_worker_probe_locked(
                        &mut system_run_os,
                        &command,
                        uid,
                        reader_blocked(count),
                        count,
                        Some(cancel),
                        &mut wall_time,
                    )
                }),
                Box::new(move || start.elapsed().as_secs_f64()),
                Box::new(wall_time),
            )
        })))
    }

    // telemetry.py: def _windows_worker_probe()
    fn probe_outcome(&self) -> RefreshOutcome {
        let Ok(_io) = WINDOWS_WORKER_IO_LOCK.try_lock() else {
            return RefreshOutcome::Busy;
        };
        match crate::catch_panic(|| (self.probe)(Arc::clone(&self.cancelled))) {
            Ok(Ok(observed)) => RefreshOutcome::Observed(observed),
            Ok(Err(signal)) => RefreshOutcome::Signal(signal),
            Err(_) => RefreshOutcome::Failed,
        }
    }

    // telemetry.py: def _windows_worker_refresh(cache)
    fn refresh(&self) {
        let outcome = self.probe_outcome();
        let mut state = self.state.lock().expect("worker cache");
        if matches!(outcome, RefreshOutcome::Failed) {
            state.cache = worker_cache();
        }
        apply_probe_result(&mut state.cache, outcome, &self.monotonic, &self.wall);
        state.cache.set("probeRunning", Value::Bool(false));
        if state
            .thread
            .as_ref()
            .is_some_and(|handle| handle.thread().id() == thread::current().id())
        {
            state.thread = None;
        }
    }

    // telemetry.py: def _windows_worker(now)
    pub fn windows_worker(self: &Arc<Self>, now: f64) -> (Value, Value) {
        let mut state = self.state.lock().expect("worker cache");
        let checked = (self.monotonic)();
        let cancelled = self.cancelled.load(Ordering::SeqCst);
        let held = !cancelled && windows_worker_held();
        if windows_worker_poll(&mut state.cache, cancelled, held, checked).start_probe {
            let worker = Arc::clone(self);
            let spawned = thread::Builder::new()
                .name("windows-worker-heartbeat".to_owned())
                .spawn(move || worker.refresh());
            state.thread = match spawned {
                Ok(handle) => Some(Arc::new(handle)),
                Err(_) => {
                    windows_worker_start_failed(&mut state.cache);
                    None
                }
            };
        }
        windows_worker_projection(&state.cache, windows_worker_held(), now)
    }

    // telemetry.py: def hold_windows_worker_probe(timeout)
    fn wait_for_probe(&self, timeout: Duration, on_self: bool) -> bool {
        let handle = self.state.lock().expect("worker cache").thread.clone();
        let Some(handle) = handle else {
            return true;
        };
        if handle.thread().id() == thread::current().id() {
            return on_self;
        }
        let start = Instant::now();
        while !handle.is_finished() {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return handle.is_finished();
            }
            thread::sleep(remaining.min(Duration::from_millis(1)));
        }
        true
    }

    // telemetry.py: def hold_windows_worker_probe(timeout)
    pub fn hold(&self, timeout: Duration) -> WindowsWorkerHold {
        HOLD.store(true, Ordering::SeqCst);
        WindowsWorkerHold {
            done: self.wait_for_probe(timeout, false),
        }
    }

    // telemetry.py: def cancel_windows_worker_probe()
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    // telemetry.py: def stop_windows_worker_probe(timeout)
    pub fn stop(&self, timeout: Duration) -> bool {
        self.cancel();
        self.wait_for_probe(timeout, true)
    }
}

impl WindowsWorkerHold {
    // telemetry.py: def hold_windows_worker_probe(timeout)
    pub fn finished(&self) -> bool {
        self.done
    }
}

impl Drop for WindowsWorkerHold {
    // telemetry.py: def hold_windows_worker_probe(timeout)
    fn drop(&mut self) {
        HOLD.store(false, Ordering::SeqCst);
    }
}

// telemetry.py: def _windows_worker_stuck_readers()
fn worker_home(home: &Path) -> io::Result<std::path::PathBuf> {
    crate::telemetry_live::pathlib_path(home).map_err(|error| io::Error::other(error.0))
}

#[test]
// telemetry.py: def _windows_worker_stuck_readers()
fn worker_home_matches_pathlib() {
    use crate::fleet_repo_patch_live::suite_oracle::Oracle;
    let mut oracle = Oracle::new(include_str!("../tests/telemetry_windows_home.pyfragment"));
    let home = oracle.home.join("./worker");
    let listing = format!(
        "501 U {}/worker/bin/chami-dispatch _io-child",
        oracle.home.display()
    );
    let expected = oracle.ask(&Value::Array(vec![
        Value::string(home.to_str().unwrap()),
        Value::string(&listing),
    ]));
    let count = count_stuck_readers(&listing, &worker_home(&home).unwrap(), 501);
    assert_eq!(count.map(|n| Value::integer(n as i128)), Some(expected));
}
