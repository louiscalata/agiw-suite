pub mod cli_support;

use agiw_orchestrator_mcp::json::{
    self, Value,
    Value::{Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::machine_links::*;
use cli_support::{
    fuzz,
    fuzz_support::{soup, XorShift64Star},
    Oracle,
};
use std::net::SocketAddrV4;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const SCRIPT: &str = include_str!("machine_links.pyfragment");
// agiw/machine_links.py: def _port(value)
fn int(n: i128) -> Value {
    Value::integer(n)
}

// agiw/machine_links.py: def _labels(record)
fn s(s: &str) -> Value {
    Value::string(s)
}

// agiw/machine_links.py: def load_machine_links(path=None)
fn compare(oracle: &mut Oracle, args: Vec<Value>, result: Result<Value, Error>) {
    let result = result.unwrap_or_else(|err| Array(vec![s(err.code), s(&err.message)]));
    let request = Array(args);
    assert_eq!(
        Array(vec![result, s(""), s("")]),
        oracle.ask(&request),
        "{request:?}"
    );
}

// agiw/machine_links.py: def _labels(record)
fn strings<'a>(items: impl IntoIterator<Item = &'a String>) -> Value {
    Array(items.into_iter().map(|item| s(item)).collect())
}

// agiw/machine_links.py: def _machine(record)
fn machine(m: &Machine) -> Value {
    Array(vec![
        s(&m.id),
        s(&m.role),
        strings(&m.labels),
        m.bulk_preference.as_deref().map_or(Null, s),
    ])
}

// agiw/machine_links.py: def _link(record)
fn link(l: &Link) -> Value {
    Array(vec![
        s(&l.kind),
        s(&l.source_ip),
        s(&l.target_ip),
        int(l.port.into()),
        l.measured_mbps.clone(),
        Bool(l.capped),
        l.physical_mbps.clone().unwrap_or(Null),
    ])
}

// agiw/machine_links.py: def load_machine_links(path=None)
fn load(oracle: &mut Oracle, path: &Path) {
    let result = load_machine_links(Some(path)).map(|table| {
        Array(
            table
                .values()
                .map(|pair| {
                    Array(vec![
                        machine(&pair.source),
                        machine(&pair.target),
                        Array(pair.links.iter().map(link).collect()),
                        strings(&pair.blocked),
                    ])
                })
                .collect(),
        )
    });
    compare(
        oracle,
        vec![s("load"), s(path.to_str().expect("path"))],
        result,
    );
}

// agiw/machine_links.py: def _pair(record, machines)
fn fixture(role: &str, rates: [Value; 3], addresses: [&str; 3]) -> Value {
    let links = LINK_KINDS
        .iter()
        .zip(rates)
        .zip(addresses)
        .enumerate()
        .rev()
        .map(|(i, ((kind, rate), ip))| {
            Value::object(vec![
                ("kind", s(kind)),
                ("source_ip", s("127.0.0.1")),
                ("target_ip", s(ip)),
                ("port", int(49200 + i as i128)),
                ("measured_mbps", rate),
                ("physical_mbps", Float(29.5)),
                ("capped", Bool(i == 0)),
            ])
        })
        .chain([Value::object(vec![("kind", s("blocked"))])])
        .collect();
    Value::object(vec![
        ("version", int(1)),
        (
            "machines",
            Array(vec![
                Value::object(vec![
                    ("id", s("a")),
                    ("role", s("standard")),
                    ("labels", Array(vec![s("port")])),
                ]),
                Value::object(vec![("id", s("b")), ("role", s(role))]),
            ]),
        ),
        (
            "pairs",
            Array(vec![Value::object(vec![
                ("source", s("a")),
                ("target", s("b")),
                ("links", Array(links)),
            ])]),
        ),
    ])
}

// agiw/machine_links.py: def _blocked(kind, source, target, labels=())
fn label(rng: &mut XorShift64Star) -> String {
    let before = rng.choice(&["", "2", "e", "USB ", "USB2 ", "USB ١"]);
    let after = rng.choice(&["", "_", "é", "3", " USB", " KVM"]);
    let sep = rng.choice(&["-", " ", " ", "_", "/", "é", ""]);
    let suffix = rng.choice(&["BAsE-TX", "BaSE__tx", "Mbps", "MbPS", "MBPS"]);
    format!("{before}100{sep}{suffix}{after}")
}

#[test]
// agiw/machine_links.py: def machine_links_path_with()
fn paths_and_blocked_labels() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = fuzz(311, 128);
    let home = oracle.home.to_str().expect("path").to_owned();
    for platform in ["darwin", "win32", "linux"] {
        for base in ["", &format!("{home}/other")] {
            for path in [
                "",
                "~/fleet.json",
                "./local//data/",
                "~/./dots/../fleet",
                &format!("{home}/file"),
            ] {
                let result = machine_links_path_with(platform, &home, |name| {
                    Some(
                        if name == "AGIW_MACHINE_LINKS" {
                            path
                        } else {
                            base
                        }
                        .to_owned(),
                    )
                })
                .map(|v| s(v.to_str().expect("path")));
                compare(
                    &mut oracle,
                    vec![s("path"), s(platform), s(path), s(base)],
                    result,
                );
            }
        }
    }
    for _ in 0..count {
        let labels = [label(&mut rng), soup(&mut rng, 2)];
        compare(
            &mut oracle,
            vec![s("blocked"), s("wifi"), s(""), s(""), strings(&labels)],
            Ok(Bool(blocked("wifi", "", "", &labels))),
        );
    }
    oracle.finish();
}

