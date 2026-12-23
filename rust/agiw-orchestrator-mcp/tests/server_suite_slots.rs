//! Real monitor admission, deadlines and cache, with only the collection faked.
use agiw_orchestrator_mcp::{
    json::{self, Value},
    server::{
        handler::{MonitorServer, Options},
        SnapshotStore,
    },
    suite_monitor::Cache,
    urandom,
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DEADLINE: Duration = Duration::from_millis(7100);
const MARGIN: Duration = Duration::from_millis(400);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const FAILURE: &str = r#"{"schema":"agiw-suite-monitor/1","lanes":[],"errors":[{"lane":"suite","error":"collector failed"}]}"#;
const SUCCESS: &str = r#"{"schema":"agiw-suite-monitor/1","lanes":[],"pipeline":{},"errors":[]}"#;

fn decode(text: &str) -> Value {
    json::loads_with_message(text).unwrap()
}

#[derive(Default)]
struct Collection {
    calls: AtomicUsize,
    registered: AtomicUsize,
    released: Mutex<bool>,
    ready: Condvar,
    // None means the cache call is still holding the HTTP handler, even if
    // the connection timer has already closed that handler's socket.
    waits: Mutex<Vec<Option<Duration>>>,
}

impl Collection {
    fn collect(&self, panic_first: bool) -> Value {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        let (released, _) = self
            .ready
            .wait_timeout_while(
                self.released.lock().unwrap(),
                Duration::from_secs(20),
                |released| !*released,
            )
            .unwrap();
        let signalled = *released;
        drop(released);
        assert!(signalled, "fake collector was never released");
        if first && panic_first {
            panic!("fixture collection failed");
        }
        decode(SUCCESS)
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.ready.notify_all();
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn bind(collection: &Arc<Collection>, panic_first: bool) -> Arc<MonitorServer> {
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.0));
    let snapshot = decode(r#"{"sampledAt":999.5,"inference":{"nodes":[],"edges":[]}}"#);
    store.publish(&snapshot, false).unwrap();
    let root = Path::new("suite-slots-fixture");
    // Choose before binding. All reserved ports are below this range.
    for &bytes in urandom::bytes(64).unwrap().as_chunks::<2>().0 {
        let port = 49_152 + u16::from_be_bytes(bytes) % 16_384;
        let mut options = Options::new(root);
        options.home = Some(root.to_owned());
        options.controls_enabled = Arc::new(|| false);
        options.jev = Some(Arc::new(|_| Value::Null));
        let cache = Cache::default();
        let fake = collection.clone();
        options.suite = Arc::new(move |_| {
            let start = Instant::now();
            let index = {
                let mut waits = fake.waits.lock().unwrap();
                waits.push(None);
                waits.len() - 1
            };
            let worker = fake.clone();
            let mut reads = 0;
            let result = cache.cached_suite_with_wait_clock(
                root,
                Instant::now,
                move || Ok(worker.collect(panic_first)),
                || {
                    // The first read sets the deadline. The second computes
                    // the remaining wait while holding the shared flight.
                    reads += 1;
                    if reads == 2 {
                        fake.registered.fetch_add(1, Ordering::SeqCst);
                    }
                    Instant::now()
                },
            );
            fake.waits.lock().unwrap()[index] = Some(start.elapsed());
            result.map(Some)
        });
        match MonitorServer::new(port, store.clone(), options) {
            Ok(server) => return server,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            Err(error) => panic!("bind loopback monitor: {error}"),
        }
    }
    panic!("no free ephemeral loopback port");
}

fn wait_until(timeout: Duration, ready: impl Fn() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(Duration::from_millis(2));
    }
    true
}

struct Running {
    server: Arc<MonitorServer>,
    collection: Arc<Collection>,
    listener: Option<thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.collection.release();
        self.server.shutdown();
        let listener = self.listener.take().unwrap();
        let stopped = wait_until(IO_TIMEOUT, || listener.is_finished());
        // A scoped thread would unconditionally wait again on a timeout.
        #[expect(
            clippy::disallowed_methods,
            reason = "reap only the finished test listener"
        )]
        let joined = stopped && listener.join().is_ok();
        // Each detached request thread owns a server reference. Drain them
        // before dropping the final reference that closes the listener.
        let drained = wait_until(Duration::from_secs(3), || {
            Arc::strong_count(&self.server) == 1
        });
        if !thread::panicking() {
            assert!(
                joined && drained,
                "listener joined={joined}, handlers drained={drained}"
            );
        }
    }
}

fn with_monitor<T>(panic_first: bool, test: impl FnOnce(u16, &Collection) -> T) -> T {
    // Each scenario needs all four process-wide permits for its own burst.
    static SCENARIO: Mutex<()> = Mutex::new(());
    let _scenario = SCENARIO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let collection = Arc::new(Collection::default());
    let server = bind(&collection, panic_first);
    let listener = server.clone();
    let running = Running {
        server,
        collection,
        listener: Some(thread::spawn(move || listener.serve_forever())),
    };
    test(running.server.port(), &running.collection)
}

