use super::*;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const PRESENCE_INTERVAL: f64 = 10.0;
pub const PRESENCE_DEADLINE: f64 = 5.0;
const INVENTORY_CAUSES: [&str; 5] = [
    "Mac model inventory unknown (LM Studio inventory and activity both unavailable)",
    "Mac model inventory incomplete",
    "Mac model instance inventory incomplete",
    "Mac model loaded state unknown",
    "Mac model inventory contains an unpublishable identifier",
];

// peer_feed.py: def _failure(exc)
pub(crate) fn errno_name(number: i32) -> &'static str {
    const UNKNOWN: &str = "I/O error";
    #[cfg(target_os = "macos")]
    const NAMES: &[&str] = &[
        "I/O error",
        "EPERM",
        "ENOENT",
        "ESRCH",
        "EINTR",
        "EIO",
        "ENXIO",
        "E2BIG",
        "ENOEXEC",
        "EBADF",
        "ECHILD",
        "EDEADLK",
        "ENOMEM",
        "EACCES",
        "EFAULT",
        "ENOTBLK",
        "EBUSY",
        "EEXIST",
        "EXDEV",
        "ENODEV",
        "ENOTDIR",
        "EISDIR",
        "EINVAL",
        "ENFILE",
        "EMFILE",
        "ENOTTY",
        "ETXTBSY",
        "EFBIG",
        "ENOSPC",
        "ESPIPE",
        "EROFS",
        "EMLINK",
        "EPIPE",
        "EDOM",
        "ERANGE",
        "EAGAIN",
        "EINPROGRESS",
        "EALREADY",
        "ENOTSOCK",
        "EDESTADDRREQ",
        "EMSGSIZE",
        "EPROTOTYPE",
        "ENOPROTOOPT",
        "EPROTONOSUPPORT",
        "ESOCKTNOSUPPORT",
        "ENOTSUP",
        "EPFNOSUPPORT",
        "EAFNOSUPPORT",
        "EADDRINUSE",
        "EADDRNOTAVAIL",
        "ENETDOWN",
        "ENETUNREACH",
        "ENETRESET",
        "ECONNABORTED",
        "ECONNRESET",
        "ENOBUFS",
        "EISCONN",
        "ENOTCONN",
        "ESHUTDOWN",
        "ETOOMANYREFS",
        "ETIMEDOUT",
        "ECONNREFUSED",
        "ELOOP",
        "ENAMETOOLONG",
        "EHOSTDOWN",
        "EHOSTUNREACH",
        "ENOTEMPTY",
        "EPROCLIM",
        "EUSERS",
        "EDQUOT",
        "ESTALE",
        "EREMOTE",
        "EBADRPC",
        "ERPCMISMATCH",
        "EPROGUNAVAIL",
        "EPROGMISMATCH",
        "EPROCUNAVAIL",
        "ENOLCK",
        "ENOSYS",
        "EFTYPE",
        "EAUTH",
        "ENEEDAUTH",
        "EPWROFF",
        "EDEVERR",
        "EOVERFLOW",
        "EBADEXEC",
        "EBADARCH",
        "ESHLIBVERS",
        "EBADMACHO",
        "ECANCELED",
        "EIDRM",
        "ENOMSG",
        "EILSEQ",
        "ENOATTR",
        "EBADMSG",
        "EMULTIHOP",
        "ENODATA",
        "ENOLINK",
        "ENOSR",
        "ENOSTR",
        "EPROTO",
        "ETIME",
        "EOPNOTSUPP",
        "ENOPOLICY",
        "ENOTRECOVERABLE",
        "EOWNERDEAD",
        "EQFULL",
    ];
    #[cfg(target_os = "linux")]
    const NAMES: &[&str] = &[
        UNKNOWN,
        "EPERM",
        "ENOENT",
        "ESRCH",
        "EINTR",
        "EIO",
        "ENXIO",
        "E2BIG",
        "ENOEXEC",
        "EBADF",
        "ECHILD",
        "EAGAIN",
        "ENOMEM",
        "EACCES",
        "EFAULT",
        "ENOTBLK",
        "EBUSY",
        "EEXIST",
        "EXDEV",
        "ENODEV",
        "ENOTDIR",
        "EISDIR",
        "EINVAL",
        "ENFILE",
        "EMFILE",
        "ENOTTY",
        "ETXTBSY",
        "EFBIG",
        "ENOSPC",
        "ESPIPE",
        "EROFS",
        "EMLINK",
        "EPIPE",
        "EDOM",
        "ERANGE",
        "EDEADLK",
        "ENAMETOOLONG",
        "ENOLCK",
        "ENOSYS",
        "ENOTEMPTY",
        "ELOOP",
        UNKNOWN,
        "ENOMSG",
        "EIDRM",
        "ECHRNG",
        "EL2NSYNC",
        "EL3HLT",
        "EL3RST",
        "ELNRNG",
        "EUNATCH",
        "ENOCSI",
        "EL2HLT",
        "EBADE",
        "EBADR",
        "EXFULL",
        "ENOANO",
        "EBADRQC",
        "EBADSLT",
        UNKNOWN,
        "EBFONT",
        "ENOSTR",
        "ENODATA",
        "ETIME",
        "ENOSR",
        "ENONET",
        "ENOPKG",
        "EREMOTE",
        "ENOLINK",
        "EADV",
        "ESRMNT",
        "ECOMM",
        "EPROTO",
        "EMULTIHOP",
        "EDOTDOT",
        "EBADMSG",
        "EOVERFLOW",
        "ENOTUNIQ",
        "EBADFD",
        "EREMCHG",
        "ELIBACC",
        "ELIBBAD",
        "ELIBSCN",
        "ELIBMAX",
        "ELIBEXEC",
        "EILSEQ",
        "ERESTART",
        "ESTRPIPE",
        "EUSERS",
        "ENOTSOCK",
        "EDESTADDRREQ",
        "EMSGSIZE",
        "EPROTOTYPE",
        "ENOPROTOOPT",
        "EPROTONOSUPPORT",
        "ESOCKTNOSUPPORT",
        "ENOTSUP",
        "EPFNOSUPPORT",
        "EAFNOSUPPORT",
        "EADDRINUSE",
        "EADDRNOTAVAIL",
        "ENETDOWN",
        "ENETUNREACH",
        "ENETRESET",
        "ECONNABORTED",
        "ECONNRESET",
        "ENOBUFS",
        "EISCONN",
        "ENOTCONN",
        "ESHUTDOWN",
        "ETOOMANYREFS",
        "ETIMEDOUT",
        "ECONNREFUSED",
        "EHOSTDOWN",
        "EHOSTUNREACH",
        "EALREADY",
        "EINPROGRESS",
        "ESTALE",
        "EUCLEAN",
        "ENOTNAM",
        "ENAVAIL",
        "EISNAM",
        "EREMOTEIO",
        "EDQUOT",
        "ENOMEDIUM",
        "EMEDIUMTYPE",
        "ECANCELED",
        "ENOKEY",
        "EKEYEXPIRED",
        "EKEYREVOKED",
        "EKEYREJECTED",
        "EOWNERDEAD",
        "ENOTRECOVERABLE",
        "ERFKILL",
        "EHWPOISON",
    ];
    NAMES.get(number as usize).copied().unwrap_or(UNKNOWN)
}