// agiw/machine_links.py: def _fields(record, required, optional=frozenset())
fn first_child<'a>(doc: &'a mut Value, field: &str) -> &'a mut Value {
    let Value::Object(items) = doc else {
        panic!("object")
    };
    let (_, Value::Array(children)) = items
        .iter_mut()
        .find(|(key, _)| key == field)
        .expect("field")
    else {
        panic!("array")
    };
    &mut children[0]
}

// agiw/machine_links.py: def _link(record)
fn random_value(rng: &mut XorShift64Star) -> Value {
    let choices = [
        Null,
        int(-1),
        Bool(false),
        Bool(true),
        int(0),
        Float(0.1),
        Float(f64::INFINITY),
        Float(f64::NAN),
        s(""),
        s("gpu-heavy"),
        s("blocked"),
        s("ethernet"),
        s(BLOCKED_ADDRESSES[1]),
        s(&soup(rng, 3)),
        s("127.0.0.1"),
        Array(vec![s(&label(rng))]),
        Array(vec![Null]),
        Array(vec![s("a\nb")]),
    ];
    rng.choice(&choices).clone()
}

#[test]
// agiw/machine_links.py: def load_machine_links(path=None)
fn machine_tables() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = fuzz(317, 256);
    let path = oracle.home.join("machine-links.json");
    load(&mut oracle, &path);
    for raw in [
        b"\xff".as_slice(),
        br#"{"x":1,"x":2}"#,
        br#"{"\ud800":1,"\ud801":2}"#,
        br#"{"\uD800":1,"\ud800":2}"#,
        br#"{"\ufffd":1,"\ud800":2}"#,
        br#"{"\u0000d800":1,"\ud800":2}"#,
        br#"{"\\ud800":1,"\ud800":2}"#,
        br#"{"x":{"\ud800":1,"\ud801":2},"x":0}"#,
        r#"{"😀":1,"\uD83D\uDE00":2}"#.as_bytes(),
        br#"{"version":1,"pairs":[],"machines":[{"id":"a","role":"standard","labels":["\ud83d\ude00","\\ud800"]}]}"#,
        b"",
        b"{",
        br#"{"version":1,"pairs":[],"machines":[{"id":"a","role":"standard","labels":["\ufffd"]}]}"#,
        br#"{"version":1,"pairs":[],"machines":[{"id":"a","role":"standard","labels":["\ufffd","\ud800"]}]}"#,
        br#"{"version":1,"pairs":[],"machines":[{"id":"a","role":"standard","labels":["port\udfffA"]}]}"#,
        br#"{"version":true,"pairs":[],"machines":[]}"#,
        br#"{"version":1,"pairs":[],"machines":[]}"#,
        "4".repeat(4301).as_bytes(),
    ] {
        std::fs::write(&path, raw).expect("table");
        load(&mut oracle, &path);
    }
    let base = fixture(
        "gpu-heavy",
        [int(1), Float(2.5), int(3)],
        ["127.0.0.1", "198.51.100.7", "203.0.113.8"],
    );
    for i in 0..count + 4 {
        let mut doc = base.clone();
        match i {
            0 => {}
            1..=3 => {
                let field = if i == 1 {
                    "machines"
                } else if i == 2 {
                    "pairs"
                } else {
                    "links"
                };
                let obj = if i == 3 {
                    first_child(&mut doc, "pairs")
                } else {
                    &mut doc
                };
                let row = first_child(obj, field).clone();
                obj.set(field, Array(vec![row.clone(), row]));
            }
            _ => {
                let (obj, fields): (_, &[&str]) = match rng.below(8) {
                    0 => (&mut doc, &["version", "pairs", "machines", "extra"]),
                    1 => (
                        first_child(&mut doc, "pairs"),
                        &["source", "target", "links"],
                    ),
                    2 | 3 => (
                        first_child(&mut doc, "machines"),
                        &["role", "id", "bulk_preference", "labels"],
                    ),
                    _ => (
                        first_child(first_child(&mut doc, "pairs"), "links"),
                        &[
                            "labels",
                            "kind",
                            "source_ip",
                            "target_ip",
                            "port",
                            "capped",
                            "measured_mbps",
                            "physical_mbps",
                        ],
                    ),
                };
                let key = rng.choice(fields);
                if rng.below(5) == 0 {
                    let Value::Object(items) = obj else {
                        panic!("object")
                    };
                    items.retain(|(name, _)| name != key);
                } else {
                    obj.set(key, random_value(&mut rng));
                }
            }
        }
        std::fs::write(&path, json::dumps(&doc, json::DUMPS_COMPACT)).expect("table");
        load(&mut oracle, &path);
    }
    oracle.finish();
}

