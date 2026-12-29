use super::{fuzz, oracle, outcome, parse, soup, Temp, XorShift64Star};
use agiw_orchestrator_mcp::json::{
    self, Value,
    Value::{Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::peer_link::*;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const SCRIPT: &str = include_str!("../peer_link_status.pyfragment");
const FIXTURE: &str = "Fixture.invalid";

#[derive(Default)]
struct Cases {
    inputs: Vec<Value>,
    expected: Vec<Value>,
}

impl Cases {
    // peer_link.py: def validate_status(doc, host, now=None)
    fn add(&mut self, op: &str, mut args: Vec<Value>, answer: Result<Value, Error>) {
        args.insert(0, Value::string(op));
        self.inputs.push(Array(args));
        self.expected
            .push(Array(vec![outcome(answer), Array(vec![])]));
    }

    // peer_link.py: def project_status(doc)
    fn check(self, home: &Path) {
        let actual = oracle(SCRIPT, &self.inputs, home);
        for (i, (a, b)) in self.expected.iter().zip(actual).enumerate() {
            assert_eq!(a, &b, "status case {i}");
        }
    }

    // peer_link.py: def validate_status(doc, host, now=None)
    fn validate(&mut self, doc: Value, kind: &str, now: Option<f64>) {
        let result = validate_status(&doc, kind, now).cloned();
        self.add(
            "validate_status",
            vec![doc, Value::string(kind), now.map_or(Null, Float)],
            result,
        );
    }

    // peer_link.py: def lmstudio_status(base, host)
    fn inventory(&mut self, first: Option<&str>, second: Option<&str>, now: f64) {
        self.inventory_with_error(first, second, now, Error::new("OSERROR", "offline"));
    }

    // peer_link.py: def lmstudio_status(base, host)
    fn inventory_with_error(
        &mut self,
        first: Option<&str>,
        second: Option<&str>,
        now: f64,
        error: Error,
    ) {
        let mut calls = Vec::new();
        let result = lmstudio_status(
            "mac",
            FIXTURE,
            || now,
            |path| {
                calls.push(Value::string(path));
                let raw = match path {
                    "/api/v0/models" => first,
                    "/v1/models" => second,
                    _ => panic!("unexpected inventory path"),
                };
                raw.map(|body| body.as_bytes().to_vec())
                    .ok_or_else(|| error.clone())
            },
        );
        self.inputs.push(Array(vec![
            Value::string("lmstudio_status"),
            Value::string("mac"),
            Value::string(FIXTURE),
            Float(now),
            first.map_or(Null, Value::string),
            second.map_or(Null, Value::string),
            Value::string(error.code),
        ]));
        self.expected
            .push(Array(vec![outcome(result), Array(calls)]));
    }
}

// peer_link.py: def _scalar(value, kind, limit=128)
fn scalar(rng: &mut XorShift64Star) -> Value {
    match rng.below(10) {
        0 => Null,
        1 => Bool(rng.below(2) == 0),
        2 => Value::integer(rng.below(8) as i128 - 2),
        3 => Float((rng.next_u64() as i32) as f64 / 1024.),
        4 => Value::string("🦀".repeat(rng.below(120))),
        5 => Value::Integer("9".repeat(320)),
        6 => Value::object(vec![("active", Bool(rng.below(2) == 0))]),
        7 => Array(vec![]),
        _ => Value::string(soup(rng, 8)),
    }
}

// peer_link.py: def project_status(doc)
fn document(rng: &mut XorShift64Star) -> Value {
    let mut row = parse(r#"{"id":"model","loadedState":"loaded","extra":"discard"}"#);
    let mut doc = parse(
        r#"{"schemaVersion":1,"observedAt":"1970-01-01T00:00:00Z","host":"mac","extra":"discard"}"#,
    );
    for field in [
        "host",
        "activity",
        "lane",
        "servedModel",
        "slotsBusy",
        "slotsTotal",
        "liveTokensPerSecond",
    ] {
        row.set(field, scalar(rng));
    }
    for field in [
        "handsOff",
        "version",
        "producer",
        "edition",
        "health",
        "observedUnix",
        "modelsTotal",
        "loadedListComplete",
    ] {
        doc.set(field, scalar(rng));
    }
    let mut gpu = Value::object(vec![]);
    for field in [
        "name",
        "utilizationPercent",
        "memoryUsedMiB",
        "memoryTotalMiB",
        "temperatureC",
        "unknown",
    ] {
        gpu.set(field, scalar(rng));
    }
    doc.set(
        "gpus",
        Array(vec![Null, gpu.clone(), scalar(rng), gpu.clone(), gpu]),
    );
    doc.set(
        "memory",
        Value::object(vec![
            ("availablePercent", scalar(rng)),
            ("level", scalar(rng)),
        ]),
    );
    let state = *rng.choice(&[
        "ready",
        "ready\n",
        "unknown",
        "configured",
        "a-1",
        "too-long-for-the-state-words",
        "0bad",
        "",
    ]);
    let component = Value::object(vec![
        ("id", Value::string("nisi")),
        ("label", Value::string("discard")),
        ("state", Value::string(state)),
        ("detail", scalar(rng)),
        ("lastJudgedAgeSeconds", scalar(rng)),
    ]);
    doc.set("components",Array(vec![Null,component.clone(),component,parse(r#"{"id":"jev","state":"configured","detail":"Jev opted in on this Mac (key never read or shared)"}"#)]));
    doc.set("models", Array(vec![row]));
    doc
}

#[test]
// peer_link.py: def project_status(doc)
fn malformed_projection_inputs() {
    let mut cases = Cases::default();
    let mut docs = vec![
        parse("{}"),
        parse(r#"{"models":[]}"#),
        parse(r#"{"observedAt":null}"#),
        Null,
        Array(vec![]),
    ];
    let mut models = vec![
        Null,
        Bool(true),
        Value::integer(7),
        Float(1.25),
        Value::string(""),
        Value::string("x"),
        parse("{}"),
        Array(vec![]),
        parse("[{}]"),
        parse(r#"[{"id":"m"}]"#),
        parse(r#"[{"id":0}]"#),
        parse(r#"[{"id":[],"loadedState":null}]"#),
        parse(r#"[{"id":{}}]"#),
    ];
    let (mut rng, count) = crate::suite_oracle::corpus(64);
    for _ in 0..count {
        let model = match rng.below(5) {
            0 => parse("{}"),
            1 => Value::string(crate::suite_oracle::soup(&mut rng, 6)),
            2 => Array(vec![]),
            3 => Bool(false),
            _ => Null,
        };
        models.push(if rng.below(2) == 0 {
            Array(vec![model])
        } else {
            model
        });
    }
    for value in models {
        for complete in [Null, Bool(false), Bool(true)] {
            docs.push(Value::object(vec![
                ("observedAt", Null),
                ("models", value.clone()),
                ("loadedListComplete", complete),
            ]));
        }
    }
    for doc in docs {
        let result = project_status(&doc);
        cases.add("project_status", vec![doc], result);
    }
    cases.check(&Temp::new().0);
}

#[test]
// peer_link.py: def project_status(doc)
fn projection_and_validation() {
    let home = Temp::new();
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let base = parse(
        r#"{"schemaVersion":1,"observedAt":"1970-01-01T00:00:00Z","host":"mac","models":[]}"#,
    );
    for now in [None, Some(60.0), Some(-60.0), Some(60.001), Some(-60.001)] {
        cases.validate(base.clone(), "mac", now);
    }
    for (field, bad) in [
        ("schemaVersion", Bool(true)),
        ("schemaVersion", Float(1.)),
        ("models", Null),
        ("models", parse(r#"[{"id":"","loadedState":"unknown"}]"#)),
        ("models", parse(r#"[{"id":"m","loadedState":"fault"}]"#)),
        ("models", Array(vec![Null])),
        ("observedAt", Null),
        ("observedAt", Value::string("not a time")),
        ("observedAt", Value::string("2024-02-30T00:00:00Z")),
        ("host", Value::string("linux")),
    ] {
        let mut doc = base.clone();
        doc.set(field, bad);
        cases.validate(doc, "mac", Some(0.));
    }
    let mut boundary = base.clone();
    boundary.set(
        "models",
        parse(&format!(
            r#"[{{"id":"{}\ud800x","loadedState":"loaded","host":"\udfff"}}]"#,
            "a".repeat(255)
        )),
    );
    let projected = project_status(&boundary);
    cases.add("project_status", vec![boundary], projected);
    for at in [Float(0.), Null, Bool(true), Value::string("bad")] {
        let mut timed = base.clone();
        let mut model = parse(r#"{"id":"m","loadedState":"loaded","activity":"idle"}"#);
        model.set("slotObservedUnix", at);
        timed.set("models", Array(vec![model]));
        let projected = project_status(&timed);
        cases.add("project_status", vec![timed], projected);
    }
    let mut capped = base;
    capped.set(
        "models",
        Array(vec![parse(r#"{"id":"m","loadedState":"inactive"}"#); 33]),
    );
    capped.set("loadedListComplete", Bool(true));
    capped.set("modelsTotal", Value::integer(65536));
    cases.validate(capped.clone(), "mac", None);
    let projected = project_status(&capped);
    cases.add("project_status", vec![capped], projected);
    for _ in 0..count {
        let mut doc = document(&mut rng);
        let hands = doc.get("handsOff").expect("handsOff");
        cases.add(
            "hands_off_flag",
            vec![hands.clone()],
            Ok(hands_off_flag(hands).map_or(Null, Bool)),
        );
        let projected = project_status(&doc);
        cases.add("project_status", vec![doc.clone()], projected);
        match rng.below(5) {
            0 => doc.set("observedAt", scalar(&mut rng)),
            1 => doc.set("schemaVersion", scalar(&mut rng)),
            2 => doc.set("models", scalar(&mut rng)),
            3 => {
                doc.set("kind", Value::string("agiw-peer"));
                doc.set("platform", Value::string("mac"));
            }
            _ => {}
        }
        cases.validate(doc, "mac", Some(0.));
    }
    cases.check(&home.0);
}

#[test]
// peer_link.py: def _cmd_run(args, parser)
fn cli_clock_before_epoch() {
    let temp = Temp::new();
    let mut cases = Cases::default();
    let delta = Duration::from_millis(1250);
    for (clock, seconds) in [
        (UNIX_EPOCH - delta, -1.25),
        (UNIX_EPOCH, 0.0),
        (UNIX_EPOCH + delta, 1.25),
    ] {
        cases.add(
            "minimal_status",
            vec![
                Value::string("linux"),
                Value::string(FIXTURE),
                Float(seconds),
            ],
            minimal_status("linux", FIXTURE, cli::unix_seconds(clock)),
        );
    }
    cases.check(&temp.0);
}

#[test]
// peer_link.py: def file_status(path, max_age=30.0)
fn status_providers() {
    let temp = Temp::new();
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    for name in [None, Some("nt"), Some("posix")] {
        for platform in [
            None,
            Some("linux"),
            Some("linux2"),
            Some("darwin"),
            Some("win32"),
        ] {
            cases.add(
                "detect_host_kind",
                vec![
                    name.map_or(Null, Value::string),
                    platform.map_or(Null, Value::string),
                ],
                Ok(Value::string(detect_host_kind(name, platform))),
            );
        }
    }
    for base in ["", "relative", temp.0.to_str().expect("temp")] {
        let result = linux_status_file(&temp.0, Some(Path::new(base)));
        cases.add(
            "linux_status_file",
            vec![Value::string(base)],
            Ok(Value::string(result.to_str().expect("path"))),
        );
    }
    for stamp in [
        "",
        "bad",
        "2024-01-01",
        "2024-02-29T03:04:05",
        "1970-01-01T00:00:00Z",
        "1999-12-31T23:59:59.999999-03:30",
        "2024-W15-5T03:04:05+03",
        "20240101T135959+0000",
        "0000-01-01",
        "20241301",
        "2024-02-30T00:00:00Z",
        "2024-01-01T25:00:00Z",
        "2024-01-01T00:60:00Z",
        "2024-01-01T00:00:60Z",
        "2024-01-01T00:00:00+24:00",
        "2024-01-01T00:00:00-25:03:04.1234",
        "2024-01-01T00:00:00+00:00:00.4",
    ] {
        cases.add(
            "_parse_iso",
            vec![Value::string(stamp)],
            parse_iso(stamp).map(Float),
        );
    }
    let Value::String(stamp) = &mut parse(r#""2024-01-01\ud80025:00:00Z""#) else {
        unreachable!()
    };
    let stamp = std::mem::take(stamp);
    cases.add(
        "_parse_iso",
        vec![Value::string(&stamp)],
        parse_iso(&stamp).map(Float),
    );
    cases.inventory(Some(r#"{"data":[{"id":"\ud800"}]}"#), None, 0.);
    cases.inventory(None, Some(r#"{"data":[{"id":"\udfff"},{"id":"ok"}]}"#), 0.);
    for now in [-1e20, 1e20] {
        cases.add("_iso", vec![Float(now)], iso(now).map(Value::string));
    }
    let mut files = vec![
        (None, 0.0),
        (Some("{}".into()), 30.),
        (Some("{}".into()), 30.001),
        (Some("{}".into()), -10.),
        (Some(" ".repeat(MAX_STATUS_BYTES - 2) + "{}"), 0.),
        (Some(" ".repeat(MAX_STATUS_BYTES - 1) + "{}"), 0.),
        (Some(r#"{"k":1,"k":2}"#.into()), 0.),
        (Some("NaN".into()), 0.),
    ];
    for _ in 0..count {
        let now = (rng.next_u64() as i32) as f64 / 16.;
        cases.add("_iso", vec![Float(now)], iso(now).map(Value::string));
        let stamp = iso(now).expect("finite timestamp");
        cases.add(
            "_parse_iso",
            vec![Value::string(&stamp)],
            parse_iso(&stamp).map(Float),
        );
        let kind = *rng.choice(&HOST_KINDS);
        let name = *rng.choice(&[
            "Fixture.invalid",
            "MiXeD",
            "",
            "LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG-LONG",
        ]);
        cases.add(
            "minimal_status",
            vec![Value::string(kind), Value::string(name), Float(now)],
            minimal_status(kind, name, now),
        );
        let raw = soup(&mut rng, 18);
        files.push((
            Some(json::dumps(&Value::string(raw), json::DUMPS_COMPACT)),
            (rng.below(120) as f64) - 60.,
        ));
    }
    for (i, (contents, age)) in files.into_iter().enumerate() {
        let name = format!("status-{i}.json");
        let path = temp.0.join(&name);
        if let Some(text) = contents {
            let mut file = File::create(&path).expect("fixture");
            file.write_all(text.as_bytes()).expect("write");
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                .expect("mtime");
        }
        let now = 1_700_000_000. + age;
        let args = vec![Value::string(&name), Float(now)];
        cases.add("file_status", args.clone(), file_status(&path, 30., now));
        cases.add("linux_status", args, linux_status(&path, FIXTURE, now));
    }
    cases.check(&temp.0);
}

#[test]
// peer_link.py: def linux_status_file()
fn linux_state_without_home() {
    let temp = Temp::new();
    let mut cases = Cases::default();
    for base in ["", "relative", temp.0.to_str().expect("temp")] {
        let result = storage::linux_state_dir(Some(base.into()), || None);
        cases.add(
            "linux_no_home",
            vec![Value::string(base)],
            result.map(|dir| {
                Array(vec![
                    Value::string(dir.join("linux-status.json").to_str().expect("path")),
                    Value::string(dir.join("peer-link").to_str().expect("path")),
                ])
            }),
        );
    }
    cases.check(&temp.0);
}

#[test]
// peer_link.py: def lmstudio_status(base, host)
fn injected_inventory() {
    let temp = Temp::new();
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let long = format!(
        r#"{{"data":[{{"id":"/Users/example/{}m.gguf"}}]}}"#,
        "parent/".repeat(40)
    );
    cases.inventory(Some(&long), None, 100.);
    cases.inventory(None, Some(&long), 100.);
    let first = r#"{"data":[{"id":"m","state":"not-loaded"},{"id":"skip","type":"embedding"},{"id":"v","state":"loaded","type":"vlm"}]}"#;
    let second = r#"{"data":[{},{"id":"a","status":{"value":"unloaded"}},{"id":"b"},{"id":"c","status":{}},{"id":"d","status":null},{"id":"e","status":"loaded"},{"id":"f","status":{"value":[]}}]}"#;
    let large = " ".repeat(MAX_STATUS_BYTES + 1);
    for (primary, next) in [
        (Some(first), None),
        (None, Some(second)),
        (None, None),
        (Some("{}"), Some(second)),
        (Some(r#"{"data":[],"error":false}"#), Some(second)),
        (Some(r#"{"data":[{"id":" "}]}"#), Some(second)),
        (Some(r#"{"data":[{"id":"m","state":[]}]}"#), None),
        (Some("NaN"), Some(second)),
        (Some("{"), Some(second)),
        (None, Some("[]")),
        (Some(large.as_str()), Some(second)),
        (None, Some(large.as_str())),
    ] {
        cases.inventory(primary, next, 0.);
    }
    for code in [
        "BLOCKINGIOERROR",
        "BROKENPIPEERROR",
        "CHILDPROCESSERROR",
        "CONNECTIONERROR",
        "CONNECTIONABORTEDERROR",
        "CONNECTIONREFUSEDERROR",
        "CONNECTIONRESETERROR",
        "FILEEXISTSERROR",
        "FILENOTFOUNDERROR",
        "INTERRUPTEDERROR",
        "ISADIRECTORYERROR",
        "NOTADIRECTORYERROR",
        "PERMISSIONERROR",
        "PROCESSLOOKUPERROR",
        "TIMEOUTERROR",
        "LOOSESECRET",
        "GAIERROR",
        "HERROR",
        "REMOTEDISCONNECTED",
        "UNSUPPORTEDOPERATION",
        "BADGZIPFILE",
    ] {
        let error = Error::new(code, "offline");
        cases.inventory_with_error(None, Some(second), 0., error.clone());
        cases.inventory_with_error(None, None, 0., error);
    }
    let custom = Error::os_error("INVENTORYOFFLINE", "offline");
    cases.inventory_with_error(None, Some(second), 0., custom.clone());
    cases.inventory_with_error(None, None, 0., custom);
    for code in ["RUNTIMEERROR", "VALUEERROR"] {
        cases.inventory_with_error(None, Some(second), 0., Error::new(code, "offline"));
    }
    for _ in 0..count {
        let id = if rng.below(3) == 0 {
            soup(&mut rng, 10)
        } else {
            "a".repeat(rng.below(280))
        };
        let state = scalar(&mut rng);
        let model = Value::object(vec![
            ("id", Value::string(id)),
            ("state", state.clone()),
            ("status", Value::object(vec![("value", state)])),
        ]);
        let data = Value::object(vec![("data", Array(vec![model]))]);
        let raw = json::dumps(&data, json::DUMPS_COMPACT);
        let now = (rng.next_u64() as i32) as f64 / 128.;
        if rng.below(2) == 0 {
            cases.inventory(Some(&raw), Some(second), now)
        } else {
            cases.inventory(None, Some(&raw), now)
        }
    }
    cases.check(&temp.0);
}

#[test]
fn monitor_projects_inventory_completeness() {
    let mut doc = parse(r#"{"observedAt":"now","models":[]}"#);
    for flag in [Bool(false), Bool(true)] {
        doc.set("modelsComplete", flag.clone());
        assert_eq!(
            project_status(&doc).unwrap().get("modelsComplete"),
            Some(&flag)
        );
    }
}

#[test]
fn reading_complete_inventory() {
    let doc = lmstudio_status(
        "mac",
        FIXTURE,
        || 100.,
        |_| Ok(br#"{"data":[{"id":"m","type":"llm","state":"loaded"}]}"#.to_vec()),
    )
    .unwrap();
    assert_eq!(doc.get("modelsTotal"), Some(&Value::integer(1)));
    assert_eq!(doc.get("loadedListComplete"), Some(&Bool(true)));
}

#[test]
fn reading_embeddings_do_not_consume_slots() {
    let body = format!(
        r#"{{"data":[{}{{"id":"m","type":"llm","state":"loaded"}}]}}"#,
        r#"{"id":"e","type":"embeddings"},"#.repeat(MAX_MODELS)
    );
    let doc = lmstudio_status("mac", FIXTURE, || 100., |_| Ok(body.as_bytes().to_vec())).unwrap();
    assert!(matches!(doc.get("models"), Some(Array(rows)) if rows.len() == 1));
}

#[test]
fn published_model_names() {
    let mut cases = Cases::default();
    for (first, second, names) in [
        ("/Users/example/models/m.gguf", "other", vec!["m", "other"]),
        (
            r"C:\Users\example\models\m.gguf",
            "other",
            vec!["m", "other"],
        ),
        ("llama", "llama.gguf", vec!["llama", "llama.gguf"]),
        ("foo%bar", "~foo", vec!["foo%bar", "~foo"]),
        ("org/model:tag", "other", vec!["org/model:tag", "other"]),
        ("qwen/q3", "qwen/q3", vec!["qwen/q3", "qwen/q3"]),
        ("unknown", "unknown", vec!["unknown", "unknown"]),
        ("/tmp/other.gguf", "/var/other.gguf", vec!["other", "other"]),
        ("/home/example", "other", vec!["other"]),
        ("/home/example", "/Users/example", vec![]),
    ] {
        let mut doc = parse(
            r#"{"observedAt":"now","modelsTotal":2,"modelsComplete":true,"loadedListComplete":true}"#,
        );
        let mut fast = parse(r#"{"lane":"fast","loadedState":"loaded"}"#);
        let mut deep = parse(r#"{"lane":"deep","loadedState":"inactive"}"#);
        fast.set("id", Value::string(first));
        deep.set("id", Value::string(second));
        doc.set("models", Array(vec![fast, deep]));
        let result = project_status(&doc);
        let out = result.as_ref().unwrap();
        let Some(Array(rows)) = out.get("models") else {
            panic!()
        };
        assert_eq!(rows.len(), names.len());
        let complete = rows.len() == 2 && (first == second || names[0] != names[1]);
        for (row, name) in rows.iter().zip(names) {
            assert_eq!(row.get("id"), Some(&Value::string(name)));
        }
        assert_eq!(out.get("modelsTotal"), Some(&Value::integer(2)));
        for key in ["modelsComplete", "loadedListComplete"] {
            assert_eq!(out.get(key), Some(&Bool(complete)));
        }
        cases.add("project_status", vec![doc], result);
    }
    cases.check(&Temp::new().0);
}
