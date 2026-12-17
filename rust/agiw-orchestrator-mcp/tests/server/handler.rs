use super::{
    fuzz_support::{soup, XorShift64Star},
    oracle, python_version, Temp,
};
use agiw_orchestrator_mcp::auto_unload;
use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, num, s, text};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Null};
use agiw_orchestrator_mcp::model_control::Outcome;
use agiw_orchestrator_mcp::server::{handler::*, SnapshotStore};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const SCRIPT: &str = include_str!("../server_handler.pyfragment");
const CONTROL: &str = "/api/models/control";
const AUTO: &str = "/api/models/auto-unload";
const NISI: &str = "/api/components/nisi/check";
const JEV: &str = "/api/components/jev/check";
const REPAIRS: [&str; 3] = [
    "/api/online-code-mode/repair",
    "/api/eci-tuning/repair",
    "/api/inference/fix",
];
const HEADLESS: &str = "/api/online-code-mode/headless";
const OWNER: &str = "/api/online-code-mode/entry";

struct Owner;

impl Repair for Owner {
    // server.py: def do_GET(self)
    fn read(&self) -> Value {
        Value::object(vec![("status", s("idle"))])
    }
    // server.py: def owner_action(self, action, request)
    fn request_fix(&self, scope: &str) -> Outcome<Value> {
        Ok(Value::object(vec![("fix", s(scope))]))
    }
    // server.py: def owner_action(self, action, request)
    fn request_headless(&self, action: &str) -> Outcome<Value> {
        Ok(Value::object(vec![("headless", s(action))]))
    }
    // server.py: def shutdown(*_)
    fn cancel(&self) {}
    // server.py: def main()
    fn join(&self, _timeout: Duration) {}
}

struct Auto(bool);

impl Unload for Auto {
    // server.py: def do_GET(self)
    fn state(&self) -> Value {
        Value::object(vec![("enabled", Bool(false))])
    }

    // server.py: def do_POST(self)
    fn set_enabled(&self, enabled: &Value) -> Result<Value, auto_unload::Error> {
        if self.0 || !enabled.truthy() {
            return Err(auto_unload::Error {
                code: if self.0 { "OSERROR" } else { "VALUEERROR" },
                message: "locked".into(),
            });
        }
        Ok(Value::object(vec![("enabled", enabled.clone())]))
    }
}

// server.py: def check_jobs(self, path)
fn jobs(path: &str, query: &str) -> Option<(u16, Value)> {
    match query {
        "error" => None,
        "bad" => Some((199, Value::object(vec![]))),
        "not-object" => Some((200, Array(vec![]))),
        "nan" => Some((200, Value::object(vec![("value", Value::Float(f64::NAN))]))),
        _ => Some((
            207,
            Value::object(vec![("path", s(path)), ("query", s(query))]),
        )),
    }
}

// server.py: def do_GET(self)
fn collector(mode: &str, name: &str) -> Collector {
    let result = match mode {
        "missing" => None,
        "nan" => Some(Value::object(vec![("value", Value::Float(f64::NAN))])),
        _ => Some(Value::object(vec![("collector", s(name))])),
    };
    Arc::new(move || result.clone())
}

// server.py: def do_GET(self)
fn component(name: &'static str) -> Component {
    Arc::new(move |check| Value::object(vec![("name", s(name)), ("check", Bool(check))]))
}

// server.py: def __init__(self, address, store, *, durable_model_control=False, l2_open=False, control_capability=None, check_jobs=None)
fn options(home: &Path, mode: &str) -> Options {
    Options {
        control_capability: (mode != "none").then(|| "fixture".to_owned()),
        l2_open: mode != "closed",
        check_jobs: if mode == "off" {
            None
        } else {
            Some(Arc::new(jobs))
        },
        repair: if mode == "off" {
            None
        } else {
            Some(Arc::new(Owner))
        },
        components: Some(component("nisi")),
        jev: Some(component("jev")),
        suite: collector(mode, "suite"),
        tuning: collector(mode, "tuning"),
        root: home.join(if mode == "missing" { "empty" } else { "assets" }),
        home: Some(home.to_owned()),
        clock: Arc::new(|| 1000.0),
        ..Options::default()
    }
}

// server.py: def same_origin(self, *, require_origin=False)
fn as_headers(value: &Value) -> Headers {
    array(value)
        .iter()
        .map(|pair| {
            let pair = array(pair);
            (text(&pair[0]).to_owned(), text(&pair[1]).to_owned())
        })
        .collect()
}