// peer_feed.py: def _failure(exc)
pub fn failure(exc: &FeedError) -> (&'static str, PyStr) {
    if refused_folder(exc) {
        return (
            "error",
            "a share folder is a symbolic link or not a folder; refused".into(),
        );
    }
    match exc.class {
        "FileNotFoundError" => (
            "unavailable",
            "SharedChami or its llm-lab/status folder is missing (share not mounted)".into(),
        ),
        "InventoryUnknown" => {
            let cause = exc
                .message
                .as_str()
                .filter(|s| INVENTORY_CAUSES.contains(s))
                .unwrap_or("Mac model inventory unknown");
            (
                "unavailable",
                format!(
                    "{cause}, so no model count is published; the last file ages out after 30 s"
                )
                .into(),
            )
        }
        "OSError"
        | "PermissionError"
        | "TimeoutError"
        | "ConnectionError"
        | "ConnectionRefusedError"
        | "ConnectionResetError"
        | "ConnectionAbortedError"
        | "IsADirectoryError"
        | "NotADirectoryError"
        | "InterruptedError"
        | "FileExistsError"
        | "BrokenPipeError"
        | "BlockingIOError"
        | "ProcessLookupError"
        | "ChildProcessError" => (
            "unavailable",
            format!(
                "share write failed ({})",
                errno_name(exc.errno.unwrap_or(0))
            )
            .into(),
        ),
        "ValueError"
        | "ShareRefused"
        | "JSONDecodeError"
        | "UnicodeError"
        | "UnicodeDecodeError"
        | "UnicodeEncodeError"
        | "UnicodeTranslateError" => (
            "error",
            PyStr::from("presence refused: ") + &json::text::take(&exc.message, 120),
        ),
        name => ("error", format!("presence write failed ({name})").into()),
    }
}

