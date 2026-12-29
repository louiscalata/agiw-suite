pub mod cli_support;

use agiw_orchestrator_mcp::contract::{self, ContractError};
use agiw_orchestrator_mcp::json::{self, Value};
use cli_support::{
    fuzz,
    fuzz_support::{soup, XorShift64Star},
    Oracle,
};
use Value::{Array, Bool, Float, Null};

const NOW: f64 = 1_700_000_000.0;

#[test]
fn omitted_models_keep_status_without_counts() {
    let doc = json::loads_with_message(
        r#"{
        "schemaVersion":1,"kind":"agiw-peer","host":"pc","platform":"windows",
        "health":"ok","observedAt":"2023-11-14T22:13:20Z","loadedListComplete":true,
        "modelsTotal":1,"models":[{"id":"/home/example","loadedState":"loaded"}]
    }"#,
    )
    .unwrap();
    let mut projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
    assert_eq!(projected.get("models"), Some(&Array(vec![])));
    for status in [&doc, &projected] {
        let row = contract::row(
            "pc",
            &Null,
            &Value::string("windows"),
            Some(status),
            &Float(NOW),
            "authenticated",
            None,
        )
        .unwrap();
        assert_eq!(row.get("state"), Some(&Value::string("up")));
        assert_eq!(row.get("loadedCount"), Some(&Null));
        assert_eq!(row.get("busyCount"), Some(&Null));
    }
    projected.set("modelsTotal", Value::integer(0));
    let feed =
        agiw_orchestrator_mcp::peer_feed::summary(&projected, "lan", NOW, "windows").unwrap();
    assert_eq!(feed.get("modelsComplete"), Some(&Bool(false)));
}

#[test]
fn an_incomplete_loaded_list_is_not_a_complete_inventory() {
    let doc = json::loads_with_message(
        r#"{
        "schemaVersion":1,"kind":"agiw-peer","host":"pc","platform":"windows",
        "health":"ok","observedAt":"2023-11-14T22:13:20Z","loadedListComplete":false,
        "modelsTotal":1,"models":[{"id":"m","loadedState":"loaded"}]
    }"#,
    )
    .unwrap();
    let feed = agiw_orchestrator_mcp::peer_feed::summary(&doc, "lan", NOW, "windows").unwrap();
    assert_eq!(feed.get("modelsComplete"), Some(&Bool(false)));
}

// agiw/contract.py: def _report(document)
fn document(i: usize, rng: &mut XorShift64Star) -> Value {
    let producers = [
        "agiw-linux-observer",
        "agiw-win-observer 0.4",
        "agiw-peer-link",
        "agiw-linux-observer 2",
        "agiw-win-observer",
    ];
    let words = ["ok", "degraded", "down", "unknown", "up", "other"];
    let producer = if i < producers.len() * words.len() {
        producers[i / words.len()]
    } else {
        *rng.choice(&producers)
    };
    let health = if i < producers.len() * words.len() {
        words[i % words.len()]
    } else {
        *rng.choice(&words)
    };
    let hosts = [
        Value::string("demo.test"),
        Value::string("1._-"),
        Value::string("mac"),
        Value::string("a".repeat(64)),
        Value::string("a".repeat(63)),
        Null,
        Value::string(soup(rng, 5)),
    ];
    let stamp = *rng.choice(&[
        "2023-11-14T22:13:20Z",
        "2023-11-14T22:13:16Z",
        "2023-11-14T22:12:49+00:00",
        "2023-11-14T22:13:23.001Z",
        "invalid",
    ]);
    let model = Value::object(vec![
        ("id", Value::string("fixture")),
        (
            "activity",
            Value::string(rng.choice(&["busy", "generating", "idle", "unknown"])),
        ),
        (
            "loadedState",
            Value::string(rng.choice(&["loaded", "inactive", "unknown"])),
        ),
        ("slotsBusy", Value::integer(-1)),
        ("slotsTotal", Value::integer(3)),
        ("extra", Bool(true)),
        ("lane", Value::string(soup(rng, 6))),
        (
            "servedModel",
            Value::string(match i {
                0 => "/Users/demo/models/foo.gguf".to_owned(),
                3 => "C:%5CUsers%5Cdemo%5Cbar.bin".to_owned(),
                4 => "λ".repeat(130),
                _ => "λ".repeat(66),
            }),
        ),
    ]);
    let mut doc = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("agiw-peer")),
        (
            "platform",
            Value::string(rng.choice(&["mac", "linux", "windows", "macos", "other"])),
        ),
        ("host", rng.choice(&hosts).clone()),
        ("producer", Value::string(producer)),
        ("health", Value::string(health)),
        ("observedAt", Value::string(stamp)),
        ("models", Array(vec![model.clone()])),
        ("loadedListComplete", Bool(true)),
        ("modelsTotal", Value::integer(1)),
        (
            "handsOff",
            rng.choice(&[
                Null,
                Bool(true),
                Value::object(vec![("active", Bool(false))]),
            ])
            .clone(),
        ),
        (
            "memory",
            Value::object(vec![
                ("level", Value::string("normal")),
                ("availablePercent", Float(0.5)),
                ("noise", Bool(true)),
            ]),
        ),
        (
            "gpus",
            Array(vec![
                Null,
                Value::object(vec![
                    ("name", Value::string("device")),
                    ("temperatureC", Float(-1.0)),
                ]),
            ]),
        ),
        (
            "components",
            Array(vec![
                Value::object(vec![
                    ("id", Value::string("nisi")),
                    ("state", Value::string("ready")),
                    ("detail", Value::string("omitted")),
                ]),
                Value::object(vec![
                    ("id", Value::string("jev")),
                    ("state", Value::string("unavailable")),
                    ("detail", Value::string("No Jev opt-in on this Mac")),
                    ("lastJudgedAgeSeconds", Value::integer(1)),
                ]),
                Value::object(vec![("id", Value::string("jev"))]),
                Value::object(vec![("id", Value::string("other"))]),
            ]),
        ),
    ]);
    if i >= producers.len() * words.len() {
        match rng.below(22) {
            0 => doc.set("models", Array(vec![model; 33])),
            1 => doc.set("models", Array(vec![model; 32])),
            2 => doc.set("models", Array(vec![Null])),
            3 => doc.set("models", Null),
            4 => doc.set("loadedListComplete", Value::integer(1)),
            5 => doc.set("modelsTotal", Bool(true)),
            6 => doc.set("modelsTotal", Value::Integer("9".repeat(400))),
            7 => doc.set("kind", Null),
            8 => doc.set("error", Null),
            9 => doc.set("producer", Null),
            10 => doc.set("health", Array(vec![])),
            11 => doc.set("schemaVersion", Float(1.0)),
            12 => doc.set("schemaVersion", Bool(true)),
            13 => doc.set("observedAt", Null),
            14 => doc.set("models", Array(vec![])),
            _ => (),
        }
    }
    doc
}

// agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
fn snapshot(i: usize, rng: &mut XorShift64Star, doc: &Value) -> (Value, Value) {
    let now = Float(NOW);
    let mut peer = Value::object(vec![
        ("paired", Bool(true)),
        ("name", Value::string("fixture")),
        ("node", Value::string("node")),
        ("host", Value::string("windows")),
        ("status", doc.clone()),
        ("state", Value::string("connected")),
    ]);
    if i >= 30 {
        peer.set(
            "state",
            Value::string(rng.choice(&[
                "connected",
                "connected",
                "offline",
                "stale",
                "connecting",
            ])),
        );
        if rng.below(3) == 0 {
            peer.set("lastHello", Null)
        }
        if rng.below(5) == 0 {
            peer.set("paired", Bool(false))
        }
        if rng.below(4) == 0 {
            peer.set("node", Null)
        }
    }
    let mut source = Value::object(vec![
        ("selfStatus", doc.clone()),
        ("peers", Array(vec![peer.clone(), peer])),
    ]);
    match i {
        0..=29 => (),
        30 => return (Null, now),
        31 => return (Value::object(vec![("peers", Null)]), now),
        32 => return (Value::object(vec![("peers", Array(vec![Bool(true)]))]), now),
        33 => return (Value::object(vec![("self", Value::string("bad"))]), now),
        34 => return (Null, Value::integer(253_402_300_800)),
        35 => return (Null, Value::string("bad")),
        36 => return (Null, Value::Integer("9".repeat(100))),
        37 => return (Null, Value::integer(i64::MAX.into())),
        _ => match rng.below(10) {
            0 => return (Null, now),
            1 => return (source, Float(-1.000_001)),
            2 => source.set(
                "selfStatus",
                Value::object(vec![("error", Null), ("code", Value::string("timeout"))]),
            ),
            3 => source.set("self", Value::object(vec![("node", Value::string("node"))])),
            4 => source.set("protocol", Value::string("fixture")),
            _ => return (source, Float(NOW + rng.below(5000) as f64 / 1000.0)),
        },
    }
    (source, now)
}