// server.py: def reply(self, status, payload, mime)
fn pairs(headers: Headers) -> Value {
    Array(
        headers
            .into_iter()
            .map(|(key, value)| Array(vec![s(&key), s(&value)]))
            .collect(),
    )
}

// server.py: def do_GET(self)
fn request(home: &Path, args: &[Value]) -> Value {
    let [method, mode, path, headers, body, frame] = args else {
        panic!("request")
    };
    let mode = text(mode);
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.));
    if mode == "observed" {
        store.publish(
            &super::decode(r#"{"sampledAt":999.5,"inference":{"nodes":[]}}"#),
            false,
        );
    }
    let handler = Handler::new(0, store, options(home, mode));
    if mode != "off" {
        handler.set_auto_unloader(Arc::new(Auto(mode == "missing")));
    }
    let headers = as_headers(headers);
    let held: Vec<_> = (0..if mode == "busy" { 3 } else { 0 })
        .map(|_| handler.dispatch("GET", "/api/stream", &headers, |_| unreachable!()))
        .collect();
    let response = handler.dispatch(text(method), text(path), &headers, |length| {
        Some(
            array(body)
                .iter()
                .take(length)
                .map(|v| count(v) as u8)
                .collect(),
        )
    });
    if mode == "closed" && response.status == 423 {
        let follow = handler.dispatch("GET", OWNER, &headers, |_| unreachable!());
        assert_eq!(follow.payload, response.payload);
    }
    let fields = pairs(response.headers());
    let payload = if response.mime.starts_with("text/event-stream") {
        stream_chunk((frame != &Null).then_some(frame), 42).unwrap()
    } else {
        response.payload
    };
    drop(held);
    Array(vec![
        num(response.status as usize),
        fields,
        s(&String::from_utf8(payload).unwrap()),
    ])
}

// server.py: def do_POST(self)
fn rust(home: &Path, case: &Value) -> Value {
    let args = array(case);
    match text(&args[0]) {
        "init" => {
            let error =
                validate_options(text(&args[1]), &args[2], &args[3], args[4].truthy()).unwrap_err();
            Array(vec![s(&error.code()), s(&error.message)])
        }
        "open" => open_check_jobs(
            args[1].truthy().then_some(home.join("config").as_path()),
            |path| s(path.file_name().unwrap().to_str().unwrap()),
        )
        .unwrap_or(Null),
        "busy" => {
            busy_reason((args[1] != Null).then_some(&args[1]), || args[2].clone()).map_or(Null, s)
        }
        "origin" => Bool(same_origin(0, &as_headers(&args[1]), args[2].truthy())),
        "jobs" => Bool(check_jobs_path(text(&args[1]))),
        "root" => s(jaryo_root(&home.join("assets")).unwrap().to_str().unwrap()),
        _ => request(home, args),
    }
}

// server.py: def same_origin(self, *, require_origin=False)
fn standard_headers(length: usize) -> Headers {
    vec![
        ("Host".into(), "127.0.0.1:0".into()),
        ("Origin".into(), "http://127.0.0.1:0".into()),
        ("X-AGIW-Control".into(), "fixture".into()),
        ("Content-Type".into(), "application/json".into()),
        ("Content-Length".into(), length.to_string()),
    ]
}

// server.py: def do_GET(self)
fn get(mode: &str, path: &str) -> Value {
    Array(vec![
        s("GET"),
        s(mode),
        s(path),
        pairs(standard_headers(0)),
        Array(vec![]),
        Null,
    ])
}

// server.py: def do_POST(self)
fn post(mode: &str, path: &str, body: &[u8]) -> Value {
    Array(vec![
        s("POST"),
        s(mode),
        s(path),
        pairs(standard_headers(body.len())),
        Array(body.iter().map(|&n| num(usize::from(n))).collect()),
        Null,
    ])
}