// peer_feed.py: def link_failure_source(exc)
pub fn link_failure_source(exc: &FeedError) -> Value {
    let mut kind: String = exc.class.chars().take(40).collect();
    if let Some(number) = exc.errno.filter(|n| *n != 0) {
        kind.push(' ');
        kind.push_str(errno_name(number));
    }
    Value::object(vec![
        ("id", Value::string("agiw-peer-link")),
        ("label", Value::string("AGIW peer link (LAN)")),
        ("state",Value::string("error")),
        ("ageSeconds",Value::Null),
        ("detail",Value::string(format!("LAN peer link not started ({kind}); the observer and the share presence keep running. Check the peer-link state folder, then restart the monitor"))),
    ])
}

pub struct PublisherOptions {
    pub host: String,
    pub enabled: bool,
    pub share_root: PathBuf,
    pub version: Option<String>,
    pub dashboard_port: Option<u16>,
    pub enabled_by: String,
    pub config_source: Option<Value>,
    pub interval: f64,
    pub deadline: f64,
    pub require_mount: Option<bool>,
}

impl PublisherOptions {
    // peer_feed.py: def __init__(self, host, *, enabled=True, share_root=SHARE_ANCHOR, version=None, dashboard_port=None, enabled_by="", config_source=None, interval=PRESENCE_INTERVAL, deadline=PRESENCE_DEADLINE, require_mount=None, clock=time.monotonic)
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            enabled: true,
            share_root: SHARE_ANCHOR.into(),
            version: None,
            dashboard_port: None,
            enabled_by: String::new(),
            config_source: None,
            interval: PRESENCE_INTERVAL,
            deadline: PRESENCE_DEADLINE,
            require_mount: None,
        }
    }
}

