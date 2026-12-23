use crate::json::{PyStr, Value};
use crate::model_control::{ControlError, Outcome};
use crate::peer_feed::{app_version, FeedError, PresencePublisher, PublisherOptions};
use crate::peer_link::storage::state_dir;
use crate::peer_link::{directed_broadcasts, Error, Options, PeerLink, StatusProvider};
use crate::server::{Link, PeerFeed, Presence, Provider, Publisher};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

const CLASSES: [(&str, &str); 39] = [
    ("ValueError", "VALUEERROR"),
    ("LookupError", "LOOKUPERROR"),
    ("TypeError", "TYPEERROR"),
    ("KeyError", "KEYERROR"),
    ("IndexError", "INDEXERROR"),
    ("AttributeError", "ATTRIBUTEERROR"),
    ("RuntimeError", "RUNTIMEERROR"),
    ("RecursionError", "RECURSIONERROR"),
    ("OverflowError", "OVERFLOWERROR"),
    ("MemoryError", "MEMORYERROR"),
    ("AssertionError", "ASSERTIONERROR"),
    ("UnicodeDecodeError", "UNICODEDECODEERROR"),
    ("UnicodeEncodeError", "UNICODEENCODEERROR"),
    ("JSONDecodeError", "JSONDECODEERROR"),
    ("OSError", "OSERROR"),
    ("FileNotFoundError", "FILENOTFOUNDERROR"),
    ("PermissionError", "PERMISSIONERROR"),
    ("FileExistsError", "FILEEXISTSERROR"),
    ("IsADirectoryError", "ISADIRECTORYERROR"),
    ("NotADirectoryError", "NOTADIRECTORYERROR"),
    ("InterruptedError", "INTERRUPTEDERROR"),
    ("BlockingIOError", "BLOCKINGIOERROR"),
    ("TimeoutError", "TIMEOUTERROR"),
    ("BrokenPipeError", "BROKENPIPEERROR"),
    ("ChildProcessError", "CHILDPROCESSERROR"),
    ("ProcessLookupError", "PROCESSLOOKUPERROR"),
    ("ConnectionError", "CONNECTIONERROR"),
    ("ConnectionRefusedError", "CONNECTIONREFUSEDERROR"),
    ("ConnectionResetError", "CONNECTIONRESETERROR"),
    ("ConnectionAbortedError", "CONNECTIONABORTEDERROR"),
    ("LooseSecret", "LOOSESECRET"),
    ("gaierror", "GAIERROR"),
    ("herror", "HERROR"),
    ("InventoryUnknown", "INVENTORYUNKNOWN"),
    ("FeedUnavailable", "FEEDUNAVAILABLE"),
    ("ShareRefused", "SHAREREFUSED"),
    ("ControlError", "CONTROLERROR"),
    ("_Cancelled", "_CANCELLED"),
    ("Exception", "EXCEPTION"),
];

// peer_link.py: def directed_broadcasts()
pub type Addresses = Box<dyn Fn() -> std::io::Result<Vec<Ipv4Addr>> + Send + Sync>;

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
pub struct LivePeerFeed {
    state: PathBuf,
    here: PathBuf,
    addresses: Addresses,
}