// server.py: def do_GET(self)
fn get_cases() -> Vec<Value> {
    let mut cases = Vec::new();
    for path in [
        "/",
        "/eci-tuning",
        "/eci-tuning.mjs",
        "/eci-tuning.css",
        "/components",
        "/components.js",
        "/components.css",
        "/app.js",
        "/online-code-mode.mjs",
        "/map-layout.mjs",
        "/model-control-view.mjs",
        "/simple-view.mjs",
        "/simple-view.css",
        "/style.css",
        "/monitor",
        "/suite",
        "/monitor.mjs",
        "/suite.mjs",
        "/monitor-store.mjs",
        "/monitor.css",
        "/suite.css",
        "/monitor-tabs.mjs",
        "/monitor-board.mjs",
        "/monitor-map.mjs",
        "/jaryo.css",
        "/jaryo.mjs",
        "/setup",
        "/setup.mjs",
        "/machines",
        "/machines.mjs",
        "/fleet-state.mjs",
        "/identity",
        "/identity.mjs",
        "/fonts/ibm-plex-sans-400.woff2",
        "/fonts/ibm-plex-sans-700.woff2",
        "/fonts/ibm-plex-mono-400.woff2",
        "/fonts/ibm-plex-mono-700.woff2",
        "/jaryo/tokens.json",
        "/jaryo/theme.mjs",
        "/jaryo/primitives.css",
        "/jaryo/marks/d1-stamp.svg",
        "/jaryo/marks/d2-ledger.svg",
        "/jaryo/marks/d3-schematic.svg",
        "/jaryo/marks/d4-split.svg",
        "/jaryo/marks/d4-split-before.svg",
        "/jaryo/marks/d4-split-wordmark.svg",
        "/jaryo/marks/d4-split-on-dark.svg",
        "/jaryo/marks/d4-split-on-light.svg",
        "/jaryo/marks/d5-signal.svg",
        "/jaryo/marks/favicon.svg",
        "/usage-format.mjs",
        "/../server.py",
        "/jaryo/../server.py",
        "/missing",
        "/monitor?q=1#x",
        "/api/eci-tuning",
        "/api/components",
        "/api/components/jev",
        "/api/snapshot",
        "/api/inference",
        "/api/suite",
        "/api/online-code-mode/readiness",
        CONTROL,
        AUTO,
        OWNER,
        HEADLESS,
        "/api/eci-jobs",
        "/api/eci-jobs/preview?max=3&a=2",
        "/api/eci-jobs/jobs/",
        "/api/eci-jobs/jobs/id?details",
        "/api/eci-jobs?bad",
        "/api/eci-jobs?error",
        "/api/eci-jobs?nan",
        "/api/eci-jobs?not-object",
    ]
    .into_iter()
    .chain(REPAIRS)
    {
        cases.push(get("on", path));
    }
    for path in [
        "/api/eci-jobs",
        "/api/eci-jobs/preview",
        "/api/eci-jobs/jobs/1",
        AUTO,
        OWNER,
        HEADLESS,
    ] {
        cases.push(get("off", path));
    }
    for path in [
        "/",
        "/jaryo/theme.mjs",
        "/usage-format.mjs",
        "/api/eci-tuning",
        "/api/suite",
    ] {
        cases.push(get("missing", path));
    }
    for path in ["/api/suite", "/api/eci-tuning"] {
        cases.push(get("nan", path));
    }
    cases.push(get("busy", "/api/stream"));
    cases.push(get("on", "/api/stream"));
    cases.push(get("on", "/usage-format.mjs.map"));
    cases.push(get("observed", "/api/inference"));
    cases.push(get("observed", "/api/snapshot"));
    let Array(mut denied) = get("on", "/api/snapshot") else {
        unreachable!()
    };
    denied[3] = Array(Vec::new());
    cases.push(Array(denied));
    cases
}