#[derive(Default)]
struct State {
    pending: Option<Value>,
    busy_since: Option<f64>,
    next_due: f64,
    last_ok: Option<f64>,
    failure: Option<(&'static str, PyStr)>,
    started: bool,
    closed: bool,
    link_source: Option<Value>,
}

type Writer = dyn Fn(&PublisherOptions, &Value) -> FeedResult<()> + Send + Sync;
struct Worker {
    options: PublisherOptions,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    write: Box<Writer>,
    state: Mutex<State>,
    cond: Condvar,
}

// peer_feed.py: class PresencePublisher
pub struct PresencePublisher(Arc<Worker>);

impl Worker {
    // peer_feed.py: def _run(self)
    fn run(&self) {
        let mut state = self.state.lock().expect("publisher lock");
        loop {
            state = self
                .cond
                .wait_while(state, |s| s.pending.is_none() && !s.closed)
                .expect("publisher wait");
            if state.closed {
                return;
            }
            let snapshot = state.pending.take().expect("pending write");
            let Ok(started) = crate::catch_panic(|| (self.clock)()) else {
                state.failure = Some(("unavailable", "publisher clock failed".into()));
                self.cond.notify_all();
                continue;
            };
            state.busy_since = Some(started);
            drop(state);
            let result = crate::catch_panic(|| {
                (self.write)(&self.options, &snapshot)?;
                Ok((self.clock)())
            });
            state = self.state.lock().expect("publisher lock");
            state.busy_since = None;
            match result.unwrap_or_else(|_| Err(FeedError::new("RuntimeError", "write failed"))) {
                Ok(at) => {
                    state.last_ok = Some(at);
                    state.failure = None;
                }
                Err(e) => state.failure = Some(failure(&e)),
            }
            self.cond.notify_all();
        }
    }
}

// peer_feed.py: def _run(self)
pub fn publish_snapshot(options: &PublisherOptions, snapshot: &Value) -> FeedResult<()> {
    let doc = share_presence(
        snapshot,
        &options.host,
        options.version.as_deref(),
        options.dashboard_port,
    )?;
    write_presence(&doc, &options.share_root, options.require_mount)
}

// peer_feed.py: def sources(self)
fn interval_label(interval: f64) -> String {
    if !interval.is_finite() {
        return interval.to_string().to_ascii_lowercase();
    }
    let scientific = format!("{interval:.5e}");
    let (base, power) = scientific.split_once('e').expect("exponent");
    let exponent: i32 = power.parse().expect("decimal exponent");
    if !(-4..6).contains(&exponent) {
        let base = base.trim_end_matches('0').trim_end_matches('.');
        return format!("{base}e{exponent:+03}");
    }
    let digits = (5 - exponent) as usize;
    let fixed = format!("{interval:.digits$}");
    if digits == 0 {
        fixed
    } else {
        fixed
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

impl PresencePublisher {
    // peer_feed.py: def __init__(self, host, *, enabled=True, share_root=SHARE_ANCHOR, version=None, dashboard_port=None, enabled_by="", config_source=None, interval=PRESENCE_INTERVAL, deadline=PRESENCE_DEADLINE, require_mount=None, clock=time.monotonic)
    pub fn new(options: PublisherOptions) -> Self {
        let epoch = Instant::now();
        Self::with_callbacks(
            options,
            move || epoch.elapsed().as_secs_f64(),
            publish_snapshot,
        )
    }

    // peer_feed.py: def __init__(self, host, *, enabled=True, share_root=SHARE_ANCHOR, version=None, dashboard_port=None, enabled_by="", config_source=None, interval=PRESENCE_INTERVAL, deadline=PRESENCE_DEADLINE, require_mount=None, clock=time.monotonic)
    pub fn with_callbacks(
        options: PublisherOptions,
        clock: impl Fn() -> f64 + Send + Sync + 'static,
        write: impl Fn(&PublisherOptions, &Value) -> FeedResult<()> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Worker {
            options,
            clock: Box::new(clock),
            write: Box::new(write),
            state: Mutex::new(State {
                next_due: f64::NEG_INFINITY,
                ..State::default()
            }),
            cond: Condvar::new(),
        }))
    }

    // peer_feed.py: def link_failed(self, exc)
    pub fn link_failed(&self, exc: &FeedError) {
        self.0.state.lock().expect("publisher lock").link_source = Some(link_failure_source(exc));
    }

    // peer_feed.py: def offer(self, read_snapshot)
    pub fn offer(
        &self,
        read_snapshot: impl FnOnce() -> FeedResult<Option<Value>>,
    ) -> FeedResult<bool> {
        self.offer_with_start(read_snapshot, start_thread)
    }

    // peer_feed.py: def offer(self, read_snapshot)
    pub fn offer_with_start(
        &self,
        read_snapshot: impl FnOnce() -> FeedResult<Option<Value>>,
        start: ThreadStart,
    ) -> FeedResult<bool> {
        let worker = &self.0;
        if !worker.options.enabled {
            return Ok(false);
        }
        let now = (worker.clock)();
        {
            let mut state = worker.state.lock().expect("publisher lock");
            if state.closed
                || now < state.next_due
                || state.busy_since.is_some()
                || state.pending.is_some()
            {
                return Ok(false);
            }
            state.next_due = now + worker.options.interval;
        }
        let snapshot = read_snapshot().ok().flatten().filter(Value::truthy);
        let mut state = worker.state.lock().expect("publisher lock");
        if snapshot.is_none() {
            state.failure = Some(("unavailable", "no published snapshot yet".into()));
            return Ok(false);
        }
        if state.closed {
            return Ok(false);
        }
        if !state.started {
            let worker = Arc::clone(worker);
            start("agiw-presence", Box::new(move || worker.run())).map_err(|error| {
                state.failure = Some(("unavailable", "presence worker could not start".into()));
                start_error(error)
            })?;
            state.started = true;
        }
        state.pending = snapshot;
        worker.cond.notify_all();
        Ok(true)
    }

    // peer_feed.py: def wait_idle(self, timeout)
    pub fn wait_idle(&self, timeout: f64) -> bool {
        let worker = &self.0;
        let (state, _) = worker
            .cond
            .wait_timeout_while(
                worker.state.lock().expect("publisher lock"),
                Duration::try_from_secs_f64(timeout)
                    .ok()
                    .filter(|d| d.as_nanos() <= i64::MAX as u128)
                    .unwrap_or_default(),
                |s| s.pending.is_some() || s.busy_since.is_some(),
            )
            .expect("publisher wait");
        state.pending.is_none() && state.busy_since.is_none()
    }

    // peer_feed.py: def close(self)
    pub fn close(&self) {
        self.0.state.lock().expect("publisher lock").closed = true;
        self.0.cond.notify_all();
    }

    // peer_feed.py: def sources(self)
    pub fn sources(&self) -> Vec<Value> {
        let worker = &self.0;
        let options = &worker.options;
        let mut rows: Vec<_> = options
            .config_source
            .iter()
            .filter(|s| s.truthy())
            .cloned()
            .collect();
        if let Some(row) = worker
            .state
            .lock()
            .expect("publisher lock")
            .link_source
            .clone()
        {
            rows.push(row);
        }
        if !options.enabled {
            return rows;
        }
        let now = (worker.clock)();
        let state = worker.state.lock().expect("publisher lock");
        let target = format!("agiw-peers/{}.json", options.host);
        let (status, age, detail) = if let Some(busy) = state
            .busy_since
            .filter(|busy| now - busy > options.deadline)
        {
            ("unavailable",Value::Null,format!("Stuck: the write of {target} has not finished in {} s (PC asleep or share dropped); no new write is queued behind it",(now-busy).trunc() as i128).into())
        } else if let Some((status, why)) = &state.failure {
            (
                *status,
                Value::Null,
                PyStr::from("Not written: ")
                    + why
                    + format!("; any earlier {target} is left as it was").as_str(),
            )
        } else if let Some(last_ok) = state.last_ok {
            let suffix = if options.enabled_by.is_empty() {
                String::new()
            } else {
                format!("; on by {}", options.enabled_by)
            };
            ("live",Value::Float(rounded((now-last_ok).max(0.0))),format!("Writes {target} every {} s for AGIW peers (platform {SHARE_PLATFORM}, unsigned share file){suffix}",interval_label(options.interval)).into())
        } else {
            (
                "unavailable",
                Value::Null,
                format!("First write of {target} pending").into(),
            )
        };
        rows.push(Value::object(vec![
            ("id", Value::string("agiw-presence")),
            ("label", Value::string("AGIW presence (share)")),
            ("state", Value::string(status)),
            ("ageSeconds", age),
            ("detail", Value::String(detail)),
        ]));
        rows
    }
}

impl Drop for PresencePublisher {
    // peer_feed.py: def close(self)
    fn drop(&mut self) {
        self.close();
    }
}
