use super::{nesting, num, s, Array, Float, Null, Oracle, SnapshotStore, Value};
use agiw_orchestrator_mcp::eci_fast_check::values::{array, text};
use agiw_orchestrator_mcp::json;
use agiw_orchestrator_mcp::online_code_repair::{OnlineCodeRepair, Options as RepairOptions};
use agiw_orchestrator_mcp::server::handler::{stream_chunk, Handler, MonitorServer, Options};
use agiw_orchestrator_mcp::server_repair_live::LiveRepair;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Duration;

// server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
pub(super) fn options(home: &Path) -> Options {
    let repair = RepairOptions::scripted(home, Arc::new(|_, _, _| unreachable!()));
    Options {
        home: Some(home.to_owned()),
        clock: Arc::new(|| 2.0),
        control_capability: Some("fixture".into()),
        controls_enabled: Arc::new(|| true),
        repair: Some(Arc::new(LiveRepair::new(OnlineCodeRepair::new(repair)))),
        jev: Some(Arc::new(|_| Null)),
        ..Options::new(home)
    }
}

struct Monitor {
    server: Arc<MonitorServer>,
    done: mpsc::Receiver<()>,
}

impl Monitor {
    // server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
    fn start(home: &Path, store: Arc<SnapshotStore>) -> Self {
        let server = MonitorServer::new(0, store, options(home)).expect("loopback monitor");
        let listener = server.clone();
        let (send, done) = mpsc::channel();
        std::thread::spawn(move || {
            listener.serve_forever();
            drop(listener);
            let _ = send.send(());
        });
        Self { server, done }
    }
}

impl Drop for Monitor {
    // server.py: def shutdown(*_)
    fn drop(&mut self) {
        self.server.shutdown();
        let stopped = self.done.recv_timeout(Duration::from_secs(3));
        assert!(stopped.is_ok() || std::thread::panicking());
    }
}

// server.py: def publish(self, data, *, partial=False)
fn snapshot(shape: &str, depth: usize, field: &str) -> Value {
    let mut data = Value::object(vec![("sampledAt", Float(2.0))]);
    match field {
        "collectorDiagnostics" => data.set(
            field,
            Array(vec![Value::object(vec![
                ("stage", s("fixture")),
                ("detail", nesting(shape, depth - 2)),
            ])]),
        ),
        "inference" => data.set(field, Value::object(vec![("x", nesting(shape, depth - 1))])),
        _ => {
            data.set("inference", Value::object(vec![]));
            data.set(field, nesting(shape, depth));
        }
    }
    data
}

// server.py: def stream(self)
pub(super) fn compare(oracle: &mut Oracle, shape: &str, depth: usize, field: &str) {
    let store = Arc::new(SnapshotStore::with_clock(|| 2.0));
    let monitor = Monitor::start(&oracle.home, store.clone());
    let port = num(monitor.server.port().into());
    let prior = Value::object(vec![("sampledAt", Float(2.0))]);
    let candidate = snapshot(shape, depth, field);
    store.publish(&prior, false).unwrap();
    let mut input = Array(vec![port, prior.clone(), candidate.clone()]);
    for (step, next) in [
        ("prime", &candidate),
        ("first", &prior),
        ("subscribe", &candidate),
        ("later", &prior),
    ] {
        let reply = oracle.ask(&input);
        assert_eq!(reply, s(step), "{shape} {depth} {field}");
        store.publish(next, false).unwrap();
        input = Null;
    }
    assert_eq!(oracle.ask(&Null), s("done"), "{shape} {depth} {field}");
}

// server.py: def do_POST(self)
pub(super) fn dispatch(handler: &Handler, path: &str, body: &Value) -> Value {
    let method = if matches!(body, Null) { "GET" } else { "POST" };
    let data = json::dumps(body, json::DUMPS_COMPACT).into_bytes();
    let headers = vec![
        ("Host".into(), "127.0.0.1:0".into()),
        ("Origin".into(), "http://127.0.0.1:0".into()),
        ("X-AGIW-Control".into(), "fixture".into()),
        ("Content-Type".into(), "application/json".into()),
        ("Content-Length".into(), data.len().to_string()),
    ];
    handler
        .dispatch(method, path, &headers, |_| Some(data))
        .map_or(Null, |r| {
            let body = std::str::from_utf8(&r.payload).unwrap();
            Array(vec![
                num(r.status.into()),
                json::loads_with_message(body).unwrap(),
            ])
        })
}

// server.py: def stream(self)
fn stream_status(store: &SnapshotStore, last: u64) -> Value {
    match store.wait_for_stream(last) {
        Ok((data, sequence)) => {
            assert!(data.is_some() && sequence > last);
            assert!(stream_chunk(data.as_ref(), sequence).is_some());
            num(200)
        }
        Err(error) => {
            assert_eq!(error.code, "RECURSIONERROR");
            Null
        }
    }
}

// server.py: def process_request_thread(self, request, client_address)
pub(super) fn dispatch_case(oracle: &mut Oracle, shape: &str, depth: usize, field: &str) {
    let candidate = snapshot(shape, depth, field);
    let result = oracle.ask(&candidate);
    let [requests, first, later] = array(&result) else {
        panic!("missing trace")
    };
    let prior = Value::object(vec![("sampledAt", Float(2.))]);
    let store = Arc::new(SnapshotStore::with_clock(|| 2.));
    let handler = Handler::new(0, store.clone(), options(&oracle.home));
    store.publish(&prior, false).unwrap();
    for (i, step) in array(requests).iter().enumerate() {
        let [path, body, expected, frames] = array(step) else {
            panic!("missing request")
        };
        let actual = dispatch(&handler, text(path), body);
        assert_eq!(
            &actual, expected,
            "{shape} {depth} {field} {path:?} {frames:?}"
        );
        if i == 0 {
            store.publish(&candidate, false).unwrap();
        }
    }
    assert_eq!(
        stream_status(&store, 0),
        array(first)[0],
        "{shape} {depth} {field} {first:?}"
    );
    store.publish(&prior, false).unwrap();
    let (_, sequence) = store.wait_for_stream(0).unwrap();
    store.publish(&candidate, false).unwrap();
    assert_eq!(
        stream_status(&store, sequence),
        array(later)[0],
        "{shape} {depth} {field} {later:?}"
    );
}