// agiw/machine_links.py: def open_stream(link, *, timeout=2.0)
fn probe(target: SocketAddrV4, seconds: f64, source: SocketAddrV4) -> Value {
    let address =
        |addr: SocketAddrV4| Array(vec![s(&addr.ip().to_string()), int(addr.port().into())]);
    Array(vec![address(target), Float(seconds), address(source)])
}

// agiw/machine_links.py: def check_health(pair, *, timeout=2.0)
fn states(health: &Health) -> Value {
    Array(
        health
            .iter()
            .map(|(kind, state)| Array(vec![s(kind), s(state)]))
            .collect(),
    )
}

#[test]
// agiw/machine_links.py: def open_stream(link, *, timeout=2.0)
fn addresses_ports_and_timeouts() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = fuzz(319, 128);
    let path = oracle.home.join("machine-links.json");
    let table = fixture(
        "standard",
        [int(1), int(1), int(1)],
        ["127.0.0.2", "198.51.100.1", "203.0.113.3"],
    );
    std::fs::write(&path, json::dumps(&table, json::DUMPS_COMPACT)).expect("table");
    let pair = load_machine_links(Some(&path))
        .expect("pair")
        .into_values()
        .next()
        .expect("pair");
    let addrs = [
        "127.0.0.1",
        "127.0.0.2",
        "0.0.0.0",
        "240.0.0.1",
        "224.0.0.1",
        "192.0.2.1",
        "127.0.0.01",
        "invalid",
        BLOCKED_ADDRESSES[0],
    ];
    for i in 0..count + RESERVED_PORTS.len() + 1 {
        let mut item = pair.links[0].clone();
        let mut timeout = Float(3.0);
        if let Some(&p) = RESERVED_PORTS.get(i) {
            item.port = p;
        } else if i > RESERVED_PORTS.len() {
            item.target_ip = (*rng.choice(&addrs)).into();
            item.source_ip = (*rng.choice(&addrs)).into();
            timeout = rng
                .choice(&[
                    Float(1.0),
                    Float(9_223_372_036.0),
                    int(9_223_372_037),
                    Null,
                    Bool(true),
                    Float(f64::NAN),
                    Float(f64::INFINITY),
                    int(-1),
                ])
                .clone();
        }
        let result = open_stream(&item, &timeout, |t, n, s| Ok(Array(vec![probe(t, n, s)])));
        compare(
            &mut oracle,
            vec![s("open"), link(&item), timeout.clone()],
            result,
        );
        let result = check_health(&pair, &timeout, &|_, _, _| Ok(())).map(|table| states(&table));
        compare(
            &mut oracle,
            vec![s("health"), s(path.to_str().expect("path")), timeout],
            result,
        );
    }
    oracle.finish();
}

struct RecordingSender {
    mode: &'static str,
    fail: Vec<String>,
    sent: Mutex<Vec<(String, usize, Vec<u8>)>>,
    release: Mutex<mpsc::Receiver<()>>,
    errors: mpsc::Sender<(Error, String)>,
}