// peer_feed.py: class PresencePublisher
pub struct LivePresence {
    publisher: Mutex<PresencePublisher>,
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
pub fn feed_error(error: FeedError) -> ControlError {
    ControlError::exception(error.class, error.message)
}

// server.py: def note_suppressed(where, exc)
pub(crate) fn exception_class(code: &str) -> &str {
    CLASSES
        .iter()
        .find(|(_, known)| *known == code)
        .map_or_else(|| crate::cli::class(code), |(class, _)| *class)
}

// server.py: def start_peer_link(store, report=None)
pub fn link_error(error: &Error) -> ControlError {
    ControlError::exception(exception_class(error.code), error.message.clone())
}

// server.py: def provide()
pub fn provider_error(error: &ControlError) -> Error {
    let code = CLASSES
        .iter()
        .find(|(class, _)| *class == error.class)
        .map_or("EXCEPTION", |(_, code)| *code);
    Error::new(code, error.message.clone())
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
fn option(options: &Value, key: &'static str) -> Outcome<Value> {
    options
        .get(&PyStr::from(key))
        .cloned()
        .ok_or_else(|| ControlError::exception("KeyError", format!("'{key}'")))
}

// server.py: def start_peer_link(store, report=None)
fn hostname_error(error: std::io::Error) -> ControlError {
    let mapped = if error.raw_os_error().is_none() {
        Error::new("OSERROR", error.to_string())
    } else {
        let os = crate::mem_guard_common::os_error(&error, None, None);
        Error::new(os.code(), os.text())
    };
    link_error(&mapped)
}

impl LivePeerFeed {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    pub fn new(home: &Path, here: &Path, addresses: Addresses) -> Self {
        Self {
            state: state_dir(home, "darwin", None),
            here: here.to_path_buf(),
            addresses,
        }
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    pub fn publisher_options(
        &self,
        options: &Value,
        port: Option<u16>,
    ) -> Outcome<PublisherOptions> {
        let host_id = crate::peer_feed::host_id().map_err(feed_error)?;
        let enabled = option(options, "presence")?.truthy();
        let enabled_by = option(options, "enabledBy")?;
        let enabled_by = enabled_by.as_str().unwrap_or("").to_string();
        let config_source = option(options, "configSource")?;
        let config_source = match config_source {
            Value::Null => None,
            other => Some(other),
        };
        let mut configured = PublisherOptions::new(host_id);
        configured.enabled = enabled;
        configured.version = app_version(&self.here);
        configured.dashboard_port = port;
        configured.enabled_by = enabled_by;
        configured.config_source = config_source;
        Ok(configured)
    }

    // server.py: def start_peer_link(store, report=None)
    pub fn link_configuration(&self, platform: &str, name: &str, provide: Provider) -> Options {
        let directory = self.state.clone();
        let targets = directed_broadcasts((self.addresses)().unwrap_or_default());
        let status: StatusProvider =
            Arc::new(move || provide().map_err(|error| provider_error(&error)));
        let mut options = Options::new(directory, platform, name, status);
        options.broadcast = targets;
        options
    }
}

impl PeerFeed for LivePeerFeed {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(
        &self,
        publish_status: bool,
        peer_link: bool,
        config: Option<&Path>,
    ) -> Outcome<Value> {
        crate::peer_feed::link_options(publish_status, peer_link, config).map_err(feed_error)
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, options: &Value, port: Option<u16>) -> Outcome<Publisher> {
        let configured = self.publisher_options(options, port)?;
        let publisher: Publisher = Arc::new(LivePresence::new(PresencePublisher::new(configured)));
        Ok(publisher)
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String> {
        agiw_posix_sys::peer_socket::hostname().map_err(hostname_error)
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        &self.state
    }

    // server.py: def provide()
    fn mac_presence(&self, snapshot: Option<Value>, name: &str) -> Outcome<Value> {
        let snapshot = snapshot.unwrap_or(Value::Null);
        crate::peer_feed::mac_presence(&snapshot, name, None, None).map_err(feed_error)
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, platform: &str, name: &str, provide: Provider) -> Outcome<Link> {
        let options = self.link_configuration(platform, name, provide);
        let running = PeerLink::new(options)
            .map_err(|error| link_error(&error))?
            .start()
            .map_err(|error| link_error(&error))?;
        let stopper: Link = Box::new(move || {
            running.stop();
            Ok(())
        });
        Ok(stopper)
    }
}

impl LivePresence {
    // peer_feed.py: def __init__(self, host, *, enabled=True, share_root=SHARE_ANCHOR, version=None, dashboard_port=None, enabled_by="", config_source=None, interval=PRESENCE_INTERVAL, deadline=PRESENCE_DEADLINE, require_mount=None, clock=time.monotonic)
    pub fn new(publisher: PresencePublisher) -> Self {
        Self {
            publisher: Mutex::new(publisher),
        }
    }

    // peer_feed.py: def offer(self, read_snapshot)
    pub fn offer_with_start(
        &self,
        store: &crate::server::SnapshotStore,
        start: crate::peer_feed::ThreadStart,
    ) -> crate::inference_collect::Outcome<bool> {
        let publisher = self
            .publisher
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        publisher
            .offer_with_start(
                || {
                    store
                        .read_presence()
                        .map_err(|error| FeedError::new(error.code, error.message))
                },
                start,
            )
            .map_err(|error| crate::inference_collect::ProbeError {
                code: error.class,
                message: error.message,
            })
    }
}

impl Presence for LivePresence {
    // peer_feed.py: def sources(self)
    fn sources(&self) -> crate::inference_collect::Outcome<Vec<Value>> {
        Ok(self
            .publisher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sources())
    }

    // peer_feed.py: def offer(self, read_snapshot)
    fn offer(&self, store: &crate::server::SnapshotStore) -> crate::inference_collect::Outcome<()> {
        self.offer_with_start(store, crate::peer_feed::start_thread)
            .map(drop)
    }

    // peer_feed.py: def link_failed(self, exc)
    fn link_failed(&self, error: &ControlError) -> Outcome<()> {
        let exc = FeedError::new(error.class, error.message.clone());
        self.publisher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .link_failed(&exc);
        Ok(())
    }

    // peer_feed.py: def close(self)
    fn close(&self) {
        self.publisher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close();
    }
}
