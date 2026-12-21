#[path = "server/findings.rs"]
mod findings;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    eci_fast_check::values::s,
    http_client,
    json::Value::{self, Array, Bool, Null},
    model_control::{ControlError, Outcome},
    peer_link,
    server::{
        handler::{Handler, MonitorServer},
        *,
    },
    server_peer_live::link_error,
    state_lock::StateLock,
};
use findings::{options, Running, WAIT};
use std::{
    io::{self, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use suite_oracle::{corpus, Oracle};

const ORACLE: &str = include_str!("server_link_errors.pyfragment");

struct Feed {
    state: PathBuf,
    busy: Option<TcpListener>,
    failure: Option<ControlError>,
    reports: Mutex<Vec<Value>>,
}

impl Presence for Feed {
    // server.py: def start_peer_link(store, report=None)
    fn link_failed(&self, error: &ControlError) -> Outcome<()> {
        self.reports.lock().expect("reports").push(Array(vec![
            s(error.class),
            Bool(self.failure.as_ref() == Some(error)),
        ]));
        Ok(())
    }

    // server.py: def main()
    fn close(&self) {}
}

impl PeerFeed for Feed {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(&self, _: bool, _: bool, _: Option<&Path>) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, _: &Value, _: Option<u16>) -> Outcome<Publisher> {
        Err(ControlError::exception("ValueError", "unused"))
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String> {
        Ok("fixture".into())
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        &self.state
    }

    // server.py: def provide()
    fn mac_presence(&self, _: Option<Value>, _: &str) -> Outcome<Value> {
        Ok(Null)
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, _: &str, _: &str, _: Provider) -> Outcome<Link> {
        if let Some(busy) = &self.busy {
            let error = TcpListener::bind(busy.local_addr().unwrap()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
            return Err(link_error(&peer_link::Error::io(&error, &self.state)));
        }
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        Ok(Box::new(|| Ok(())))
    }
}

#[derive(Default)]
struct Closed(bool);

impl Write for Closed {
    // server.py: def start_peer_link(store, report=None)
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        self.0 = true;
        Err(io::ErrorKind::BrokenPipe.into())
    }

    // server.py: def start_peer_link(store, report=None)
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

// server.py: def start_peer_link(store, report=None)
fn compare(oracle: &mut Oracle, case: &str, detail: &str) {
    let busy = (case == "busy").then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let feed = Arc::new(Feed {
        state: oracle.home.join("rust"),
        busy,
        failure: match case {
            "fail" => Some(ControlError::exception("ValueError", detail)),
            "os" => Some(link_error(&peer_link::Error::new("OSERROR", detail))),
            _ => None,
        },
        reports: Mutex::default(),
    });
    let expected = oracle.ask(&Array(vec![s(case), s(detail)]));
    let mut lock = StateLock::new(&feed.state).unwrap();
    if case == "held" {
        lock.acquire().unwrap();
    }
    let store = Arc::new(SnapshotStore::new());
    let options = options(&oracle.home);
    let (monitor, handler) = if case == "busy" {
        (
            Some(MonitorServer::new(0, store.clone(), options).unwrap()),
            None,
        )
    } else {
        (None, Some(Handler::new(0, store.clone(), options)))
    };
    let _running = monitor.as_ref().map(Running::start);
    let mut stderr = Vec::new();
    let link = bring_up_link(
        feed.clone(),
        store.clone(),
        Some(feed.as_ref()),
        &mut stderr,
    );
    let linked = link.is_some();
    if let Some(link) = link {
        link.stop().unwrap();
    }
    if case == "held" {
        lock.release().unwrap();
    }
    lock.acquire().unwrap().release().unwrap();
    if let Some(server) = monitor {
        let port = server.port();
        let reply = http_client::get(
            "127.0.0.1",
            &format!("127.0.0.1:{port}"),
            port,
            "/api/models/control",
            &[],
            WAIT,
            4096,
        );
        assert_eq!(reply.unwrap().status, 200);
    } else if let Some(handler) = handler {
        assert_eq!(
            handler
                .dispatch(
                    "GET",
                    "/api/models/control",
                    &[("Host".into(), "127.0.0.1:0".into())],
                    |_| None
                )
                .unwrap()
                .status,
            200
        );
    }
    let reports = Array(feed.reports.lock().expect("reports").clone());
    assert_eq!(
        Array(vec![
            s(String::from_utf8(stderr).unwrap()),
            reports.clone(),
            Bool(linked)
        ]),
        expected,
        "{case}"
    );
    if feed.failure.is_some() {
        feed.reports.lock().expect("reports").clear();
        let mut closed = Closed::default();
        assert!(bring_up_link(feed.clone(), store, Some(feed.as_ref()), &mut closed).is_none());
        assert!(closed.0);
        assert_eq!(
            Array(feed.reports.lock().expect("reports").clone()),
            reports
        );
    }
}

#[test]
// server.py: def start_peer_link(store, report=None)
fn held_state_lock() {
    compare(&mut Oracle::new(ORACLE), "held", "detail");
}

#[test]
// server.py: def start_peer_link(store, report=None)
fn busy_loopback_port() {
    compare(&mut Oracle::new(ORACLE), "busy", "detail");
}

#[test]
// server.py: def start_peer_link(store, report=None)
fn silent_success() {
    compare(&mut Oracle::new(ORACLE), "success", "detail");
}

#[test]
// server.py: def start_peer_link(store, report=None)
fn start_failure_and_closed_stderr() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, n) = corpus(8);
    compare(&mut oracle, "os", "state/private: address already in use");
    for _ in 0..=n {
        let detail = format!("state/{}\n\"{}", rng.next_u64(), rng.next_u64());
        compare(&mut oracle, "fail", &detail);
    }
}
