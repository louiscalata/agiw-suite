use super::*;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

const STAMP: &str = "1970-01-01T00:00:00.000Z";
const FIRST: &str = "00000000-0000-4000-8000-000000000001";
const SECOND: &str = "00000000-0000-4000-b000-000000000002";

#[derive(Default)]
struct Fixtures {
    inputs: Vec<Value>,
    answers: Vec<Value>,
}

impl Fixtures {
    // peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
    fn add(&mut self, kind: &str, args: Vec<Value>, result: FeedResult<Value>) {
        self.inputs
            .push(Array(vec![Value::string(kind), Array(args)]));
        self.answers.push(outcome(result));
    }

    // peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
    fn compare(self) {
        let home = temp();
        let expected = oracle(
            include_str!("summary.pyfragment"),
            home.path(),
            &self.inputs,
        );
        for (index, (actual, wanted)) in self.answers.iter().zip(expected).enumerate() {
            assert_eq!(
                json::dumps(actual, json::DUMPS_COMPACT),
                json::dumps(&wanted, json::DUMPS_COMPACT),
                "case {index}: {:?}",
                self.inputs[index]
            );
        }
    }
}

// peer_feed.py: def _number(value, low, high)
fn sample(rng: &mut XorShift64Star) -> Value {
    match rng.below(10) {
        0 => Float(f64::from_bits(rng.next_u64())),
        1 => Value::Integer("9".repeat(*rng.choice(&[308, 309, 400]))),
        2 => Bool(rng.below(2) == 1),
        3 => Null,
        4 => Array(Vec::new()),
        5 => Float(*rng.choice(&[f64::NEG_INFINITY, f64::INFINITY, f64::NAN])),
        6 => Value::string(soup(rng, 8)),
        7 => Float(*rng.choice(&[0.05, 0.25, 100.0, -0.0, 12.95, 2.55])),
        _ => Value::integer(*rng.choice(&[-1, 0, 1, 100, 256, 257, 100_001])),
    }
}

#[test]
// peer_feed.py: def _text(value, limit)
fn scalars_and_attribution() {
    let mut fixtures = Fixtures::default();
    let mut random = rng();
    let mut values = vec![
        Null,
        Bool(true),
        Bool(false),
        Value::integer(0),
        Value::integer(100),
        Float(-0.0),
        Float(f64::INFINITY),
        Float(f64::NEG_INFINITY),
        Float(f64::NAN),
        Value::Integer("9".repeat(400)),
        Value::string(""),
        Value::string("windows"),
        Value::string("mac"),
        Value::string("macos"),
        Value::string("linux"),
        Value::string("Linux"),
        Value::string("abc\n"),
        Value::string("abc\u{a0}"),
        Value::string("🍎🦀測試"),
        Value::string("abc\u{200b}"),
    ];
    values.extend((0..cases()).map(|_| sample(&mut random)));
    assert_eq!(values.len(), 20 + cases());
    for value in values {
        fixtures.add(
            "_number",
            vec![value.clone(), Value::integer(0), Value::integer(100)],
            number(&value, 0.0, 100.0).map(|v| v.map_or(Null, Float)),
        );
        fixtures.add(
            "_text",
            vec![value.clone(), Value::integer(3)],
            Ok(text(&value, 3).map_or(Null, Value::string)),
        );
        fixtures.add(
            "normalize_platform",
            vec![value.clone()],
            Ok(normalize_platform(&value).map_or(Null, Value::string)),
        );
        let reason = *random.choice(&REASON_CODES);
        let age = (random.below(2) == 0).then(|| random.below(80) as f64);
        fixtures.add(
            "_feed_failure",
            vec![
                Value::string("linux"),
                Value::string("sample"),
                Value::string(reason),
                age.map_or(Null, Float),
            ],
            Ok(feed_failure("linux", "sample", reason, age)),
        );
    }
    fixtures.compare();
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn report(platform: &str, host: &str) -> Value {
    let model = Value::object(vec![
        ("id", Value::string("model")),
        ("loadedState", Value::string("loaded")),
        ("lane", Value::string("ordinary")),
        ("slotsBusy", Value::integer(0)),
        ("slotsTotal", Value::integer(256)),
        ("servedModel", Value::string("served")),
        ("activity", Value::string("idle")),
        ("liveTokensPerSecond", Float(12.95)),
        ("extra", Value::string("drop")),
    ]);
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("kind", Value::string("agiw-peer")),
        ("platform", Value::string(platform)),
        ("host", Value::string(host)),
        ("observedAt", Value::string(STAMP)),
        ("models", Array(vec![model])),
        ("modelsTotal", Value::integer(1)),
        ("health", Value::string("ok")),
        (
            "memory",
            Value::object(vec![
                ("level", Value::string("tight")),
                ("availablePercent", Value::integer(35)),
            ]),
        ),
        (
            "gpus",
            Array(vec![
                Value::object(vec![
                    ("name", Value::string("gpu")),
                    ("utilizationPercent", Value::integer(100)),
                    ("memoryUsedMiB", Value::integer(0)),
                    ("memoryTotalMiB", Value::integer(1 << 22)),
                    ("temperatureC", Float(150.0)),
                ]),
                Null,
                Value::object(vec![]),
                Value::integer(3),
                Value::object(vec![("name", Value::string("extra"))]),
            ]),
        ),
        ("handsOff", Value::object(vec![("active", Bool(false))])),
    ])
}

// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn change(doc: &Value, key: &str, value: Value) -> Value {
    let mut copy = doc.clone();
    copy.set(key, value);
    copy
}

// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
fn check_report(
    fixtures: &mut Fixtures,
    doc: Value,
    via: &str,
    now: f64,
    platform: Option<&str>,
    host: Option<&str>,
) {
    let expected = platform.unwrap_or("windows");
    fixtures.add(
        "_summary",
        vec![
            doc.clone(),
            Value::string(via),
            Float(now),
            Value::string(expected),
        ],
        summary(&doc, via, now, expected),
    );
    fixtures.add(
        "validate_status",
        vec![doc.clone(), Value::string(expected), Float(now)],
        validate_status(&doc, expected, now).map(|()| Null),
    );
    fixtures.add(
        "summarize_document",
        vec![
            doc.clone(),
            Value::string(via),
            Float(now),
            platform.map_or(Null, Value::string),
            host.map_or(Null, Value::string),
        ],
        Ok(summarize_document(&doc, via, now, platform, host)),
    );
}

#[test]
// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn documents_and_partial_inventories() {
    let mut fixtures = Fixtures::default();
    let mut random = rng();
    let base = report("windows", "sample");
    for now in [
        -60.1,
        -60.0,
        -2.001,
        -2.0,
        -0.1,
        0.0,
        0.05,
        30.0,
        30.001,
        60.0,
        60.001,
        f64::INFINITY,
        f64::NAN,
    ] {
        check_report(&mut fixtures, base.clone(), "lan", now, None, None);
    }
    for platform in ["macos", "mac", "linux", "windows", "other"] {
        for via in ["ssh", "lan", "share", "untrusted"] {
            check_report(
                &mut fixtures,
                report(platform, "sample"),
                via,
                1.5,
                Some(platform),
                Some("sample"),
            );
        }
        let legacy = change(&report(platform, platform), "kind", Null);
        check_report(&mut fixtures, legacy, "share", 0.0, None, None);
    }
    let model = |id: &str| {
        Value::object(vec![
            ("id", Value::string(id)),
            ("loadedState", Value::string("inactive")),
        ])
    };
    let mut many = (0..=MAX_MODELS)
        .map(|i| model(&format!("m{i}")))
        .collect::<Vec<_>>();
    let prefix = "🍎".repeat(256);
    let invalid = Array(vec![
        Null,
        Value::integer(1),
        model(&prefix),
        model(&(prefix.clone() + "x")),
        model("\u{1c}"),
        model("valid"),
    ]);
    let overflowing = change(&model("x"), "slotsTotal", Value::Integer("9".repeat(400)));
    for (key, value) in [
        ("models", Array(many.clone())),
        ("models", {
            many.pop();
            Array(many)
        }),
        ("models", invalid),
        ("models", Array(vec![overflowing])),
        ("models", Null),
        ("modelsComplete", Bool(false)),
        ("modelsTotal", Bool(true)),
        ("modelsTotal", Float(1.0)),
        ("schemaVersion", Float(1.0)),
        ("schemaVersion", Bool(true)),
        ("host", Value::string("-bad")),
        ("host", Value::string("x".repeat(64))),
        ("observedAt", Value::string("1970-01-01T00:00:00")),
        ("observedAt", Value::string("19700101T010000+0100")),
        ("observedAt", Value::string("1970-01-01 00:00:00.125+00:00")),
        ("observedAt", Value::string("bad")),
        ("observedAt", Null),
        ("health", Value::string("unknown")),
        ("handsOff", Bool(true)),
        (
            "handsOff",
            Value::object(vec![("active", Value::integer(1))]),
        ),
    ] {
        check_report(
            &mut fixtures,
            change(&base, key, value),
            "lan",
            1.0,
            None,
            None,
        );
    }
    for (platform, host) in [
        (Some("linux"), None),
        (Some("bad"), None),
        (None, Some("elsewhere")),
        (None, Some("")),
    ] {
        check_report(&mut fixtures, base.clone(), "share", 1.0, platform, host);
    }
    for doc in [
        Null,
        Value::string("[]"),
        Value::string(json::dumps(&base, json::DUMPS_COMPACT)),
        Value::string(r#"{"bad":0,"bad":1}"#),
    ] {
        check_report(&mut fixtures, doc, "share", 1.0, None, None);
    }
    assert_eq!(fixtures.inputs.len(), 3 * 66);
    for _ in 0..cases() {
        let key = *random.choice(&[
            "id",
            "loadedState",
            "activity",
            "lane",
            "slotsBusy",
            "slotsTotal",
            "servedModel",
            "liveTokensPerSecond",
        ]);
        let mut row = model("sample");
        row.set(key, sample(&mut random));
        let mut doc = change(&base, "models", Array(vec![row]));
        let key = *random.choice(&[
            "name",
            "temperatureC",
            "memoryTotalMiB",
            "utilizationPercent",
            "memoryUsedMiB",
        ]);
        doc.set(
            "gpus",
            Array(vec![Value::object(vec![(key, sample(&mut random))])]),
        );
        let key = *random.choice(&[
            "health",
            "modelsTotal",
            "modelsComplete",
            "host",
            "handsOff",
            "extra",
        ]);
        doc.set(key, sample(&mut random));
        doc.set(
            "memory",
            Value::object(vec![
                ("level", Value::string(random.choice(&MEMORY_LEVELS))),
                ("availablePercent", sample(&mut random)),
            ]),
        );
        let now = random.below(400) as f64 / 10.0 - 4.0;
        check_report(
            &mut fixtures,
            doc,
            random.choice(&["share", "lan"]),
            now,
            None,
            None,
        );
    }
    fixtures.compare();
}