// server.py: def do_POST(self)
fn post_cases() -> Vec<Value> {
    let mut cases = Vec::new();
    for (path, body) in [
        (CONTROL, "{}"),
        (CONTROL, r#"{"action":"load","modelId":"a"}"#),
        (CONTROL, r#"{"action":42,"modelId":"x"}"#),
        (CONTROL, r#"{"action":"load","modelId":""}"#),
        (CONTROL, r#"{"action":"load","modelId":"a","modelId":"b"}"#),
        (CONTROL, r#"{"action":"load","modelId":{"x":1,"x":2}}"#),
        (CONTROL, "NaN"),
        (CONTROL, "-Infinity"),
        (CONTROL, ""),
        (CONTROL, "{}junk"),
        (NISI, r#"{"action":"self-check"}"#),
        (NISI, "{}"),
        (JEV, r#"{"action":"connection-check"}"#),
        (JEV, "{}"),
        (AUTO, r#"{"enabled":true}"#),
        (AUTO, r#"{"enabled":false}"#),
        (AUTO, r#"{"enabled":1}"#),
        (HEADLESS, r#"{"action":"off","reviewed":true}"#),
        (HEADLESS, r#"{"action":"on","reviewed":1}"#),
        (OWNER, "{}"),
        ("/api/models/control?test=1", "{}"),
        ("/api/eci-jobs", "{}"),
    ] {
        cases.push(post("on", path, body.as_bytes()));
    }
    for route in REPAIRS {
        for scope in ["route", "local", "nisi", "all"] {
            for mode in ["on", "closed"] {
                cases.push(post(
                    mode,
                    route,
                    format!(r#"{{"reviewed":true,"scope":"{scope}"}}"#).as_bytes(),
                ));
            }
        }
    }
    cases.push(post(
        "closed",
        HEADLESS,
        br#"{"reviewed":true,"action":"on"}"#,
    ));
    cases.push(post("off", HEADLESS, b"{}"));
    cases.push(post("off", AUTO, b"{}"));
    cases.push(post("none", CONTROL, b"{}"));
    cases.push(post("missing", AUTO, br#"{"enabled":true}"#));
    cases.push(post("on", CONTROL, &[255, 255]));
    cases.push(post("on", CONTROL, &[b' '; 1024]));
    cases.push(post("on", CONTROL, &[b' '; 1025]));
    for (index, value) in [
        (0, "localhost:0"),
        (1, "null"),
        (2, "bad"),
        (2, "é"),
        (3, "Application/JSON"),
        (4, "1"),
        (4, "2 "),
        (4, ""),
        (4, "1024"),
        (4, "٠٠٢"),
        (4, "4294967296"),
    ] {
        let mut headers = standard_headers(2);
        headers[index].1 = value.into();
        let Array(mut case) = post("on", CONTROL, b"{}") else {
            unreachable!()
        };
        case[3] = pairs(headers);
        cases.push(Array(case));
    }
    for index in 0..5 {
        for duplicate in [false, true] {
            let mut headers = standard_headers(2);
            if duplicate {
                headers.push(headers[index].clone());
            } else {
                headers.remove(index);
            }
            let Array(mut case) = post("on", CONTROL, b"{}") else {
                unreachable!()
            };
            case[3] = pairs(headers);
            cases.push(Array(case));
        }
    }
    let mut headers = standard_headers(2);
    headers.push(("Transfer-Encoding".into(), "".into()));
    let Array(mut case) = post("on", CONTROL, b"{}") else {
        unreachable!()
    };
    case[3] = pairs(headers);
    cases.push(Array(case));
    cases
}

// server.py: def same_origin(self, *, require_origin=False)
fn fuzz(rng: &mut XorShift64Star, cases: &mut Vec<Value>) {
    let mut headers = standard_headers(2);
    if rng.below(2) == 0 {
        headers[0] = ("HOST".to_owned(), "localhost:0".to_owned());
        headers[1] = ("origin".to_owned(), "http://localhost:0".to_owned());
    }
    let index = rng.below(2);
    match rng.below(5) {
        0 => {
            headers.remove(index);
        }
        1 => headers.push(headers[index].clone()),
        2 => headers[index].1 = soup(rng, 12),
        _ => {}
    }
    cases.push(Array(vec![
        s("origin"),
        pairs(headers),
        Bool(rng.below(2) == 1),
    ]));
    let prefix = rng.choice(&[
        "/api/eci-jobs",
        "/api/eci-jobs/preview",
        "/api/eci-jobs/jobs/",
        "/",
    ]);
    let path = format!("{prefix}{}", soup(rng, 5));
    cases.push(Array(vec![s("jobs"), s(&path)]));
    let field = rng.choice(&["status", "workerActive", "settlement", "cleanupConfirmed"]);
    let value = rng
        .choice(&[
            s("running"),
            s("unconfirmed"),
            Bool(true),
            Bool(false),
            num(1),
            Null,
        ])
        .clone();
    let repair = rng
        .choice(&[
            Null,
            Value::object(vec![("status", s("running"))]),
            Value::object(vec![]),
        ])
        .clone();
    cases.push(Array(vec![
        s("busy"),
        repair,
        Value::object(vec![(field, value)]),
    ]));
    let Array(mut frame) = get("on", "/api/stream") else {
        unreachable!()
    };
    frame[5] = Value::object(vec![
        ("text", s(&soup(rng, 20))),
        ("sequence", num(rng.below(100))),
    ]);
    cases.push(Array(frame));
    let query = soup(rng, 6);
    cases.push(get("on", &format!("/api/eci-jobs/jobs/id?{query}")));
    let route = rng.choice(&[CONTROL, NISI, JEV, AUTO, HEADLESS, REPAIRS[0]]);
    let body = soup(rng, 24);
    cases.push(post("on", route, body.as_bytes()));
}

#[test]
// server.py: def do_GET(self)
fn handler_matches_python() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(120, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let temp = Temp::new();
    let host = s("127.0.0.1");
    let mut cases = vec![
        Array(vec![
            s("init"),
            s("localhost"),
            Bool(true),
            Bool(true),
            Bool(true),
        ]),
        Array(vec![
            s("init"),
            host.clone(),
            num(1),
            Bool(true),
            Bool(true),
        ]),
        Array(vec![
            s("init"),
            host.clone(),
            Bool(false),
            num(1),
            Bool(true),
        ]),
        Array(vec![s("init"), host, Bool(false), Bool(true), Bool(false)]),
        Array(vec![s("open"), Bool(true)]),
        Array(vec![s("open"), Bool(false)]),
        Array(vec![s("root")]),
    ];
    let gets = get_cases();
    let posts = post_cases();
    assert_eq!((gets.len(), posts.len()), (96, 76));
    cases.extend(gets);
    cases.extend(posts);
    for _ in 0..count {
        fuzz(&mut rng, &mut cases);
    }
    let expected = oracle(SCRIPT, &temp.0, &cases);
    for (case, answer) in cases.iter().zip(expected) {
        assert_eq!(rust(&temp.0, case), answer, "{case:?}");
    }
}

struct Shutdown(Arc<MonitorServer>);

impl Drop for Shutdown {
    // server.py: def shutdown(*_)
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

// server.py: def process_request_thread(self, request, client_address)
fn exchange(port: u16, case: &Value, expected: &Value) -> std::io::BufReader<std::net::TcpStream> {
    use std::io::{BufRead, Read, Write};
    let mut socket = std::net::TcpStream::connect_timeout(
        &([127, 0, 0, 1], port).into(),
        Duration::from_secs(2),
    )
    .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let [method, _, path, headers, body, _] = array(case) else {
        panic!("request")
    };
    write!(socket, "{} {} HTTP/1.0\r\n", text(method), text(path)).unwrap();
    for (name, value) in as_headers(headers) {
        let value = if matches!(name.as_str(), "Host" | "Origin") {
            value.replace(":0", &format!(":{port}"))
        } else {
            value
        };
        write!(socket, "{name}: {value}\r\n").unwrap();
    }
    socket.write_all(b"\r\n").unwrap();
    let body: Vec<_> = array(body).iter().map(|v| count(v) as u8).collect();
    socket.write_all(&body).unwrap();
    let mut reader = std::io::BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let [status, fields, payload] = array(expected) else {
        panic!("answer")
    };
    assert!(
        line.starts_with(&format!("HTTP/1.0 {} ", count(status))),
        "{line:?}"
    );
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(": ").unwrap();
        if !matches!(name, "Server" | "Date") {
            headers.push((name.to_string(), value.to_string()));
        }
    }
    assert_eq!(&pairs(headers), fields);
    let mut bytes = vec![0; text(payload).len()];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, text(payload).as_bytes());
    reader
}

#[test]
// server.py: def process_request(self, request, client_address)
fn monitor_serve_forever_loopback() {
    python_version::require_python();
    let temp = Temp::new();
    let server = MonitorServer::new(0, Arc::new(SnapshotStore::new()), options(&temp.0, "off"))
        .expect("bind monitor to an ephemeral IPv4 loopback port");
    let cases = [
        get("off", "/monitor?tab=1"),
        post("off", JEV, br#"{"action":"connection-check"}"#),
        get("off", "/api/stream"),
        get("busy", "/api/stream"),
    ];
    let answers = oracle(SCRIPT, &temp.0, &cases);
    std::thread::scope(|scope| {
        let _shutdown = Shutdown(server.clone());
        scope.spawn(|| server.serve_forever());
        let request = |i: usize| exchange(server.port(), &cases[i], &answers[i]);
        drop(request(0));
        drop(request(1));
        let _held = [request(2), request(2), request(2)];
        drop(request(3));
        drop(request(0));
    });
}
