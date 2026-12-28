use super::{compare_rows, corpus, oracle, Temp};
use agiw_orchestrator_mcp::argparse::Parsed;
use agiw_orchestrator_mcp::eci_fast_check::values::{get, num, s};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::model_control::{ControlError, Outcome};
use agiw_orchestrator_mcp::server::*;
use agiw_orchestrator_mcp::state_lock::StateLock;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use Value::{Array, Bool, Float, Null};

#[derive(Clone)]
struct Fixture {
    failure: usize,
    trace: Arc<Mutex<Vec<Value>>>,
    diagnostics: Arc<Mutex<String>>,
    state_dir: PathBuf,
}

impl Fixture {
    // server.py: def start_peer_link(store, report=None)
    fn event(&self, args: Vec<Value>) {
        self.trace.lock().unwrap().push(Array(args));
    }

    // server.py: def note_suppressed(where, exc)
    fn diagnostic(&self, v: Value) {
        let text = json::dumps(
            &v,
            json::Dumps {
                separators: json::DEFAULT,
                ..json::DUMPS_COMPACT
            },
        );
        self.diagnostics
            .lock()
            .unwrap()
            .push_str(&format!("{text}\n"));
    }
}

impl Presence for Fixture {
    // server.py: def start_peer_link(store, report=None)
    fn link_failed(&self, error: &ControlError) -> Outcome<()> {
        self.event(vec![s("report"), s(error.class)]);
        if self.failure == 5 {
            return Err(ControlError::exception("RuntimeError", "report"));
        }
        Ok(())
    }

    // server.py: def main()
    fn close(&self) {}
}

impl PeerFeed for Fixture {
    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn link_options(&self, publish: bool, lan: bool, config: Option<&Path>) -> Outcome<Value> {
        self.event(vec![
            s("flags"),
            Bool(publish),
            Bool(lan),
            Bool(config.is_none()),
        ]);
        match self.failure {
            1 => Err(ControlError::exception("FileNotFoundError", "missing")),
            2 => Err(ControlError::exception("ValueError", "bad")),
            _ => Ok(Value::object(vec![
                ("publishStatus", Bool(publish)),
                ("peerLink", Bool(lan)),
                ("presence", Bool(publish || lan)),
                ("lanLink", Bool(lan)),
                ("enabledBy", s("fixture")),
                ("configSource", Null),
            ])),
        }
    }

    // server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
    fn publisher(&self, options: &Value, port: Option<u16>) -> Outcome<Publisher> {
        self.event(vec![
            s("publisher"),
            get(options, "presence").clone(),
            num(port.unwrap().into()),
            get(options, "enabledBy").clone(),
            get(options, "configSource").clone(),
        ]);
        if self.failure == 3 {
            return Err(ControlError::exception("OSError", "unavailable"));
        }
        Ok(Arc::new(self.clone()))
    }

    // server.py: def start_peer_link(store, report=None)
    fn hostname(&self) -> Outcome<String> {
        Ok("Fixture.example".into())
    }

    // server.py: def start_peer_link(store, report=None)
    fn default_state_dir(&self) -> &Path {
        &self.state_dir
    }

    // server.py: def provide()
    fn mac_presence(&self, snapshot: Option<Value>, name: &str) -> Outcome<Value> {
        Ok(Array(vec![snapshot.unwrap_or(Null), s(name)]))
    }

    // server.py: def start_peer_link(store, report=None)
    fn start(&self, platform: &str, name: &str, provide: Provider) -> Outcome<Link> {
        self.event(vec![s("start"), s(platform), s(name), provide()?]);
        if matches!(self.failure, 4 | 5) {
            return Err(ControlError::exception("ValueError", "fixture"));
        }
        let feed = self.clone();
        Ok(Box::new(move || {
            feed.event(vec![s("stop")]);
            if feed.failure == 6 {
                return Err(ControlError::exception("RuntimeError", "stop"));
            }
            Ok(())
        }))
    }
}

// server.py: def write_endpoint(port, path=None)
fn endpoint(path: &Path, port: u16, now: f64, linked: bool) -> Value {
    if linked {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(
            path.with_file_name("untouched"),
            path.with_file_name(format!(".endpoint-{}.tmp", std::process::id())),
        )
        .unwrap();
    }
    write_endpoint(port, path, now);
    assert!(!path.with_file_name("untouched").exists());
    if path.exists() {
        Array(vec![
            s(fs::read_to_string(path).unwrap()),
            num((path.metadata().unwrap().permissions().mode() & 0o777) as usize),
        ])
    } else {
        Null
    }
}