#[test]
fn published_lane_names() {
    let mut doc = report("windows", "sample");
    let rows = json::loads_with_message(
        r#"[{"id":"llama","loadedState":"loaded","lane":"fast"},
        {"id":"llama.gguf","loadedState":"loaded","lane":"deep"},
        {"id":"foo%bar","loadedState":"loaded"},{"id":"~foo","loadedState":"loaded"}]"#,
    )
    .unwrap();
    doc.set("modelsTotal", Value::integer(4));
    doc.set("models", rows.clone());
    let feed = summary(&doc, "share", 1.0, "windows").unwrap();
    assert_eq!(feed.get("models"), Some(&rows));
    assert_eq!(feed.get("modelsComplete"), Some(&Bool(true)));
}

#[test]
fn windows_slot_clock() {
    let mut fixtures = Fixtures::default();
    for at in [Float(0.), Null, Bool(false), Float(100.)] {
        let mut doc = report("windows", "sample");
        let Value::Array(models) = doc.get("models").unwrap() else {
            panic!()
        };
        let row = change(&models[0], "slotObservedUnix", at);
        doc.set("models", Array(vec![row]));
        let projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
        for now in [10., 15., 15.001] {
            check_report(&mut fixtures, doc.clone(), "share", now, None, None);
            check_report(&mut fixtures, projected.clone(), "lan", now, None, None);
        }
    }
    fixtures.compare();
}

