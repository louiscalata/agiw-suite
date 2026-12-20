use super::*;
use crate::model_control::{ControlError, Outcome};
use crate::state_lock::StateLock;
use std::path::Path;
use std::sync::Arc;

pub type Provider = Box<dyn Fn() -> Outcome<Value> + Send + Sync>;
pub type Link = Box<dyn FnOnce() -> Outcome<()> + Send>;
pub type Publisher = Arc<dyn Presence>;

pub trait Presence: Send + Sync {
    // peer_feed.py: def sources(self)
    fn sources(&self) -> crate::inference_collect::Outcome<Vec<Value>> {
        Err(crate::inference_collect::ProbeError::new(
            "publisher sources unavailable",
        ))
    }
    // peer_feed.py: def offer(self, read_snapshot)
    fn offer(&self, _store: &SnapshotStore) -> crate::inference_collect::Outcome<()> {
        Err(crate::inference_collect::ProbeError::new(
            "publisher unavailable",
        ))
    }
    // server.py: def start_peer_link(store, report=None)
    fn link_failed(&self, error: &ControlError) -> Outcome<()>;
    // server.py: def main()
    fn close(&self);
}

pub trait PeerFeed: Send + Sync + 'static {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(
        &self,
        publish_status: bool,
        peer_link: bool,
        config: Option<&Path>,
    ) -> Outcome<Value>;
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, options: &Value, port: Option<u16>) -> Outcome<Publisher>;
    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String>;
    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path;
    // server.py: def provide()
    fn mac_presence(&self, snapshot: Option<Value>, name: &str) -> Outcome<Value>;
    // server.py: def start_peer_link(store, report=None)
    fn start(&self, platform: &str, name: &str, provide: Provider) -> Outcome<Link>;
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
pub fn peer_options(
    feed: &impl PeerFeed,
    publish_status: bool,
    peer_link: bool,
    config: Option<&Path>,
    port: Option<u16>,
) -> Outcome<(Value, Option<Publisher>)> {
    let result = feed
        .link_options(publish_status, peer_link, config)
        .and_then(|options| {
            let publisher = feed.publisher(&options, port)?;
            Ok((options, Some(publisher)))
        });
    match result {
        Err(error) if error.code() != "FILENOTFOUNDERROR" => Ok((
            Value::object(vec![
                ("publishStatus", Bool(false)),
                ("peerLink", Bool(false)),
                ("presence", Bool(false)),
                ("lanLink", Bool(false)),
                ("enabledBy", s("")),
                ("configSource", Null),
            ]),
            None,
        )),
        other => other,
    }
}

pub struct LockedPeerLink {
    link: Link,
    lock: StateLock,
}

impl LockedPeerLink {
    // server.py: def stop(self)
    pub fn stop(self) -> Outcome<()> {
        let LockedPeerLink { link, mut lock } = self;
        let stopped = link();
        lock.release().map_err(lock_failure)?;
        stopped
    }
}

// server.py: def start_peer_link(store, report=None)
fn lock_failure(error: crate::state_lock::Error) -> ControlError {
    let class = match error.code {
        "STATELOCKBUSY" => "StateLockBusy",
        "RUNTIMEERROR" => "RuntimeError",
        "VALUEERROR" => "ValueError",
        "OSERROR" => "OSError",
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "PERMISSIONERROR" => "PermissionError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "FILEEXISTSERROR" => "FileExistsError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "TIMEOUTERROR" => "TimeoutError",
        "BLOCKINGIOERROR" => "BlockingIOError",
        "CHILDPROCESSERROR" => "ChildProcessError",
        "CONNECTIONERROR" => "ConnectionError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
        "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
        "CONNECTIONRESETERROR" => "ConnectionResetError",
        "PROCESSLOOKUPERROR" => "ProcessLookupError",
        other => other,
    };
    ControlError::exception(class, error.message.as_str())
}

// server.py: def start_peer_link(store, report=None)
fn open_peer_link(feed: &Arc<impl PeerFeed>, store: Arc<SnapshotStore>) -> Outcome<LockedPeerLink> {
    let host = feed.hostname()?;
    let name = host.split('.').next().unwrap();
    let lower = name.to_lowercase();
    let mut lock = StateLock::new(feed.default_state_dir()).map_err(lock_failure)?;
    lock.acquire().map_err(lock_failure)?;
    let provider = Arc::clone(feed);
    match feed.start(
        "mac",
        name,
        Box::new(move || {
            provider.mac_presence(store.latest().map_err(store::control_error)?, &lower)
        }),
    ) {
        Ok(link) => Ok(LockedPeerLink { link, lock }),
        Err(error) => {
            lock.release().map_err(lock_failure)?;
            Err(error)
        }
    }
}

// server.py: def start_peer_link(store, report=None)
pub fn start_peer_link(
    feed: Arc<impl PeerFeed>,
    store: Arc<SnapshotStore>,
    report: Option<&dyn Presence>,
    mut diagnostic: impl FnMut(Value),
) -> Option<LockedPeerLink> {
    match open_peer_link(&feed, store) {
        Ok(link) => Some(link),
        Err(error) => {
            diagnostic(Value::object(vec![
                ("peerLink", s("unavailable")),
                ("reason", s(error.class)),
            ]));
            if let Some(publisher) = report {
                if let Err(e) = publisher.link_failed(&error) {
                    if let Some(row) = note_suppressed("peer_link.report", e.class) {
                        diagnostic(row);
                    }
                }
            }
            None
        }
    }
}

// server.py: def stop_peer_link(link)
pub fn stop_peer_link(link: LockedPeerLink) -> Option<Value> {
    link.stop()
        .err()
        .and_then(|error| note_suppressed("peer_link.stop", error.class))
}
