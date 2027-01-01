use super::{
    fuzz_support::{soup, XorShift64Star},
    oracle, python_version, Temp,
};
use agiw_orchestrator_mcp::auto_unload;
use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, num, s, text};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Null};
use agiw_orchestrator_mcp::model_control::Outcome;
use agiw_orchestrator_mcp::server::{
    handler::*, launch_options, mac_online_code_controls_enabled, SnapshotStore,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("../server_handler.pyfragment");
const RAW: &str = include_str!("../server_raw.pyfragment");
const DIGIT_LENGTHS: [&str; 5] = ["⁴", "①", "₂", "²", "２"];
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

struct Owner {
    fail_start: bool,
    status: Value,
}

impl Repair for Owner {
    // server.py: def do_GET(self)
    fn read(&self) -> Outcome<Value> {
        Ok(self.status.clone())
    }
    // server.py: def owner_action(self, action, request)
    fn request_fix(&self, scope: &str) -> Outcome<Value> {
        if self.fail_start {
            return Err(
                agiw_orchestrator_mcp::model_control::ControlError::exception(
                    "RuntimeError",
                    "can't start new thread",
                ),
            );
        }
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

struct Auto(bool, Option<Value>);

impl Unload for Auto {
    // server.py: def do_GET(self)
    fn state(&self) -> Value {
        self.1
            .clone()
            .unwrap_or_else(|| Value::object(vec![("enabled", Bool(false))]))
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
    let enabled = mode != "off";
    Options {
        control_capability: (mode != "none").then(|| "fixture".to_owned()),
        controls_enabled: Arc::new(move || enabled),
        l2_open: mode != "closed",
        check_jobs: if mode == "off" {
            None
        } else {
            Some(Arc::new(jobs))
        },
        repair: if mode == "off" {
            None
        } else {
            Some(Arc::new(Owner {
                fail_start: mode == "thread",
                status: Value::object(vec![("status", s("idle"))]),
            }))
        },
        components: Some(component("nisi")),
        jev: Some(component("jev")),
        suite: {
            let collect = collector(mode, "suite");
            Arc::new(move |_| Ok(collect()))
        },
        tuning: {
            let collect = collector(mode, "tuning");
            Arc::new(move || Ok(collect()))
        },
        home: Some(home.to_owned()),
        clock: Arc::new(|| 1000.0),
        ..Options::new(&home.join(if mode == "missing" { "empty" } else { "assets" }))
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
        store
            .publish(
                &super::decode(r#"{"sampledAt":999.5,"inference":{"nodes":[]}}"#),
                false,
            )
            .unwrap();
    }
    let mut opts = options(home, mode);
    let trace = Arc::new(Mutex::new(Vec::new()));
    let observe = text(method) == "deadline";
    if observe {
        let events = trace.clone();
        let collect = opts.suite;
        let missing = mode == "missing";
        opts.suite = Arc::new(move |context| {
            events.lock().unwrap().push(s("collect"));
            if missing {
                return Err(agiw_orchestrator_mcp::suite_monitor::Exception {
                    class: "ValueError",
                    message: String::new(),
                });
            }
            collect(context)
        });
    }
    let handler = Handler::new(0, store, opts);
    if mode != "off" {
        handler.set_auto_unloader(Arc::new(Auto(mode == "missing", None)));
    }
    let headers = as_headers(headers);
    let held: Vec<_> = (0..if mode == "busy" { 3 } else { 0 })
        .map(|_| {
            handler
                .dispatch("GET", "/api/stream", &headers, |_| unreachable!())
                .unwrap()
        })
        .collect();
    let response = if observe {
        let mut extend = |duration: Duration| {
            let seconds = duration.as_secs_f64();
            trace.lock().unwrap().push(Value::Float(seconds));
        };
        handler
            .try_dispatch(
                "GET",
                text(path),
                &headers,
                |_| unreachable!(),
                Some(&mut extend),
            )
            .unwrap()
    } else {
        handler
            .dispatch(text(method), text(path), &headers, |length| {
                Some(
                    array(body)
                        .iter()
                        .take(length)
                        .map(|v| count(v) as u8)
                        .collect(),
                )
            })
            .unwrap()
    };
    if mode == "closed" && response.status == 423 {
        let follow = handler
            .dispatch("GET", OWNER, &headers, |_| unreachable!())
            .unwrap();
        assert_eq!(follow.payload, response.payload);
    }
    let fields = pairs(response.headers());
    let payload = if response.mime.starts_with("text/event-stream") {
        stream_chunk((frame != &Null).then_some(frame), 42).unwrap()
    } else {
        response.payload
    };
    drop(held);
    let reply = Array(vec![
        num(response.status as usize),
        fields,
        s(String::from_utf8(payload).unwrap()),
    ]);
    if observe {
        let events = trace.lock().unwrap().clone();
        Array(vec![Array(events), reply])
    } else {
        reply
    }
}

// server.py: def do_POST(self)
fn rust(home: &Path, case: &Value) -> Value {
    let args = array(case);
    match text(&args[0]) {
        "init" => {
            let error =
                validate_options(text(&args[1]), &args[2], &args[3], args[4].truthy()).unwrap_err();
            Array(vec![s(error.code()), s(&error.message)])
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

#[test]
// server.py: def do_POST(self)
fn reviewed_unload_rechecks_alias() {
    use agiw_orchestrator_mcp::model_control::{self, ModelControl, Runner};
    let root = Temp::new();
    let snapshot = r#"{"sampledAt":1000,"host":"mac","sources":[
        {"id":"lms-ps","state":"live","ageSeconds":0},
        {"id":"lmstudio-api","state":"live","ageSeconds":0,"modelsComplete":true}],
        "models":[{"id":"alias","instanceId":"alias","modelKey":"vendor/model",
        "host":"mac","state":"idle","ageSeconds":0,"source":"lms-ps",
        "loadedInstanceIds":["alias"],"queued":0,"loaded":true}]}"#;
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.));
    store.publish(&super::decode(snapshot), false).unwrap();
    let mut handler = Handler::new(0, store, options(&root.0, "on"));
    let rebound = super::decode(&snapshot.replace("vendor/model", "other/model"));
    let called = Arc::new(AtomicBool::new(false));
    let ran = called.clone();
    let mut config = model_control::Options::new(
        move || Ok(rebound.clone()),
        Runner::Injected(Box::new(move |_, _| {
            ran.store(true, Ordering::SeqCst);
            Ok(())
        })),
    );
    config.now = Box::new(|| 1000.);
    handler.model_control = ModelControl::new(config).unwrap();
    let send = |body: &[u8]| {
        handler
            .dispatch("POST", CONTROL, &standard_headers(body.len()), |_| {
                Some(body.to_vec())
            })
            .unwrap()
    };
    assert_eq!(
        send(br#"{"action":"unload","modelId":"alias","modelKey":null}"#).status,
        400
    );
    assert_eq!(
        send(br#"{"action":"load","modelId":"alias","modelKey":"vendor/model"}"#).status,
        400
    );
    let refused = send(br#"{"action":"unload","modelId":"alias","modelKey":"old/model"}"#);
    assert_eq!(
        refused.status,
        409,
        "{}",
        String::from_utf8_lossy(&refused.payload)
    );
    assert!(String::from_utf8_lossy(&refused.payload).contains("changed"));
    assert_eq!(
        send(br#"{"action":"unload","modelId":"alias","modelKey":"vendor/model"}"#).status,
        202
    );
    assert!(handler.model_control.join(&num(2), None).unwrap());
    assert!(text(handler.model_control.read().get("message").unwrap()).contains("changed"));
    assert!(!called.load(Ordering::SeqCst));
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
    let Array(denied) = &mut get("on", "/api/snapshot") else {
        unreachable!()
    };
    denied[3] = Array(Vec::new());
    cases.push(Array(std::mem::take(denied)));
    cases
}

// server.py: def do_POST(self)
fn post_cases() -> Vec<Value> {
    let mut cases = Vec::new();
    for (path, body) in [
        (CONTROL, "{}"),
        (CONTROL, r#"{"action":"load","modelId":"a"}"#),
        (CONTROL, r#"{"action":"unload","modelId":"alias"}"#),
        (
            CONTROL,
            r#"{"action":"unload","modelId":"alias","modelKey":"vendor/model"}"#,
        ),
        (
            CONTROL,
            r#"{"action":"unload","modelId":"alias","modelKey":null}"#,
        ),
        (
            CONTROL,
            r#"{"action":"unload","modelId":"alias","modelKey":"bad key"}"#,
        ),
        (
            CONTROL,
            r#"{"action":"load","modelId":"alias","modelKey":"vendor/model"}"#,
        ),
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
        (4, "²x"),
        (4, ""),
        (4, "1024"),
        (4, "٠٠٢"),
        (4, "4294967296"),
    ] {
        let mut headers = standard_headers(2);
        headers[index].1 = value.into();
        let Array(case) = &mut post("on", CONTROL, b"{}") else {
            unreachable!()
        };
        case[3] = pairs(headers);
        cases.push(Array(std::mem::take(case)));
    }
    for index in 0..5 {
        for duplicate in [false, true] {
            let mut headers = standard_headers(2);
            if duplicate {
                headers.push(headers[index].clone());
            } else {
                headers.remove(index);
            }
            let Array(case) = &mut post("on", CONTROL, b"{}") else {
                unreachable!()
            };
            case[3] = pairs(headers);
            cases.push(Array(std::mem::take(case)));
        }
    }
    let mut headers = standard_headers(2);
    headers.push(("Transfer-Encoding".into(), "".into()));
    let Array(case) = &mut post("on", CONTROL, b"{}") else {
        unreachable!()
    };
    case[3] = pairs(headers);
    cases.push(Array(std::mem::take(case)));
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
    let Array(frame) = &mut get("on", "/api/stream") else {
        unreachable!()
    };
    frame[5] = Value::object(vec![
        ("text", s(soup(rng, 20))),
        ("sequence", num(rng.below(100))),
    ]);
    cases.push(Array(std::mem::take(frame)));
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
    assert_eq!((gets.len(), posts.len()), (96, 82));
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

#[test]
// server.py: def do_GET(self)
fn suite_deadlines_match_python() {
    python_version::require_python();
    let temp = Temp::new();
    let observe = |mode: &str, path: &str, headers| {
        Array(vec![
            s("deadline"),
            s(mode),
            s(path),
            pairs(headers),
            Array(vec![]),
            Null,
        ])
    };
    let mut denied = standard_headers(0);
    denied[1].1 = "https://invalid.example".into();
    let cases = [
        observe("on", "/api/suite?q", standard_headers(0)),
        observe("nan", "/api/suite", standard_headers(0)),
        observe("missing", "/api/suite", standard_headers(0)),
        observe("on", "/api/components", standard_headers(0)),
        observe("on", "/api/suite", denied),
    ];
    for (case, expected) in cases.iter().zip(oracle(SCRIPT, &temp.0, &cases)) {
        assert_eq!(rust(&temp.0, case), expected, "{case:?}");
    }
}

// server.py: def do_GET(self)
fn get_status(handler: &Handler, path: &str) -> Value {
    let headers = [("Host".into(), "127.0.0.1:0".into())];
    handler
        .dispatch("GET", path, &headers, |_| None)
        .map_or(Null, |reply| num(reply.status.into()))
}

#[test]
// server.py: def do_GET(self)
fn suite_collector_errors() {
    use agiw_orchestrator_mcp::suite_monitor::Exception;
    python_version::require_python();
    let temp = Temp::new();
    let classes = [
        "OSError",
        "FileNotFoundError",
        "PermissionError",
        "IsADirectoryError",
        "NotADirectoryError",
        "FileExistsError",
        "InterruptedError",
        "BlockingIOError",
        "TimeoutError",
        "BrokenPipeError",
        "ChildProcessError",
        "ProcessLookupError",
        "UnsupportedOperation",
        "gaierror",
        "herror",
        "ConnectionError",
        "ConnectionRefusedError",
        "ConnectionAbortedError",
        "ConnectionResetError",
        "RemoteDisconnected",
        "URLError",
        "ValueError",
        "UnicodeError",
        "UnicodeEncodeError",
        "UnicodeDecodeError",
        "UnicodeTranslateError",
        "JSONDecodeError",
        "TOMLDecodeError",
        "TypeError",
        "RecursionError",
        "OverflowError",
        "RuntimeError",
        "AttributeError",
        "InvalidURL",
        "BadStatusLine",
        "UnknownProtocol",
        "IncompleteRead",
        "LineTooLong",
        "ProbeError",
    ];
    let cases = classes.map(|class| Array(vec![s("raise"), s(class), Null]));
    let expected = oracle(include_str!("../suite_depth.pyfragment"), &temp.0, &cases);
    let mut differences = Vec::new();
    for (class, expected) in classes.into_iter().zip(expected) {
        let mut opts = options(&temp.0, "on");
        opts.suite = Arc::new(move |_| {
            Err(Exception {
                class,
                message: String::new(),
            })
        });
        let handler = Handler::new(0, Arc::new(SnapshotStore::new()), opts);
        let actual = get_status(&handler, "/api/suite");
        if actual != expected {
            differences.push((class, actual, expected));
        }
    }
    assert!(differences.is_empty(), "{differences:?}");
}

#[test]
// server.py: def do_GET(self)
fn suite_dump_depth_on_handler_stack() {
    let mut oracle = super::suite_oracle::Oracle::new(include_str!("../suite_depth.pyfragment"));
    let mut cases = vec![
        ("/api/suite", 500_000, "null"),
        ("/api/suite", 9996, "null"),
        ("/api/suite", 9997, "null"),
        ("/api/suite", 9995, "nan"),
        ("/api/suite", 9996, "nan"),
        ("/api/suite", 9997, "nan-first"),
        ("/api/suite", 9997, "nan-last"),
        ("/api/snapshot", 492, "null"),
        ("/api/snapshot", 493, "null"),
        ("/api/snapshot", 500_000, "null"),
        ("/api/eci-tuning", 9997, "null"),
        ("/api/eci-jobs", 9996, "null"),
        ("/api/eci-jobs", 9997, "null"),
        ("/api/components", 9996, "nan"),
        ("/api/components", 9997, "null"),
        ("/api/components/jev", 9997, "nan-first"),
        (OWNER, 9997, "null"),
        (AUTO, 9997, "null"),
    ];
    let (mut rng, count) = super::suite_oracle::corpus(8);
    for _ in 0..count {
        cases.push((
            *rng.choice(&["/api/components", "/api/components/jev", OWNER, AUTO]),
            9994 + rng.below(6),
            *rng.choice(&["null", "nan", "nan-first", "nan-last"]),
        ));
    }
    let run = || {
        for (path, depth, leaf) in cases {
            let expected = oracle.ask(&Array(vec![
                s("dump"),
                s(path),
                Array(vec![num(depth), s(leaf)]),
            ]));
            let mut data = if leaf == "nan" {
                Value::Float(f64::NAN)
            } else {
                Null
            };
            for _ in 1..depth {
                data = Array(vec![data]);
            }
            let data = match leaf {
                "nan-first" => Array(vec![Value::Float(f64::NAN), data]),
                "nan-last" => Array(vec![data, Value::Float(f64::NAN)]),
                _ => Value::object(vec![("sampledAt", num(0)), ("extra", data)]),
            };
            let mut store = SnapshotStore::with_clock(|| 0.);
            let mut opts = options(&oracle.home, "on");
            let mut auto = None;
            match path {
                OWNER => {
                    opts.repair = Some(Arc::new(Owner {
                        fail_start: false,
                        status: data,
                    }))
                }
                AUTO => auto = Some(Auto(false, Some(data))),
                "/api/snapshot" => store = store.with_retained_snapshot(data),
                "/api/components" => opts.components = Some(Arc::new(move |_| data.clone())),
                "/api/components/jev" => opts.jev = Some(Arc::new(move |_| data.clone())),
                "/api/eci-tuning" => opts.tuning = Arc::new(move || Ok(Some(data.clone()))),
                "/api/eci-jobs" => {
                    opts.check_jobs = Some(Arc::new(move |_, _| Some((200, data.clone()))))
                }
                _ => opts.suite = Arc::new(move |_| Ok(Some(data.clone()))),
            }
            let handler = Handler::new(0, Arc::new(store), opts);
            if let Some(auto) = auto {
                handler.set_auto_unloader(Arc::new(auto));
            }
            assert_eq!(
                get_status(&handler, path),
                expected,
                "{path} {depth} {leaf}"
            );
        }
    };
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(agiw_orchestrator_mcp::http::THREAD_STACK)
            .spawn_scoped(scope, run)
            .unwrap();
    });
}

struct Shutdown(Arc<MonitorServer>);

impl Drop for Shutdown {
    // server.py: def shutdown(*_)
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

// server.py: def process_request_thread(self, request, client_address)
fn raw_request(port: u16, case: &Value) -> Vec<u8> {
    use std::fmt::Write;
    let [method, _, path, headers, body, _] = array(case) else {
        panic!("request")
    };
    let mut head = format!("{} {} HTTP/1.0\r\n", text(method), text(path));
    for (name, mut value) in as_headers(headers) {
        if matches!(name.as_str(), "Host" | "Origin") {
            value = value.replace(":0", &format!(":{port}"));
        }
        write!(head, "{name}: {value}\r\n").unwrap();
    }
    head.push_str("\r\n");
    let mut bytes: Vec<_> = head.chars().map(|c| u8::try_from(c).unwrap()).collect();
    bytes.extend(array(body).iter().map(|v| count(v) as u8));
    bytes
}

// server.py: def process_request_thread(self, request, client_address)
fn raw_input(enabled: Value, case: &Value) -> Value {
    Array(vec![
        enabled,
        Array(
            raw_request(0, case)
                .into_iter()
                .map(|b| num(b.into()))
                .collect(),
        ),
    ])
}

// server.py: def process_request_thread(self, request, client_address)
fn send(port: u16, case: &Value, read_timeout: Duration) -> std::net::TcpStream {
    use std::io::Write;
    let mut socket = std::net::TcpStream::connect_timeout(
        &([127, 0, 0, 1], port).into(),
        Duration::from_secs(2),
    )
    .unwrap();
    socket.set_read_timeout(Some(read_timeout)).unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket.write_all(&raw_request(port, case)).unwrap();
    socket
}

// server.py: def process_request_thread(self, request, client_address)
fn exchange(port: u16, case: &Value, expected: &Value) -> std::io::BufReader<std::net::TcpStream> {
    use std::io::{BufRead, Read};
    let mut reader = std::io::BufReader::new(send(port, case, Duration::from_secs(5)));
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

// server.py: def mac_online_code_controls_enabled()
fn check_owner_requests(states: &[Value], statuses: &[u16]) {
    python_version::require_python();
    let temp = Temp::new();
    let native = states[0] == Null;
    let initial = if native {
        mac_online_code_controls_enabled()
    } else {
        states[0].truthy()
    };
    let enabled = Arc::new(AtomicBool::new(initial));
    let mut config = options(&temp.0, "on");
    if native {
        config.controls_enabled = Arc::new(|| panic!("launch used injected eligibility"));
        config = launch_options(config, &temp.0, true, Some("fixture".into()), false, None);
    } else {
        let flag = enabled.clone();
        config.controls_enabled = Arc::new(move || flag.load(Ordering::SeqCst));
    }
    let handler = Handler::new(0, Arc::new(SnapshotStore::new()), config);
    assert_eq!(handler.repair.is_some(), initial);
    let body = br#"{"reviewed":true,"scope":"local"}"#;
    let requests = [get("on", OWNER), post("on", REPAIRS[2], body)];
    let cases: Vec<_> = states
        .iter()
        .flat_map(|state| {
            requests
                .iter()
                .map(move |case| raw_input(state.clone(), case))
        })
        .collect();
    assert_eq!(cases.len(), statuses.len());
    for (i, answer) in oracle(RAW, &temp.0, &cases).into_iter().enumerate() {
        let allowed = if native {
            initial
        } else {
            array(&cases[i])[0].truthy()
        };
        enabled.store(allowed, Ordering::SeqCst);
        let args = array(&requests[i % 2]);
        let response = handler
            .dispatch(
                text(&args[0]),
                text(&args[2]),
                &as_headers(&args[3]),
                |length| {
                    assert!(initial && allowed);
                    assert_eq!(length, body.len());
                    Some(body.to_vec())
                },
            )
            .unwrap();
        assert_eq!(response.status, statuses[i]);
        assert_eq!(
            Array(vec![
                num(response.status.into()),
                s(std::str::from_utf8(&response.payload).unwrap())
            ]),
            answer
        );
    }
}

#[test]
// server.py: def mac_online_code_controls_enabled()
fn owner_eligibility_is_checked_per_request() {
    check_owner_requests(
        &[Bool(true), Bool(false), Bool(true)],
        &[200, 202, 501, 501, 200, 202],
    );
}

#[test]
// server.py: def main()
fn launch_pins_owner_eligibility() {
    let statuses = if mac_online_code_controls_enabled() {
        [200, 202]
    } else {
        [501, 501]
    };
    check_owner_requests(&[Null], &statuses);
}

#[test]
// server.py: def __init__(self, address, store, **options)
fn disabled_at_construction_stays_disabled() {
    check_owner_requests(&[Bool(false), Bool(true)], &[501; 4]);
}

// server.py: def publish(self, data, *, partial=False)
fn nonfinite_snapshot() -> Arc<SnapshotStore> {
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.0));
    store
        .publish(
            &super::decode(r#"{"sampledAt":999.5,"inference":{"value":NaN}}"#),
            false,
        )
        .unwrap();
    store
}

// server.py: def do_POST(self)
fn post_with_length(length: &str) -> Value {
    let Array(case) = &mut post("on", CONTROL, b"") else {
        unreachable!()
    };
    let mut headers = standard_headers(0);
    headers[4].1 = length.to_owned();
    case[3] = pairs(headers);
    Array(std::mem::take(case))
}

#[test]
// server.py: def do_POST(self)
fn unicode_digit_lengths_require_ascii() {
    python_version::require_python();
    let temp = Temp::new();
    let handler = Handler::new(0, Arc::new(SnapshotStore::new()), options(&temp.0, "on"));
    let (mut rng, count) = super::corpus();
    let mut lengths = DIGIT_LENGTHS.map(String::from).to_vec();
    for _ in 0..count {
        let mut length = rng.choice(&DIGIT_LENGTHS).to_string();
        for _ in 0..rng.below(12) {
            length.push_str(rng.choice(&["0", "９", "₈", "፩", "⑼", "𐩀"]));
        }
        lengths.push(length);
    }
    let cases: Vec<_> = lengths.iter().map(|s| post_with_length(s)).collect();
    for ((case, length), answer) in cases
        .iter()
        .zip(lengths)
        .zip(oracle(SCRIPT, &temp.0, &cases))
    {
        let headers = as_headers(&array(case)[3]);
        let response = handler
            .dispatch("POST", CONTROL, &headers, |_| unreachable!())
            .expect("411 reply");
        assert_eq!(response.status, 411, "{length}");
        assert_eq!(array(&answer)[0], num(411));
        assert_eq!(
            array(&answer)[2],
            s(std::str::from_utf8(&response.payload).unwrap())
        );
    }
}

#[test]
// server.py: def do_POST(self)
fn raw_non_ascii_lengths_require_ascii() {
    python_version::require_python();
    let temp = Temp::new();
    let handler = Handler::new(0, Arc::new(SnapshotStore::new()), options(&temp.0, "on"));
    let mut cases = DIGIT_LENGTHS
        .map(|length| {
            let latin1: String = length.bytes().map(char::from).collect();
            post_with_length(&latin1)
        })
        .to_vec();
    cases.extend(["¹", "²", "³", "¹2", "0³", "2²", "¹²³"].map(post_with_length));
    let inputs: Vec<_> = cases
        .iter()
        .map(|case| raw_input(Bool(true), case))
        .collect();
    for (case, answer) in cases.iter().zip(oracle(RAW, &temp.0, &inputs)) {
        let response = raw_dispatch(&handler, case).unwrap();
        assert_eq!(response.status, 411);
        assert_eq!(
            answer,
            Array(vec![
                num(411),
                s(std::str::from_utf8(&response.payload).unwrap())
            ])
        );
    }
}

// server.py: def handle_error(self, *_)
fn no_reply_cases(home: &Path) -> Vec<Value> {
    let nonfinite = "Out of range float values are not JSON compliant: nan";
    let mut cases = vec![
        (get("on", "http://[bad"), "Invalid IPv6 URL".to_owned()),
        (get("on", "/api/snapshot"), nonfinite.to_owned()),
        (get("on", "/api/inference"), nonfinite.to_owned()),
    ];
    cases.push((
        post_with_length(&"1".repeat(4301)),
        "Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; use sys.set_int_max_str_digits() to increase the limit".to_owned(),
    ));
    let inputs: Vec<_> = cases
        .iter()
        .map(|(case, _)| raw_input(Bool(true), case))
        .collect();
    let answers = oracle(RAW, home, &inputs);
    cases
        .into_iter()
        .zip(answers)
        .map(|((case, message), answer)| {
            assert_eq!(answer, Array(vec![s("VALUEERROR"), s(&message), s("")]));
            case
        })
        .collect()
}

// server.py: def process_request_thread(self, request, client_address)
fn raw_dispatch(handler: &Handler, case: &Value) -> Option<Response> {
    let args = array(case);
    let raw = raw_request(0, case);
    let start = raw.iter().position(|&byte| byte == b'\n').unwrap() + 1;
    let headers = agiw_orchestrator_mcp::http_client::parse_headers(&raw[start..]);
    handler.dispatch(text(&args[0]), text(&args[2]), &headers, |_| unreachable!())
}

#[test]
// server.py: def handle_error(self, *_)
fn uncaught_handler_errors_write_nothing() {
    python_version::require_python();
    let temp = Temp::new();
    let handler = Handler::new(0, nonfinite_snapshot(), options(&temp.0, "on"));
    for case in no_reply_cases(&temp.0) {
        assert!(raw_dispatch(&handler, &case).is_none(), "{case:?}");
    }
}

#[test]
// server.py: def handle_error(self, *_)
fn monitor_worker_start_failure_closes_without_reply() {
    python_version::require_python();
    let temp = Temp::new();
    let handler = Handler::new(
        0,
        Arc::new(SnapshotStore::new()),
        options(&temp.0, "thread"),
    );
    let body = br#"{"reviewed":true,"scope":"local"}"#;
    let case = post("thread", REPAIRS[2], body);
    let rows = oracle(RAW, &temp.0, &[raw_input(s("thread"), &case)]);
    assert_eq!(
        rows,
        [Array(vec![
            s("RUNTIMEERROR"),
            s("can't start new thread"),
            s("")
        ])]
    );
    let headers = standard_headers(body.len());
    assert!(handler
        .dispatch("POST", REPAIRS[2], &headers, |_| Some(body.to_vec()))
        .is_none());
}

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn monitor_closes_without_reply_loopback() {
    use std::io::Read;
    python_version::require_python();
    let temp = Temp::new();
    let cases = no_reply_cases(&temp.0);
    let server = MonitorServer::new(0, nonfinite_snapshot(), options(&temp.0, "on"))
        .expect("bind monitor to an ephemeral IPv4 loopback port");
    std::thread::scope(|scope| {
        let _shutdown = Shutdown(server.clone());
        scope.spawn(|| server.serve_forever());
        for case in cases {
            let limit = Duration::from_secs(1);
            let start = Instant::now();
            let mut bytes = Vec::new();
            send(server.port(), &case, limit)
                .read_to_end(&mut bytes)
                .unwrap();
            assert!(start.elapsed() < limit, "slow close: {case:?}");
            assert!(bytes.is_empty(), "{case:?}");
        }
    });
}

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn suite_survives_ordinary_deadline_loopback() {
    python_version::require_python();
    let temp = Temp::new();
    let case = get("on", "/api/suite?q");
    let answer = oracle(SCRIPT, &temp.0, std::slice::from_ref(&case)).remove(0);
    let mut opts = options(&temp.0, "on");
    let collect = opts.suite;
    opts.suite = Arc::new(move |context| {
        std::thread::sleep(Duration::from_millis(2500));
        collect(context)
    });
    let server = MonitorServer::new(0, Arc::new(SnapshotStore::new()), opts).unwrap();
    std::thread::scope(|scope| {
        let _shutdown = Shutdown(server.clone());
        scope.spawn(|| server.serve_forever());
        let start = Instant::now();
        drop(exchange(server.port(), &case, &answer));
        assert!(start.elapsed() > agiw_orchestrator_mcp::http::REQUEST_DEADLINE);
    });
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

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn monitor_survives_resets_loopback() {
    use crate::{oracle_io, socket_resets};
    use agiw_orchestrator_mcp::machine_links::RESERVED_PORTS;
    use std::io::Read;
    python_version::require_python();
    let temp = Temp::new();
    let health = get("off", "/monitor");
    let answer = oracle(SCRIPT, &temp.0, std::slice::from_ref(&health)).remove(0);
    assert_eq!(count(&array(&answer)[0]), 200);
    let mut reserved = RESERVED_PORTS.to_vec();
    reserved.extend([38400, 38511]);
    let server = (0..8)
        .map(|_| {
            MonitorServer::new(0, Arc::new(SnapshotStore::new()), options(&temp.0, "off"))
                .expect("bind monitor to an ephemeral IPv4 loopback port")
        })
        .find(|server| !reserved.contains(&server.port()))
        .expect("unreserved monitor port");
    server.set_auto_unloader(Arc::new(Auto(false, None)));
    let mut python = oracle_io::Oracle::new(
        std::process::Command::new(oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../server_resets.pyfragment"),
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .args(reserved.iter().map(u16::to_string))
            .env_clear()
            .env("HOME", &temp.0)
            .env("TMPDIR", &temp.0)
            .current_dir(&temp.0),
    );
    let python_port = python.read().trim().parse::<u16>().unwrap();
    let pid = python.id();
    let rust_pid = std::process::id();
    std::thread::scope(|scope| {
        let _shutdown = Shutdown(server.clone());
        let worker = scope.spawn(|| server.serve_forever());
        for port in [python_port, server.port()] {
            let mut probe = || {
                drop(exchange(port, &health, &answer));
                assert_eq!(python.ask("pid"), format!("{pid}\n"));
                assert_eq!(std::process::id(), rust_pid);
                assert!(!worker.is_finished());
            };
            let mut case = post("off", AUTO, br#"{"enabled":true}"#);
            let full = raw_request(port, &case);
            let host = format!("127.0.0.1:{port}");
            let denied = format!(
                "POST {AUTO} HTTP/1.0\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Length: 2\r\n\r\n{{}}"
            );
            for payload in [
                b"".as_slice(),
                b"POST /api/mod",
                b"GET /monitor HTTP/1.0\r\nHost: 127.",
                &full[..full.len() - 1],
                denied.as_bytes(),
                &full,
                &raw_request(port, &get("off", "/api/stream")),
            ] {
                socket_resets::reset(
                    &temp.0,
                    port,
                    payload,
                    if payload.is_empty() { 50 } else { 1 },
                );
                probe();
            }
            let body = br#"{"action":"connection-check"}"#;
            assert_eq!(body.len(), 29);
            let request = post("off", JEV, body);
            let bytes = raw_request(port, &request);
            let payload = &bytes[..bytes.len() - (body.len() - 2)];
            assert_eq!(bytes.len() - payload.len(), body.len() - 2);
            for _ in 0..10 {
                socket_resets::reset(&temp.0, port, payload, 100);
                probe();
            }
            drop(socket_resets::idle(port, 20));
            probe();
            let Array(fields) = &mut case else {
                unreachable!()
            };
            fields[4] = Array(vec![num(123)]);
            let mut response = Vec::new();
            send(port, &case, Duration::from_secs(5))
                .read_to_end(&mut response)
                .unwrap();
            assert!(response.is_empty(), "body timeout wrote {response:?}");
            probe();
        }
    });
    python.finish();
}

#[test]
// server.py: def do_POST(self)
fn folded_request_headers_match_python() {
    python_version::require_python();
    let temp = Temp::new();
    let handler = Handler::new(0, Arc::new(SnapshotStore::new()), options(&temp.0, "on"));
    let base = post("on", CONTROL, b"{}");
    let headers = standard_headers(2);
    let mut cases = vec![base.clone()];
    for i in 0..headers.len() {
        for prefix in ["\r\n ", "\r\n\t "] {
            let mut folded = headers.clone();
            folded[i].1 = format!("{prefix}{}", folded[i].1);
            let Array(case) = &mut base.clone() else {
                unreachable!()
            };
            case[3] = pairs(folded);
            cases.push(Array(std::mem::take(case)));
        }
    }
    let inputs: Vec<_> = cases
        .iter()
        .map(|case| raw_input(Bool(true), case))
        .collect();
    let oracle_answers = oracle(RAW, &temp.0, &inputs);
    let mut python_status = None;
    for (case, answer) in cases.iter().zip(oracle_answers) {
        let bytes = raw_request(0, case);
        let header_end = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
        let body_start = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let headers =
            agiw_orchestrator_mcp::http_client::parse_headers(&bytes[header_end..body_start]);
        let response = handler
            .dispatch("POST", CONTROL, &headers, |_| {
                Some(bytes[body_start..].to_vec())
            })
            .unwrap();
        let rust_answer = Array(vec![
            num(response.status.into()),
            s(std::str::from_utf8(&response.payload).unwrap()),
        ]);
        assert_eq!(answer, rust_answer);
        let [status, _] = array(&answer) else {
            panic!("answer")
        };
        if let Some(prev) = &python_status {
            assert_eq!(prev, status);
        } else {
            python_status = Some(status.clone());
        }
    }
}

#[test]
// server.py: def do_GET(self)
fn malformed_snapshot_drops_only_dependent_requests() {
    let temp = Temp::new();
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.));
    let handler = Handler::new(0, store.clone(), options(&temp.0, "closed"));
    store
        .publish(&super::decode(r#"{"sampledAt":[1]}"#), false)
        .unwrap();
    for path in [
        "/api/snapshot",
        "/api/inference",
        "/api/online-code-mode/readiness",
    ] {
        assert!(
            raw_dispatch(&handler, &get("off", path)).is_none(),
            "{path}"
        );
    }
    let body = br#"{"reviewed":true,"scope":"local"}"#;
    assert!(handler
        .dispatch("POST", REPAIRS[2], &standard_headers(body.len()), |_| Some(
            body.to_vec()
        ))
        .is_none());
    assert_eq!(
        raw_dispatch(&handler, &get("off", CONTROL)).unwrap().status,
        200
    );
    store
        .publish(&super::decode(r#"{"sampledAt":true}"#), false)
        .unwrap();
    assert_eq!(
        raw_dispatch(&handler, &get("off", "/api/snapshot"))
            .unwrap()
            .status,
        200
    );
}

#[test]
// server.py: def process_request_thread(self, request, client_address)
fn monitor_survives_bad_snapshot_get_loopback() {
    use std::io::Read;
    let temp = Temp::new();
    let store = Arc::new(SnapshotStore::with_clock(|| 1000.));
    store
        .publish(&super::decode(r#"{"sampledAt":[1]}"#), false)
        .unwrap();
    let server = MonitorServer::new(0, store.clone(), options(&temp.0, "off")).unwrap();
    std::thread::scope(|scope| {
        let _shutdown = Shutdown(server.clone());
        scope.spawn(|| server.serve_forever());
        let request = |path| {
            let mut bytes = Vec::new();
            send(server.port(), &get("off", path), Duration::from_secs(2))
                .read_to_end(&mut bytes)
                .unwrap();
            bytes
        };
        assert!(request("/api/snapshot").is_empty());
        assert!(request(CONTROL).starts_with(b"HTTP/1.0 200 "));
        store
            .publish(&super::decode(r#"{"sampledAt":true}"#), false)
            .unwrap();
        assert!(request("/api/snapshot").starts_with(b"HTTP/1.0 200 "));
    });
}

#[test]
fn panic_in_handler_closes_response_and_releases_slot() {
    let root = Temp::new();
    let mut options = Options::new(&root.0);
    options.suite = Arc::new(|_| panic!("private detail"));
    let handler = Handler::new(0, SnapshotStore::new().into(), options);
    let get = |path| {
        handler
            .dispatch("GET", path, &standard_headers(0), |_| None)
            .unwrap()
    };
    for _ in 0..5 {
        let response = get("/api/suite");
        assert_eq!(response.status, 500);
        assert!(response
            .headers()
            .contains(&("Connection".into(), "close".into())));
        assert!(!String::from_utf8_lossy(&response.payload).contains("private detail"));
    }
    assert_eq!(get("/api/snapshot").status, 503);
}

#[test]
fn panic_in_locked_read_discards_snapshot() {
    let root = Temp::new();
    let first = AtomicBool::new(true);
    let store = Arc::new(
        SnapshotStore::with_clock(move || {
            assert!(!first.swap(false, Ordering::Relaxed));
            10.
        })
        .with_retained_snapshot(Value::object(vec![("sampledAt", num(10))])),
    );
    let handler = Handler::new(0, store.clone(), Options::new(&root.0));
    let get = || {
        handler
            .dispatch("GET", "/api/snapshot", &standard_headers(0), |_| None)
            .unwrap()
    };
    assert_eq!(get().status, 500);
    assert_eq!(store.latest().unwrap(), None);
    assert_eq!(get().status, 503);
}
