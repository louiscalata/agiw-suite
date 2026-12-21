use crate::json;
use crate::server::{start_peer_link, LockedPeerLink, PeerFeed, Presence, SnapshotStore};
use std::io::Write;
use std::sync::Arc;

// server.py: def bring_up_link()
pub fn bring_up_link(
    feed: Arc<impl PeerFeed>,
    store: Arc<SnapshotStore>,
    report: Option<&dyn Presence>,
    mut stderr: impl Write,
) -> Option<LockedPeerLink> {
    start_peer_link(feed, store, report, |row| {
        let line = json::dumps(
            &row,
            json::Dumps {
                separators: json::DEFAULT,
                ..json::DUMPS_COMPACT
            },
        );
        let _ = writeln!(stderr, "{line}").and_then(|()| stderr.flush());
    })
}