impl Sender for RecordingSender {
    // agiw/machine_links.py: def invoke()
    fn send_range(&self, link: &Link, offset: usize, data: &[u8]) -> Result<(), SendFailure> {
        self.sent
            .lock()
            .expect("lock")
            .push((link.kind.clone(), offset, data.to_vec()));
        if link.kind == "ethernet" && matches!(self.mode, "interrupt" | "late") {
            let message = if self.mode == "late" {
                self.release
                    .lock()
                    .expect("lock")
                    .recv_timeout(Duration::from_secs(10))
                    .expect("released");
                "expired"
            } else {
                "cancel"
            };
            return Err(SendFailure::Control(Error {
                code: "KEYBOARDINTERRUPT",
                message: message.into(),
            }));
        }
        if self.fail.contains(&link.kind) || (self.mode == "partial" && offset > 10) {
            return Err(SendFailure::Failed);
        }
        Ok(())
    }

    // agiw/machine_links.py: def finish(outcome)
    fn late_control_error(&self, error: Error) {
        self.errors
            .send((
                error,
                std::thread::current().name().expect("worker").to_owned(),
            ))
            .expect("hook");
    }
}

// agiw/machine_links.py: def transfer(pair, payload, send_range, *, bulk=True, probe_timeout=2.0, send_timeout=30.0)
fn exercise(
    oracle: &mut Oracle,
    table: Value,
    size: usize,
    down: Vec<u16>,
    fail: Vec<String>,
    mode: &'static str,
    options: Options,
) {
    let path = oracle.home.join("machine-links.json");
    std::fs::write(&path, json::dumps(&table, json::DUMPS_COMPACT)).expect("table");
    let pair = load_machine_links(Some(&path))
        .expect("valid fixture")
        .into_values()
        .next()
        .expect("pair");
    let request = vec![
        s("transfer"),
        s(path.to_str().expect("path")),
        int(size as i128),
        Bool(options.bulk),
        Array(down.iter().map(|n| int((*n).into())).collect()),
        strings(&fail),
        s(mode),
        options.send_timeout.clone(),
        options.probe_timeout.clone(),
    ];
    let probes = Mutex::new(Vec::new());
    let connect = |target: SocketAddrV4, timeout: f64, source: SocketAddrV4| {
        probes.lock().expect("lock").push((target, timeout, source));
        if down.contains(&target.port()) {
            return Err(Error {
                code: "CONNECTIONREFUSEDERROR",
                message: "down".into(),
            });
        }
        Ok(())
    };
    let health = check_health(&pair, &Float(2.0), &connect).expect("health");
    let streams = pick_streams(&pair, &health, options.bulk);
    let weights = Array(
        streams
            .iter()
            .map(|stream| {
                Array(vec![
                    s(&stream.link.kind),
                    Value::Integer(stream.weight.numerator().lexeme()),
                    Value::Integer(stream.weight.denominator().lexeme()),
                ])
            })
            .collect(),
    );
    let parts = Array(
        split(ByteRange { offset: 5, size }, &streams)
            .into_iter()
            .map(|(link, r)| {
                Array(vec![
                    s(&link.kind),
                    int(r.offset as i128),
                    int(r.size as i128),
                ])
            })
            .collect(),
    );
    let (release, rx) = mpsc::channel();
    let (errors, hook) = mpsc::channel();
    let sender = Arc::new(RecordingSender {
        mode,
        fail,
        sent: Mutex::new(vec![]),
        release: Mutex::new(rx),
        errors,
    });
    let data = (mode != "mutable")
        .then(|| Arc::<[u8]>::from((0..size).map(|i| i as u8).collect::<Vec<_>>()));
    let report = transfer(&pair, data, sender.clone(), &options, &connect);
    release.send(()).expect("release");
    let mut late = vec![];
    if mode == "late" {
        let (error, name) = hook
            .recv_timeout(Duration::from_secs(5))
            .expect("late error");
        late.push(Array(vec![s(error.code), s(&error.message), s(&name)]));
    }
    let mut probes = probes.into_inner().expect("probes");
    probes.sort_by(|a, b| a.partial_cmp(b).expect("timeouts"));
    let mut sent = sender.sent.lock().expect("sent");
    sent.sort();
    let result = report.map(|r| {
        Array(vec![
            states(&health),
            weights,
            parts,
            states(&r.health),
            int(r.bytes_sent as i128),
            Array(
                r.pending
                    .iter()
                    .map(|item| Array(vec![int(item.offset as i128), int(item.size as i128)]))
                    .collect(),
            ),
            Bool(r.complete()),
            Array(
                probes
                    .iter()
                    .map(|&(target, timeout, source)| probe(target, timeout, source))
                    .collect(),
            ),
            Array(
                sent.iter()
                    .map(|(kind, offset, data)| {
                        Array(vec![
                            s(kind),
                            int(*offset as i128),
                            Array(data.iter().map(|b| int((*b).into())).collect()),
                        ])
                    })
                    .collect(),
            ),
            Array(late),
        ])
    });
    compare(oracle, request, result);
}