fn request(port: u16, path: &str) -> TcpStream {
    let mut socket = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), IO_TIMEOUT)
        .expect("connect to fixture");
    socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n"
    )
    .unwrap();
    socket
}

type Reply = Option<(u16, Value)>;

fn reply(mut socket: TcpStream) -> Reply {
    let mut raw = String::new();
    socket.read_to_string(&mut raw).ok()?;
    let (headers, body) = raw.split_once("\r\n\r\n")?;
    let status = headers.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, decode(body)))
}

fn stream(port: u16) -> BufReader<TcpStream> {
    let mut reader = BufReader::new(request(port, "/api/stream"));
    let mut lines = (&mut reader).lines();
    assert!(lines.next().unwrap().unwrap().starts_with("HTTP/1.0 200 "));
    assert!(lines
        .take(32)
        .any(|line| line.unwrap() == "event: snapshot"));
    reader
}

fn burst(
    port: u16,
    count: usize,
    collection: &Collection,
    stagger: Duration,
) -> Vec<(Instant, TcpStream)> {
    // Send all GETs without reading their replies. The server admits sockets
    // in order, so the two ordinary GETs queue behind the whole burst.
    let start = || {
        (
            Instant::now() + DEADLINE + MARGIN,
            request(port, "/api/suite"),
        )
    };
    let mut pending = vec![start()];
    assert!(wait_until(IO_TIMEOUT, || collection.count() > 0));
    thread::sleep(stagger);
    pending.extend((1..count).map(|_| start()));
    pending
}

fn suite_replies(pending: Vec<(Instant, TcpStream)>) -> Vec<Reply> {
    pending
        .into_iter()
        .map(|(end, socket)| {
            // A stalled reader must not give later requests a fresh timeout.
            let remaining = end.saturating_duration_since(Instant::now());
            socket
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
                .unwrap();
            reply(socket)
        })
        .collect()
}

fn check_blocked(streams: usize) {
    let count = 8 - streams;
    let (during, after, waits, replies) = with_monitor(false, |port, collection| {
        let _streams: Vec<_> = (0..streams).map(|_| stream(port)).collect();
        // With streams, make a deadline reset by a later arrival observable.
        let stagger = if streams == 0 {
            Duration::ZERO
        } else {
            MARGIN + Duration::from_millis(200)
        };
        let pending = burst(port, count, collection, stagger);
        let end = Instant::now() + DEADLINE + MARGIN;
        let health = || {
            ["/api/snapshot", "/api/inference"]
                .map(|path| reply(request(port, path)).map(|(status, _)| status))
        };
        let during = health();
        assert_eq!(collection.count(), 1);
        let replies = suite_replies(pending);
        thread::sleep(end.saturating_duration_since(Instant::now()));
        let after = health();
        let waits = collection.waits.lock().unwrap().clone();
        assert_eq!(collection.count(), 1);
        (during, after, waits, replies)
    });
    let ok = [Some(200); 2];
    let on_time = !waits.is_empty()
        && waits
            .iter()
            .all(|wait| wait.is_some_and(|elapsed| elapsed <= DEADLINE + MARGIN));
    // Report both rounds, cache waits and full suite replies even on a cold-cache stall.
    assert_eq!(
        (during, after, on_time, replies),
        (ok, ok, true, vec![Some((503, decode(FAILURE))); count]),
        "health order [snapshot, inference], individual cache waits {waits:?}"
    );
}

#[test]
fn eight_suite_waiters_leave_monitor_responsive() {
    check_blocked(0);
}

#[test]
fn five_suite_waiters_with_three_live_streams() {
    check_blocked(3);
}

#[test]
fn suite_panic_reaches_all_waiters_then_retries() {
    let (replies, before_retry, retry, total) = with_monitor(true, |port, collection| {
        let pending = burst(port, 4, collection, Duration::ZERO);
        assert!(wait_until(IO_TIMEOUT, || {
            collection.registered.load(Ordering::SeqCst) == pending.len()
        }));
        assert_eq!(collection.waits.lock().unwrap().len(), pending.len());
        assert_eq!(collection.count(), 1);
        collection.release();
        let replies = suite_replies(pending);
        let before_retry = collection.count();
        let retry = reply(request(port, "/api/suite"));
        (replies, before_retry, retry, collection.count())
    });
    assert_eq!(retry, Some((200, decode(SUCCESS))));
    assert_eq!(
        (replies, before_retry, total - before_retry),
        (vec![Some((503, decode(FAILURE))); 4], 1, 1),
        "expected one collection for the waiters and one new collection for the retry"
    );
}