#[test]
// agiw/contract.py: def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None)
fn envelope_and_rows() {
    let mut oracle = Oracle::new(include_str!("contract.pyfragment"));
    let (mut rng, count) = fuzz(1704, 192);
    let original = (0..count + 38).map(Some).chain([None]).map(|i| (i, None));
    let extra = (0..count + 2).map(|i| (Some(0), Some(i)));
    for (i, surrogate_case) in original.chain(extra) {
        let mut doc = document(i.unwrap_or(0), &mut rng);
        if i == Some(1) || i == Some(2) {
            let mut rows = vec![Value::object(vec![
                ("id", Value::string("/tmp/model.gguf")),
                ("loadedState", Value::string("loaded")),
            ])];
            if i == Some(2) {
                rows.push(Value::object(vec![
                    ("id", Value::string("model")),
                    ("loadedState", Value::string("inactive")),
                ]));
            }
            doc.set("modelsTotal", Value::integer(rows.len() as i128));
            doc.set("models", Array(rows));
        }
        if i.is_none() {
            let lone = json::loads_with_message(r#""\udfff""#).unwrap();
            doc.set(
                "models",
                json::loads_with_message(&format!(
                    r#"[{{"id":"{}\ud800x","loadedState":"loaded","lane":"\ud800"}}]"#,
                    "x".repeat(255)
                ))
                .unwrap(),
            );
            doc.set(
                "gpus",
                Array(vec![Value::object(vec![("name", lone.clone())])]),
            );
            doc.set("memory", Value::object(vec![("level", lone)]));
        }
        let i = i.unwrap_or(0);
        let (mut snapshot, now) = snapshot(i, &mut rng, &doc);
        if let Some(index) = surrogate_case {
            let mut suffix = json::PyStr::new();
            suffix.push_codepoint(match index {
                0 => 0xd800,
                1 => 0xdfff,
                _ => 0xd800 + rng.below(2048) as u32,
            });
            doc.set("host", Value::string(json::PyStr::from("bad") + &suffix));
            doc.set(
                "producer",
                Value::string(json::PyStr::from("agiw-win-observer ") + &suffix),
            );
            snapshot.set("selfStatus", doc.clone());
            snapshot.set(
                "self",
                Value::object(vec![
                    ("node", Value::string(json::PyStr::from("n") + &suffix)),
                    ("host", Value::string("mac")),
                ]),
            );
            let mut peer = json::loads_with_message(
                r#"{"node":"n\ud801","name":"\udfff","paired":true,"state":"connected"}"#,
            )
            .unwrap();
            peer.set("name", Value::string(&suffix));
            peer.set("status", doc.clone());
            snapshot.set("peers", Array(vec![peer.clone(), peer]));
        }
        let full = i < 38 || rng.below(2) == 0;
        let local = Value::object(vec![
            ("host", Value::string("mac")),
            ("name", Value::string("here")),
        ]);
        let protocol = contract::PROTOCOL;
        let error = *rng.choice(&[None, Some("read_error"), Some("timeout")]);
        let request = Array(vec![
            snapshot.clone(),
            now.clone(),
            Bool(full),
            local.clone(),
            Value::string(protocol),
            error.map_or(Null, Value::string),
            doc.clone(),
        ]);
        let expected = oracle.ask(&request);
        let host = doc.get("host").expect("host");
        let producer = doc.get("producer").expect("producer");
        let accepted = contract::accepted(&doc);
        let (report, reason) = contract::report(&doc);
        let result = contract::status_document_checked(
            Some(&snapshot),
            &now,
            full,
            Some(&local),
            protocol,
            error,
        );
        let actual = Array(vec![
            Value::string(contract::text(host, "other")),
            Value::string(contract::host(host, "other")),
            Value::string(contract::producer_table(producer)),
            contract::platform(&doc).clone(),
            accepted.cloned().unwrap_or(Null),
            Array(vec![report, reason]),
            contract::row(
                "other",
                host,
                contract::platform(&doc),
                accepted,
                &Float(NOW),
                "authenticated",
                Some("timeout"),
            )
            .expect("row"),
            result.unwrap_or_else(|ContractError { code, message }| {
                Array(vec![Value::string(code), Value::string(message)])
            }),
        ]);
        assert_eq!(actual, expected, "case {i}");
    }
    oracle.finish();
}

#[test]
fn report_projects_served_paths() {
    let doc = json::loads_with_message(
        r#"{"models":[{"id":"a","servedModel":"/Users/demo/models/foo.gguf"},
        {"id":"b","servedModel":"C:%5CUsers%5Cdemo%5Cbar.bin"},
        {"id":"c","servedModel":"/home/demo"},{"id":"d","servedModel":"pub/model"}]}"#,
    )
    .unwrap();
    let expected = json::loads_with_message(
        r#"[{"id":"a","servedModel":"foo"},{"id":"b","servedModel":"bar"},
        {"id":"c","servedModel":null},{"id":"d","servedModel":"pub/model"}]"#,
    )
    .unwrap();
    assert_eq!(contract::report(&doc).0.get("models"), Some(&expected));
}

#[test]
fn published_names_remain_complete() {
    let doc = json::loads_with_message(
        r#"{"observedAt":"now","loadedListComplete":true,"modelsTotal":4,
        "models":[{"id":"llama","loadedState":"loaded"},{"id":"llama.gguf","loadedState":"loaded"},
        {"id":"foo%bar","loadedState":"loaded"},{"id":"~foo","loadedState":"loaded"}]}"#,
    )
    .unwrap();
    let projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
    for status in [&doc, &projected] {
        let report = contract::report(status).0;
        assert_eq!(report.get("modelsComplete"), Some(&Bool(true)));
        assert_eq!(report.get("models"), doc.get("models"));
    }
}

#[test]
fn colliding_public_names() {
    let doc = json::loads_with_message(
        r#"{"observedAt":"now","loadedListComplete":true,"modelsTotal":2,
        "models":[{"id":"/a/foo.gguf","loadedState":"loaded"},{"id":"/b/foo.gguf","loadedState":"loaded"}]}"#,
    ).unwrap();
    let projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
    for status in [&doc, &projected] {
        assert_eq!(
            contract::report(status).0.get("models"),
            projected.get("models")
        );
        assert_eq!(
            contract::report(status).0.get("modelsComplete"),
            Some(&Bool(false))
        );
    }
}