#[test]
// agiw/machine_links.py: def transfer(pair, payload, send_range, *, bulk=True, probe_timeout=2.0, send_timeout=30.0)
fn splits_retries_and_deadlines() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = fuzz(349, 48);
    let base = fixture("gpu-heavy", [int(1), int(1), int(1)], ["127.0.0.1"; 3]);
    for (mode, send_timeout, probe_timeout) in [
        ("late", Float(0.15), Float(2.0)),
        ("interrupt", Float(30.0), Float(2.0)),
        ("mutable", int(30), int(2)),
        ("", Null, Float(1.0)),
        ("", Float(f64::NAN), Bool(false)),
        ("", Float(f64::INFINITY), Null),
        ("", Float(30.0), int(0)),
        ("", Float(9_223_372_036.0), Float(2.0)),
    ] {
        exercise(
            &mut oracle,
            base.clone(),
            11,
            vec![],
            vec![],
            mode,
            Options {
                bulk: true,
                send_timeout,
                probe_timeout,
            },
        );
    }
    exercise(
        &mut oracle,
        base.clone(),
        17,
        vec![],
        vec!["thunderbolt".into(), "wifi".into()],
        "partial",
        Options {
            bulk: false,
            ..Options::default()
        },
    );
    for i in 0..count + 3 {
        let mut down = vec![];
        let mut fail = vec![];
        let mut options = Options::default();
        let mut table = base.clone();
        let mut size = 17;
        match i {
            0 => fail.push("ethernet".into()),
            1 => {
                options.bulk = false;
                fail = LINK_KINDS.map(String::from).to_vec();
            }
            2 => size = 0,
            _ => {
                let addresses = std::array::from_fn(|_| {
                    *rng.choice(&["127.0.0.1", "127.0.0.3", "192.0.2.9", BLOCKED_ADDRESSES[1]])
                });
                let rates = std::array::from_fn(|_| {
                    rng.choice(&[
                        int(1),
                        int(10),
                        int(5),
                        Float(1.29),
                        Float(1e-8),
                        Float(1e21),
                        int(i128::MAX),
                    ])
                    .clone()
                });
                table = fixture(rng.choice(&["standard", "gpu-heavy"]), rates, addresses);
                for (index, kind) in LINK_KINDS.iter().enumerate() {
                    if rng.below(4) == 0 {
                        down.push(49200 + index as u16)
                    }
                    if rng.below(3) == 0 {
                        fail.push((*kind).into())
                    }
                }
                options.bulk = rng.below(2) == 0;
                size = rng.below(80);
            }
        }
        exercise(&mut oracle, table, size, down, fail, "", options);
    }
    worker_limit(&mut oracle, base);
    oracle.finish();
}

#[derive(Default)]
struct Visits {
    active: usize,
    peak: usize,
    ports: Vec<u16>,
}

#[derive(Default)]
struct Activity {
    visits: Mutex<Visits>,
    gate: std::sync::Condvar,
}

impl Activity {
    // agiw/machine_links.py: def probe(link)
    fn visit(&self, port: u16) {
        let mut visits = self.visits.lock().expect("visits");
        visits.active += 1;
        visits.peak = visits.peak.max(visits.active);
        visits.ports.push(port);
        if visits.ports.len() == 4 {
            self.gate.notify_all();
        }
        let timeout = if visits.ports.len() < 3 {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(100)
        };
        let (mut visits, _) = self
            .gate
            .wait_timeout_while(visits, timeout, |v| v.ports.len() < 4)
            .expect("wait for fourth link");
        visits.active -= 1;
    }

    // agiw/machine_links.py: def check_health(pair, *, timeout=2.0)
    fn summary(&self) -> Value {
        let mut visits = self.visits.lock().expect("visits");
        visits.ports.sort_unstable();
        Array(vec![
            int(visits.peak as i128),
            Array(visits.ports.iter().map(|&port| int(port.into())).collect()),
        ])
    }
}

impl Sender for Activity {
    // agiw/machine_links.py: def invoke()
    fn send_range(&self, link: &Link, _offset: usize, _data: &[u8]) -> Result<(), SendFailure> {
        self.visit(link.port);
        Ok(())
    }