// server.py: def start_peer_link(store, report=None)
fn peer_lock_status(dir: &Path) -> &'static str {
    let mut lock = StateLock::new(dir).expect("state lock");
    match lock.acquire() {
        Ok(_) => "free",
        Err(error) if error.code == "STATELOCKBUSY" => "busy",
        Err(error) => panic!("{}: {}", error.code, error.message),
    }
}

#[test]
fn lan_provider_uses_expired_snapshot() {
    let root = Temp::new();
    let feed = Arc::new(Fixture {
        failure: 0,
        trace: Arc::default(),
        diagnostics: Arc::default(),
        state_dir: root.0.clone(),
    });
    let store = Arc::new(SnapshotStore::with_clock(|| 104.));
    let data = super::decode(
        r#"{"sampledAt":102,"fullSampledAt":100,"models":[{"host":"mac","id":"m","state":"idle","loaded":true,"ageSeconds":2}]}"#,
    );
    store.publish(&data, true).unwrap();
    let expected = store.read().unwrap().unwrap();
    assert_ne!(store.latest().unwrap().as_ref(), Some(&expected));
    let link = start_peer_link(feed.clone(), store, None, |_| {}).unwrap();
    assert_eq!(
        *feed.trace.lock().unwrap(),
        [Array(vec![
            s("start"),
            s("mac"),
            s("Fixture"),
            Array(vec![expected, s("fixture")])
        ])]
    );
    link.stop().unwrap();
}

#[test]
// server.py: def main()
fn peers_endpoint_and_bind_refusal() {
    let root = Temp::new();
    let (mut rng, n) = corpus();
    let mut cases = vec![];
    let mut answers = vec![];
    let explicit = [(0usize, false), (0, true), (4, false), (6, false)];
    for i in 0..n + 16 + explicit.len() {
        let (failure, prelock) = if i >= n + 16 {
            explicit[i - n - 16]
        } else if i < 16 {
            (i % 8, false)
        } else {
            (rng.below(8), false)
        };
        let port = (49152 + rng.below(16384)) as u16;
        let when = (rng.below(100000) as f64) / 32.;
        let publish = rng.below(2) == 1;
        let lan = rng.below(2) == 1;
        cases.push(Array(vec![
            num(i),
            num(failure),
            Bool(publish),
            Bool(lan),
            num(port.into()),
            Float(when),
            Value::integer(std::process::id().into()),
            Bool(prelock),
        ]));
        let record = endpoint(
            &root
                .0
                .join("rust")
                .join(i.to_string())
                .join("endpoint.json"),
            port,
            when,
            failure == 7,
        );
        let state = root.0.join("rust").join(i.to_string()).join("peer-state");
        fs::create_dir_all(&state).unwrap();
        let feed = Arc::new(Fixture {
            failure,
            trace: Arc::default(),
            diagnostics: Arc::default(),
            state_dir: state.clone(),
        });
        let result = match peer_options(feed.as_ref(), publish, lan, None, Some(port)) {
            Ok((opts, publisher)) => Array(vec![opts, Bool(publisher.is_some())]),
            Err(error) => Array(vec![s(error.code()), s(&error.message)]),
        };
        let store = Arc::new(SnapshotStore::with_clock(move || when));
        if publish {
            store
                .publish(&Value::object(vec![("sampledAt", Float(when))]), false)
                .unwrap();
        }
        let external = if prelock {
            let mut lock = StateLock::new(&state).expect("state lock");
            lock.acquire().expect("prelock");
            Some(lock)
        } else {
            None
        };
        let link = start_peer_link(feed.clone(), store, Some(feed.as_ref()), |v| {
            feed.diagnostic(v)
        });
        let active = link.is_some();
        if let Some(row) = link.and_then(stop_peer_link) {
            feed.diagnostic(row);
        }
        let status = peer_lock_status(&state);
        drop(external);
        let Parsed::Exit {
            code,
            stdout,
            stderr,
        } = bind_error(
            port,
            std::io::Error::from_raw_os_error((failure + 1) as i32),
        )
        else {
            panic!("bind refusal")
        };
        answers.push(Array(vec![
            record,
            result,
            Bool(active),
            Array(feed.trace.lock().unwrap().clone()),
            s(feed.diagnostics.lock().unwrap().as_str()),
            num(code.into()),
            s(&stdout),
            s(&stderr),
            s(status),
        ]));
    }
    let output = oracle(include_str!("../server_launch.pyfragment"), &root.0, &cases);
    for (i, (actual, expected)) in answers.iter().zip(output).enumerate() {
        compare_rows(actual, &expected, &format!("peers {i}"));
    }
}