#[test]
fn served_model_follows_lane() {
    let mut doc = report("windows", "sample");
    for (served, expected) in [("org/model", "org/model"), ("", ""), ("/a/foo.gguf", "foo")] {
        let mut row = json::loads_with_message(
            r#"{"id":"m","loadedState":"loaded","activity":"busy","lane":"fast"}"#,
        )
        .unwrap();
        row.set("servedModel", Value::string(served));
        row.set("slotsBusy", Value::integer(1));
        doc.set("models", Array(vec![row.clone()]));
        row.set("servedModel", Value::string(expected));
        let projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
        let feed = summary(&doc, "share", 1.0, "windows").unwrap();
        let wanted = json::dumps(&Array(vec![row]), json::DUMPS_COMPACT);
        for status in [projected, feed] {
            assert_eq!(
                json::dumps(status.get("models").unwrap(), json::DUMPS_COMPACT),
                wanted
            );
        }
    }
}

#[test]
fn legacy_paths_remain_incomplete_on_collision() {
    let mut doc = report("windows", "sample");
    let rows = json::loads_with_message(
        r#"[{"id":"/a/foo.gguf","loadedState":"loaded","lane":"fast","servedModel":"/a/foo.gguf"},
        {"id":"/b/foo.gguf","loadedState":"loaded","lane":"deep"}]"#,
    )
    .unwrap();
    doc.set("modelsTotal", Value::integer(2));
    doc.set("models", rows);
    let projected = agiw_orchestrator_mcp::peer_link::project_status(&doc).unwrap();
    for status in [&doc, &projected] {
        let feed = summary(status, "share", 1.0, "windows").unwrap();
        assert_eq!(feed.get("modelsComplete"), Some(&Bool(false)));
        let Some(Array(models)) = feed.get("models") else {
            panic!()
        };
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].get("id"), Some(&Value::string("foo")));
        assert_eq!(models[0].get("servedModel"), Some(&Value::string("foo")));
    }
}

