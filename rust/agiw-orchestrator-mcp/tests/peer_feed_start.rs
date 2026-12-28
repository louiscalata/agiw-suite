pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    json::Value,
    peer_feed::{PresencePublisher, PublisherOptions},
    server::{Presence, SnapshotStore},
    server_peer_live::LivePresence,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use suite_oracle::Oracle;

#[test]
// peer_feed.py: def offer(self, read_snapshot)
fn failed_worker_start() {
    static STARTS: AtomicU32 = AtomicU32::new(0);
    let mut oracle = Oracle::new(include_str!("peer_feed_start.pyfragment"));
    let now = Arc::new(AtomicU32::new(0));
    let clock = Arc::clone(&now);
    let mut options = PublisherOptions::new("demo");
    options.share_root = oracle.home.clone();
    let live = LivePresence::new(PresencePublisher::with_callbacks(
        options,
        move || f64::from(clock.load(Ordering::Relaxed)),
        |_, _| panic!("unexpected write"),
    ));
    let store = SnapshotStore::with_clock(|| 1.0)
        .with_retained_snapshot(Value::object(vec![("sampledAt", Value::Float(1.0))]));
    let times = [0, 11];
    let mut trace = Vec::new();
    for t in times {
        now.store(t, Ordering::Relaxed);
        let result = live.offer_with_start(&store, |_, _| {
            STARTS.fetch_add(1, Ordering::Relaxed);
            let eagain = if cfg!(target_os = "macos") { 35 } else { 11 };
            Err(std::io::Error::from_raw_os_error(eagain))
        });
        let result = match result {
            Ok(offered) => Value::Bool(offered),
            Err(e) => Value::Array(vec![Value::string(e.code), Value::String(e.message)]),
        };
        trace.push(Value::Array(vec![
            result,
            Value::integer(STARTS.load(Ordering::Relaxed).into()),
            Value::Array(live.sources().unwrap()),
        ]));
    }
    live.close();
    let case = Value::Array(times.map(|t| Value::integer(t.into())).to_vec());
    assert_eq!(Value::Array(trace), oracle.ask(&case));
}

#[test]
fn retry_after_failed_worker_start() {
    let now = Arc::new(AtomicU32::new(0));
    let clock = now.clone();
    let publisher = PresencePublisher::with_callbacks(
        PublisherOptions::new("demo"),
        move || f64::from(clock.load(Ordering::Relaxed)),
        |_, _| Ok(()),
    );
    let sample = || Ok(Some(Value::object(vec![("sampledAt", Value::Float(1.0))])));
    assert!(publisher
        .offer_with_start(sample, |_, _| Err(std::io::ErrorKind::WouldBlock.into()))
        .is_err());
    assert!(publisher.wait_idle(0.0));
    assert_eq!(
        publisher.sources()[0].get("state"),
        Some(&Value::string("unavailable"))
    );
    assert!(!publisher.offer(sample).unwrap());
    now.store(11, Ordering::Relaxed);
    assert!(publisher.offer(sample).unwrap());
    assert!(publisher.wait_idle(5.0));
    assert_eq!(
        publisher.sources()[0].get("state"),
        Some(&Value::string("live"))
    );
    publisher.close();
}