    // agiw/machine_links.py: def finish(outcome)
    fn late_control_error(&self, _error: Error) {
        panic!("unexpected control exception");
    }
}

// agiw/machine_links.py: def transfer(pair, payload, send_range, *, bulk=True, probe_timeout=2.0, send_timeout=30.0)
fn pool_limit(oracle: &mut Oracle, path: &Path, mut pair: Pair) {
    pair.links = pair
        .links
        .iter()
        .cycle()
        .take(7)
        .enumerate()
        .map(|(i, link)| Link {
            port: 49200 + i as u16,
            ..link.clone()
        })
        .collect();
    let initial = Activity::default();
    let health = check_health(&pair, &Float(2.0), &|target, _, _| {
        initial.visit(target.port());
        Ok(())
    })
    .expect("health");
    let probes = Activity::default();
    let sends = Arc::new(Activity::default());
    let report = transfer(
        &pair,
        Some(Arc::from((0..7).collect::<Vec<u8>>())),
        sends.clone(),
        &Options {
            bulk: false,
            ..Options::default()
        },
        &|target, _, _| {
            probes.visit(target.port());
            Ok(())
        },
    )
    .expect("transfer");
    compare(
        oracle,
        vec![
            s("pools"),
            s(path.to_str().expect("path")),
            Array(pair.links.iter().map(link).collect()),
        ],
        Ok(Array(vec![
            initial.summary(),
            states(&health),
            probes.summary(),
            sends.summary(),
            states(&report.health),
            int(report.bytes_sent as i128),
            Array(
                report
                    .pending
                    .iter()
                    .map(|r| Array(vec![int(r.offset as i128), int(r.size as i128)]))
                    .collect(),
            ),
            Bool(report.complete()),
        ])),
    );
}

struct Stalled {
    released: Mutex<bool>,
    signal: std::sync::Condvar,
    completed: mpsc::Sender<usize>,
}

impl Sender for Stalled {
    // agiw/machine_links.py: def invoke()
    fn send_range(&self, _link: &Link, offset: usize, _data: &[u8]) -> Result<(), SendFailure> {
        let state = self.released.lock().expect("state");
        let (done, _) = self
            .signal
            .wait_timeout_while(state, Duration::from_secs(10), |released| !*released)
            .expect("wait");
        assert!(*done);
        self.completed.send(offset).expect("completion");
        Ok(())
    }

    // agiw/machine_links.py: def finish(outcome)
    fn late_control_error(&self, _error: Error) {
        panic!("unexpected control exception");
    }
}

// agiw/machine_links.py: def _bounded_send(send_range, link, item, data, timeout)
fn worker_limit(oracle: &mut Oracle, table: Value) {
    let path = oracle.home.join("machine-links.json");
    std::fs::write(&path, json::dumps(&table, json::DUMPS_COMPACT)).expect("table");
    let pair = load_machine_links(Some(&path))
        .expect("valid fixture")
        .into_values()
        .next()
        .expect("pair");
    pool_limit(oracle, &path, pair.clone());
    let (completed, rx) = mpsc::channel();
    let sender = Arc::new(Stalled {
        released: Mutex::new(false),
        signal: std::sync::Condvar::new(),
        completed,
    });
    let options = Options {
        bulk: false,
        send_timeout: Float(0.03),
        ..Options::default()
    };
    let reports = (0..5)
        .map(|_| {
            let report = transfer(
                &pair,
                Some(Arc::from(&b"abc"[..])),
                sender.clone(),
                &options,
                &|_, _, _| Ok(()),
            )
            .expect("capacity bounded");
            Array(vec![
                states(&report.health),
                int(report.bytes_sent as i128),
                Array(
                    report
                        .pending
                        .iter()
                        .map(|item| Array(vec![int(item.offset as i128), int(item.size as i128)]))
                        .collect(),
                ),
            ])
        })
        .collect();
    *sender.released.lock().expect("state") = true;
    sender.signal.notify_all();
    let mut offsets: Vec<_> = (0..MAX_CALLBACK_THREADS)
        .map(|_| {
            rx.recv_timeout(Duration::from_secs(5))
                .expect("all callbacks finished")
        })
        .collect();
    offsets.sort_unstable();
    compare(
        oracle,
        vec![s("capacity"), s(path.to_str().expect("path"))],
        Ok(Array(vec![
            Array(reports),
            Array(offsets.into_iter().map(|n| int(n as i128)).collect()),
        ])),
    );
}