#[test]
fn conflicting_public_states() {
    let mut fixtures = Fixtures::default();
    let mut doc = report("windows", "sample");
    doc.set("modelsTotal", Value::integer(2));
    let fast =
        json::loads_with_message(r#"{"id":"foo","loadedState":"inactive","lane":"fast"}"#).unwrap();
    let loaded = change(&fast, "loadedState", Value::string("loaded"));
    for (lane, separate) in [("fast", false), ("deep", true)] {
        let rows = Array(vec![
            fast.clone(),
            change(&loaded, "lane", Value::string(lane)),
        ]);
        doc.set("models", rows.clone());
        let feed = summary(&doc, "lan", 1.0, "windows").unwrap();
        assert_eq!(feed.get("modelsComplete"), Some(&Bool(separate)));
        let expected = if separate { rows } else { Array(vec![]) };
        assert_eq!(feed.get("models"), Some(&expected));
        check_report(&mut fixtures, doc.clone(), "lan", 1.0, None, None);
    }
    fixtures.compare();
}

#[test]
// peer_feed.py: def _summary(doc, via, now, platform="windows")
fn surrogate_model_ids() {
    let mut fixtures = Fixtures::default();
    let mut random = rng();
    let lone = surrogate(0xd800);
    let fixed = [
        PyStr::from("x".repeat(255)) + &lone,
        lone.repeat(129),
        lone.repeat(256),
        lone.repeat(257),
    ];
    for prefix in fixed.into_iter().chain(
        (0..cases())
            .map(|_| surrogate(0xd800 + random.below(2048)).repeat(125 + random.below(136))),
    ) {
        let mut doc = report("windows", "sample");
        let models = ["", "first", "second"].map(|suffix| {
            Value::object(vec![
                ("id", Value::String(prefix.clone() + suffix)),
                ("loadedState", Value::string("loaded")),
                ("lane", Value::string(suffix)),
                (
                    "activity",
                    Value::String(PyStr::from("x".repeat(64)) + &lone),
                ),
            ])
        });
        doc.set("models", Array(models.into()));
        doc.set("modelsTotal", Value::integer(3));
        check_report(&mut fixtures, doc, "lan", 1.0, None, None);
    }
    fixtures.compare();
}

#[test]
// peer_feed.py: def summarize_document(doc, via, now, *, platform=None, host=None)
fn strict_bytes() {
    let mut fixtures = Fixtures::default();
    let doc = json::dumps(&report("windows", "sample"), json::DUMPS_COMPACT);
    let mut padded = doc.as_bytes().to_vec();
    padded.resize(MAX_FILE, b' ');
    let mut inputs = vec![
        vec![255],
        Vec::new(),
        b"NaN".to_vec(),
        br#"{"x":1,"x":0}"#.to_vec(),
        br#""[]""#.to_vec(),
        doc.as_bytes().to_vec(),
        doc.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        [b"\xef\xbb\xbf".as_slice(), doc.as_bytes()].concat(),
        padded,
        vec![b'a'; MAX_FILE + 1],
    ];
    let mut random = rng();
    inputs.extend((0..cases()).map(|_| soup(&mut random, 5).into_bytes()));
    assert_eq!(inputs.len(), 10 + cases());
    for raw in inputs {
        let bytes = Array(
            raw.iter()
                .map(|byte| Value::integer((*byte).into()))
                .collect(),
        );
        fixtures.add(
            "bytes",
            vec![
                bytes,
                Value::string("share"),
                Float(0.0),
                Value::string("windows"),
                Value::string("sample"),
            ],
            Ok(summarize_bytes(
                &raw,
                "share",
                0.0,
                Some("windows"),
                Some("sample"),
            )),
        );
    }
    fixtures.compare();
}

// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
fn peer(node: &str, state: &str, platform: &str, host: &str) -> Value {
    Value::object(vec![
        ("paired", Bool(true)),
        ("node", Value::string(node)),
        ("host", Value::string(platform)),
        ("state", Value::string(state)),
        ("status", report(platform, host)),
    ])
}

#[test]
// peer_feed.py: def from_peer_link_hosts(now, state_dir=None, port=None)
fn paired_labels_and_identity_changes() {
    let mut fixtures = Fixtures::default();
    let home = temp();
    let mut random = rng();
    let mut listing = |scope: &str, status: u16, records: Value| {
        let response = paired_hosts(0.0, &home.path().join(scope), status, &records);
        fixtures.add(
            "from_peer_link_hosts",
            vec![
                Float(0.0),
                Value::string(scope),
                Value::integer(status.into()),
                records,
            ],
            response.map(Array),
        );
    };
    let peers = |rows| Value::object(vec![("peers", Array(rows))]);
    let first = peer(FIRST, "connected", "windows", "a");
    let second = peer(SECOND, "connected", "windows", "a");
    let offline = peer(FIRST, "offline", "windows", "b");
    listing("a", 403, Null);
    listing("a", 200, Null);
    listing("a", 200, Value::object(vec![("peers", Bool(true))]));
    listing("a", 200, peers(vec![first.clone(); MAX_PEERS + 1]));
    listing("a", 200, peers(vec![first.clone(), second.clone()]));
    listing("a", 200, peers(vec![second.clone(), first.clone()]));
    listing(
        "a",
        200,
        peers(vec![peer(FIRST, "connected", "linux", "a")]),
    );
    listing(
        "a",
        200,
        peers(vec![peer(FIRST, "connected", "windows", "b")]),
    );
    listing("a", 200, peers(vec![offline.clone()]));
    listing("a", 200, peers(vec![change(&offline, "lastHello", Null)]));
    listing(
        "a",
        200,
        peers(vec![change(&offline, "paired", Value::integer(1))]),
    );
    listing("a", 200, peers(vec![offline.clone()]));
    listing("a", 200, peers(vec![first.clone()]));
    listing("b", 200, peers(vec![offline.clone()]));
    listing(
        "b",
        200,
        peers(vec![
            peer(FIRST, "connecting", "windows", "a"),
            peer(SECOND, "connected", "macos", "other"),
        ]),
    );
    listing(
        "b",
        200,
        peers(vec![
            Null,
            change(&first, "node", Null),
            change(
                &first,
                "node",
                Value::string("00000000-0000-4000-7000-000000000001"),
            ),
            change(
                &first,
                "node",
                Value::string("00000000-0000-1000-8000-000000000001"),
            ),
            change(
                &first,
                "node",
                Value::string("00000000-0000-4000-8000-00000000000A"),
            ),
        ]),
    );
    for _ in 0..cases() {
        let rows = (0..random.below(6))
            .map(|_| {
                let mut row = peer(
                    random.choice(&[FIRST, SECOND, "invalid"]),
                    random.choice(&["connecting", "offline", "connected", "connected"]),
                    random.choice(&["windows", "linux", "mac", "macos", "ignored"]),
                    random.choice(&["a", "b", "c"]),
                );
                match random.below(8) {
                    0 => row.set("status", Null),
                    1 => row.set("status", Value::string("unexpected")),
                    2 => row.set("lastHello", Null),
                    3 => row.set("paired", Bool(false)),
                    _ => {}
                }
                row
            })
            .collect();
        listing(random.choice(&["a", "a", "b"]), 200, peers(rows));
    }
    assert_eq!(fixtures.inputs.len(), 16 + cases());
    fixtures.compare();
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn source_with(mut row: Value, key: &str, value: Value) -> Value {
    let mut source = row.get("source").unwrap().clone();
    source.set(key, value);
    row.set("source", source);
    row
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn observation(platform: &str, host: &str, via: &str) -> Value {
    summarize_document(&report(platform, host), via, 0.0, None, None)
}

#[test]
// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
fn diagnostic_slice_boundaries() {
    let mut fixtures = Fixtures::default();
    let target = feed_failure("windows", FIRST, "not_connected", None);
    let source = observation("windows", "sample", "share");
    for (count, extra) in [
        (0, None),
        (0, Some(Value::string(""))),
        (0, Some(Array(vec![Value::string("")]))),
        (MAX_FEED_DIAGNOSTICS - 1, Some(Value::string("x"))),
        (MAX_FEED_DIAGNOSTICS, Some(Value::string("x"))),
    ] {
        let mut target = source_with(
            target.clone(),
            "diagnostics",
            Array(vec![Value::object(vec![]); count]),
        );
        let mut source = source.clone();
        if let Some(value) = extra {
            source = source_with(source, "diagnostics", value);
        }
        let args = vec![target.clone(), source.clone()];
        let result = attach_diagnostic(&mut target, &source, &[]);
        fixtures.add("_attach_diagnostic", args, result.map(|()| target));
    }
    fixtures.compare();
}

// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
fn diagnostic_error(value: Value, error: FeedError) {
    let mut target = feed_failure("windows", FIRST, "not_connected", None);
    let source = source_with(
        observation("windows", "sample", "share"),
        "diagnostics",
        value,
    );
    let home = temp();
    let input = Array(vec![
        Value::string("_attach_diagnostic"),
        Array(vec![target.clone(), source.clone()]),
    ]);
    let expected = oracle(include_str!("summary.pyfragment"), home.path(), &[input]);
    assert!(
        expected == [outcome(Err(error.clone()))],
        "unexpected Python result"
    );
    assert_eq!(attach_diagnostic(&mut target, &source, &[]), Err(error));
}

#[test]
// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
fn non_sliceable_diagnostics() {
    diagnostic_error(
        Value::integer(7),
        FeedError::new("TypeError", "'int' object is not subscriptable"),
    );
}

#[test]
// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
fn nonempty_string_diagnostics() {
    diagnostic_error(
        Value::string("x"),
        FeedError::new(
            "ValueError",
            "dictionary update sequence element #0 has length 1; 2 is required",
        ),
    );
}

#[test]
// peer_feed.py: def _attach_diagnostic(target, observation, candidate_nodes=())
fn bounded_diagnostics() {
    let mut fixtures = Fixtures::default();
    let mut random = rng();
    let source = observation("windows", "sample", "share");
    let target = feed_failure("windows", FIRST, "not_connected", None);
    let mut limits = vec![
        (0, 0, 0),
        (0, 1, 2),
        (0, MAX_FEED_DIAGNOSTICS, 40),
        (MAX_FEED_DIAGNOSTICS, 0, 2),
        (MAX_FEED_DIAGNOSTICS - 1, 1, MAX_PEERS),
    ];
    limits.extend((0..cases()).map(|_| (random.below(35), random.below(35), random.below(40))));
    for (before, extra, count) in limits {
        let nested = |row: Value, n| {
            source_with(
                row,
                "diagnostics",
                Array(vec![Value::object(vec![("legacy", Bool(true))]); n]),
            )
        };
        let mut target = nested(target.clone(), before);
        let source = nested(source.clone(), extra);
        let nodes = (0..count)
            .rev()
            .map(|id| format!("candidate-{id}"))
            .collect::<Vec<_>>();
        let args = vec![
            target.clone(),
            source.clone(),
            Array(nodes.iter().map(Value::string).collect()),
        ];
        let result = attach_diagnostic(&mut target, &source, &nodes);
        fixtures.add("_attach_diagnostic", args, result.map(|()| target));
    }
    assert_eq!(fixtures.inputs.len(), 5 + cases());
    fixtures.compare();
}

// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn reader(mut value: Value) -> FeedResult<Vec<Value>> {
    match &mut value {
        Array(rows) => Ok(std::mem::take(rows)),
        Value::String(reason) => Err(FeedError::new("FeedUnavailable", std::mem::take(reason))),
        _ => unreachable!(),
    }
}

#[test]
// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn equivalent_feed_trust() {
    let mut fixtures = Fixtures::default();
    let old = observation("windows", "sample", "share");
    let doc = change(
        &report("windows", "sample"),
        "observedAt",
        Value::string("1970-01-01T00:00:00.001Z"),
    );
    let new = summarize_document(&doc, "share", 0.0, None, None);
    let rows = vec![
        source_with(
            old,
            "trust",
            Value::object(vec![("a", Value::integer(1)), ("b", Float(2.))]),
        ),
        source_with(
            new,
            "trust",
            Value::object(vec![("b", Value::integer(2)), ("a", Bool(true))]),
        ),
    ];
    let result = peer_feeds_with(0.0, "local", |_| Ok(vec![]), |_| Ok(rows.clone()));
    fixtures.add(
        "peer_feeds",
        vec![Value::string("local"), Array(vec![]), Array(rows)],
        result.map(Array),
    );
    fixtures.compare();
}

#[test]
// peer_feed.py: def peer_feeds(now, *, peer_reader=None, share_reader=None)
fn merged_identities_and_legacy_fallback() {
    let mut fixtures = Fixtures::default();
    let mut random = rng();
    let win = observation("windows", "sample", "share");
    let legacy = source_with(
        observation("windows", "windows", "share"),
        "legacy",
        Bool(true),
    );
    let lan = observation("windows", "sample", "lan");
    let linux = observation("linux", "other", "share");
    let mismatch = feed_failure("windows", "sample", "host_key_mismatch", None);
    let named = |node| {
        source_with(
            feed_failure("windows", node, "not_connected", None),
            "node",
            Value::string(node),
        )
    };
    let mut add = |peers: Value, shares: Value| {
        let rows = peer_feeds_with(
            0.0,
            "local",
            |_| reader(peers.clone()),
            |_| reader(shares.clone()),
        );
        fixtures.add(
            "peer_feeds",
            vec![Value::string("local"), peers, shares],
            rows.map(Array),
        );
    };
    let empty = Array(Vec::new());
    let one = |row: &Value| Array(vec![row.clone()]);
    add(empty.clone(), empty.clone());
    add(Value::string("timeout"), Value::string("share_unmounted"));
    add(Value::string("refused"), one(&linux));
    add(one(&named(FIRST)), one(&legacy));
    add(
        Array(vec![named(SECOND), named(FIRST)]),
        Array(vec![win.clone(); MAX_FEED_DIAGNOSTICS + 1]),
    );
    add(one(&mismatch), one(&win));
    add(one(&lan), one(&legacy));
    add(one(&lan), one(&win));
    add(
        one(&feed_failure("linux", "other", "stale", Some(40.0))),
        one(&linux),
    );
    add(
        empty.clone(),
        Array(vec![
            observation("mac", "local", "share"),
            observation("mac", "different", "share"),
        ]),
    );
    add(
        empty.clone(),
        Array(vec![
            feed_failure("unknown", "z", "non_json", None),
            feed_failure("unknown", "a", "oversize", None),
        ]),
    );
    let newer_doc = change(
        &report("windows", "sample"),
        "observedAt",
        Value::string("1970-01-01T00:00:00.001Z"),
    );
    let newer = summarize_document(&newer_doc, "share", 0.0, None, None);
    add(empty.clone(), Array(vec![win.clone(), newer.clone()]));
    add(empty.clone(), Array(vec![newer.clone(), win.clone()]));
    let peer_rows = [
        lan,
        named(FIRST),
        named(SECOND),
        mismatch,
        observation("mac", "sample", "lan"),
        observation("linux", "other", "ssh"),
    ];
    let share_rows = [
        win,
        newer,
        legacy,
        linux,
        observation("mac", "local", "share"),
        feed_failure("unknown", "other", "unavailable", None),
        feed_failure("windows", "sample", "oversize", None),
        source_with(
            feed_failure("windows", "windows", "stale", Some(35.0)),
            "legacy",
            Bool(true),
        ),
    ];
    for _ in 0..cases() {
        let mut inputs = |rows: &[Value]| {
            if random.below(6) == 0 {
                Value::string(random.choice(&REASON_CODES))
            } else {
                Array(
                    (0..random.below(7))
                        .map(|_| random.choice(rows).clone())
                        .collect(),
                )
            }
        };
        add(inputs(&peer_rows), inputs(&share_rows));
    }
    assert_eq!(fixtures.inputs.len(), 13 + cases());
    fixtures.compare();
}

#[test]
fn monitor_legacy_inventory_requires_true() {
    let mut doc = report("windows", "windows");
    doc.set("kind", Null);
    doc.set("models", Array(vec![]));
    for flag in [Null, Value::integer(1), Bool(false), Bool(true)] {
        doc.set("modelsComplete", flag.clone());
        let feed = summary(&doc, "share", 0., "windows").unwrap();
        assert_eq!(feed.get("modelsComplete"), Some(&Bool(flag == Bool(true))));
    }
}

#[test]
fn monitor_unknown_windows_health_keeps_memory() {
    let doc = change(&report("windows", "pc"), "health", Value::string("unknown"));
    let entry = summarize_document(&doc, "lan", 0., None, None);
    let feed = entry.get("feed").unwrap();
    let memory = feed.get("memory").unwrap();
    assert_eq!(memory.get("level"), Some(&Value::string("tight")));
    assert_eq!(memory.get("availablePercent"), Some(&Float(35.)));
    assert_eq!(feed.get("health"), doc.get("health"));
}
