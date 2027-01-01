use super::*;
use Value::{Array, Bool, Float, Null, Object};

const ORACLE: &str = include_str!("presence.pyfragment");

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn check(name: &str, values: &[Value], actual: impl Fn(&Value) -> FeedResult<Value>) {
    let home = temp();
    let mut index = 0;
    for chunk in values.chunks(512) {
        let inputs: Vec<_> = chunk
            .iter()
            .map(|v| Array(vec![Value::string(name), v.clone()]))
            .collect();
        for (value, expected) in chunk.iter().zip(oracle(ORACLE, home.path(), &inputs)) {
            assert_eq!(outcome(actual(value)), expected, "{name} case {index}");
            index += 1;
        }
    }
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(const { &Null })
}

// peer_feed.py: def public_id(value)
fn as_str(value: &Value) -> &str {
    value.as_str().expect("UTF-8 string fixture")
}

#[test]
// peer_feed.py: def public_id(value)
fn identifiers_and_hostnames() {
    let mut ids = [
        "",
        ".",
        "..",
        "/",
        "~",
        "  ",
        "home/user",
        "/home/user/",
        "HOME/user",
        "Users/user",
        "home/user/m",
        "C:\\home\\user\\model.gguf",
        "model.bin-v2",
        "model.gguf.part",
        ".gguf",
        "m.pth.onnx",
        "u/file:tag",
        "file:%2Fhome%2Fuser%2Fmodel.gguf",
        "name%ZZ",
        "%FF",
        "%2e",
        "%0a",
        "org/model:tag",
        "https:abc",
        "hf:p/m",
        "a:b:c",
        "a%252Fb",
        "name with spaces",
        "org/_id",
        "org/a@v+2",
        "Mac-1.local",
        "local.1",
        "-invalid",
        ".local",
        "🙂",
        "valid\n",
        "local:a",
        "x.y.z:6",
        "bad host!",
        "x..MLX",
        "a.b/c.safetensors.download",
        "foo/../",
        "tmp/m",
        "s3:weights",
        "org/.git",
        " /a:b/ ",
    ]
    .map(Value::string)
    .to_vec();
    ids.extend([
        Value::string("x".repeat(63)),
        Value::string("x".repeat(64)),
        Value::string("🙂".repeat(121)),
        Value::String(PyStr::from("x".repeat(119)) + &surrogate(0xd800) + "y"),
    ]);
    let mut random = rng();
    for _ in 0..cases() {
        let mut name = String::new();
        for _ in 0..random.below(10) {
            name.push_str(random.choice(&[
                "x", ".bin", ".mlx", "é", ".", "./", "home", "tag", "\\", "://", "/", "%2F", "n",
                "s3", "y", ":", "-", ":", "%FF", "%GG", "+", "~", " @ ", "\t", "💻",
            ]));
        }
        ids.push(Value::string(name));
    }
    check("_strip_model_suffix", &ids, |v| {
        Ok(Value::string(strip_model_suffix(v.as_pystr().unwrap())))
    });
    check("_final_name", &ids, |v| {
        Ok(final_name(v.as_pystr().unwrap()).map_or(Null, Value::String))
    });
    check("host_id", &ids, |v| {
        Ok(Value::string(host_id_from(v.as_pystr().unwrap())))
    });
    ids.extend([
        Null,
        Bool(true),
        Value::integer(3),
        Array(vec![]),
        Object(vec![]),
    ]);
    check("public_id", &ids, |v| {
        Ok(public_id(v).map_or(Null, Value::string))
    });
}

#[test]
// peer_feed.py: def app_version(here=None)
fn bundle_versions() {
    let home = temp();
    let xml = |v| Array(vec![Value::string("xml"), v]);
    let bin = |v| Array(vec![Value::string("bin"), v]);
    let raw = |s| Array(vec![Value::string("raw"), Value::string(s)]);
    let utf16 = |unit| {
        let bytes = "\u{feff}<plist><dict><key>other</key><string>"
            .encode_utf16()
            .chain([unit])
            .chain(
                "</string><key>CFBundleShortVersionString</key><string>3</string></dict></plist>"
                    .encode_utf16(),
            )
            .flat_map(u16::to_le_bytes)
            .map(|b| Value::integer(i128::from(b)))
            .collect();
        Array(vec![Value::string("bytes"), Array(bytes)])
    };
    let fixtures = [
        [Null, Null],
        [xml(Value::string("1.2.3")), Null],
        [bin(Value::string("2.3.4-rc+2")), Null],
        [Null, bin(Value::string("1.0"))],
        [raw("bad"), xml(Value::string("2"))],
        [xml(Value::string("bad version")), xml(Value::string("2"))],
        [xml(Value::integer(2)), Null],
        [xml(Value::string("y".repeat(24))), Null],
        [bin(Value::string("y".repeat(25))), Null],
        [bin(Value::string("é")), xml(Value::string("1.2"))],
        [raw("<plist><dict><key>CFBundleShortVersionString</key><string>1"), Null],
        [raw("<plist><dict><key>CFBundleShortVersionString</key><string>1&#46;0</string></dict></plist>"), Null],
        [utf16(0x00e9), Null],
        [utf16(0xd800), xml(Value::string("2"))],
        [raw("\u{feff}<plist><dict><key>CFBundleShortVersionString</key><string>3</string></dict></plist>"), Null],
        [raw("bplist00"), Null],
        [raw(&"A".repeat(MAX_FILE+1)), Null],
    ];
    let mut inputs = vec![Array(vec![Value::string("app_version"), Null])];
    for (i, pair) in fixtures.into_iter().enumerate() {
        inputs.push(Array(vec![
            Value::string("app_version"),
            Array(vec![Value::integer(i as i128), Array(pair.to_vec())]),
        ]));
    }
    let expected = oracle(ORACLE, home.path(), &inputs);
    assert_eq!(
        outcome(Ok(app_version(checkout::root()).map_or(Null, Value::string))),
        expected[0]
    );
    for (i, result) in expected[1..].iter().enumerate() {
        let here = home.path().join(i.to_string()).join("Resources");
        assert_eq!(
            &outcome(Ok(app_version(&here).map_or(Null, Value::string))),
            result,
            "app_version case {i}"
        );
    }
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn decode(value: &Value) -> Value {
    if let Some(s) = value.get("$float").and_then(Value::as_str) {
        return Float(s.parse().expect("fixture float"));
    }
    match value {
        Array(items) => Array(items.iter().map(decode).collect()),
        Object(entries) => Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), decode(v)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[test]
// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn inventory_fixtures() {
    let data = include_str!("../../../../test_support/mac_presence_golden/cases.json");
    let Parsed::Value(root) = json::loads(data, json::LOADS) else {
        panic!("invalid fixture")
    };
    let Array(rows) = get(&root, "cases") else {
        panic!("missing fixtures")
    };
    let mut inputs: Vec<_> = rows
        .iter()
        .filter(|case| !case.contains_key("fault"))
        .map(|case| {
            Value::object(
                ["snapshot", "host", "version", "dashboard_port"]
                    .into_iter()
                    .map(|key| (key, decode(get(case, key))))
                    .collect(),
            )
        })
        .collect();
    for sampled in [-1e20, 1e20] {
        inputs.push(Value::object(vec![
            ("host", Value::string("mac")),
            (
                "snapshot",
                Value::object(vec![
                    ("sampledAt", Float(sampled)),
                    ("activityKnown", Bool(true)),
                ]),
            ),
        ]));
    }
    check("mac_presence", &inputs, |v| {
        mac_presence_values(
            get(v, "snapshot"),
            get(v, "host"),
            get(v, "version"),
            get(v, "dashboard_port"),
        )
    });
}

// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn snapshot(random: &mut fuzz_support::XorShift64Star, count: usize) -> Value {
    let mut models = Vec::new();
    let mut observations = Vec::new();
    for i in 0..count {
        let id = Value::string(format!("vendor/m{i}"));
        let mut model = Value::object(vec![
            ("host", Value::string("mac")),
            ("id", id.clone()),
            ("source", Value::string("lmstudio-api")),
            ("loaded", Bool(random.below(2) == 0)),
            (
                "state",
                Value::string(random.choice(&["idle", "queued", "busy", "generating", "unloaded"])),
            ),
            (
                "parallel",
                random
                    .choice(&[
                        Value::integer(1),
                        Value::integer(256),
                        Float(2.0),
                        Bool(true),
                        Null,
                    ])
                    .clone(),
            ),
        ]);
        if random.below(2) == 0 {
            let alias = Value::string(format!("alias{i}"));
            model.set("loadedInstanceIds", Array(vec![alias.clone()]));
            observations.push(Value::object(vec![
                ("host", Value::string("mac")),
                ("id", alias),
                ("modelKey", id),
                ("source", Value::string("lms-ps")),
                ("loaded", Bool(true)),
                (
                    "state",
                    Value::string(random.choice(&[
                        "idle",
                        "queued",
                        "busy",
                        "generating",
                        "unknown",
                    ])),
                ),
            ]));
        }
        models.push(model);
    }
    Value::object(vec![
        ("sampledAt", Float(1000.0)),
        ("activityKnown", Bool(random.below(2) == 0)),
        ("models", Array(models)),
        ("localInstanceObservations", Array(observations)),
        (
            "sources",
            Array(vec![Value::object(vec![
                ("id", Value::string("lmstudio-api")),
                ("state", Value::string("live")),
                (
                    "route",
                    Value::string(random.choice(&["direct", "indirect"])),
                ),
            ])]),
        ),
        (
            "components",
            Array(vec![
                Value::object(vec![
                    ("id", Value::string("nisi")),
                    (
                        "state",
                        Value::string(random.choice(&[
                            "ready",
                            "partial",
                            "in-use",
                            "unresolved",
                            "needs-action",
                            "other",
                        ])),
                    ),
                ]),
                Value::object(vec![
                    ("id", Value::string("jev")),
                    (
                        "state",
                        Value::string(random.choice(&["unavailable", "configured", "other"])),
                    ),
                    (
                        "lastJudgedAgeSeconds",
                        Float(random.below(320000000) as f64 + 0.5),
                    ),
                ]),
            ]),
        ),
        (
            "macGpu",
            Value::object(vec![
                (
                    "model",
                    Value::string(random.choice(&["Integrated", "GPU\n", "Ω", ""])),
                ),
                (
                    "inUseBytes",
                    Value::integer(random.below(1024) as i128 * 524288),
                ),
                ("utilizationPercent", Float(random.below(110) as f64)),
            ]),
        ),
        (
            "memory",
            Value::object(vec![
                ("level", Value::string(random.choice(&MEMORY_LEVELS))),
                ("availablePercent", Float(12.5)),
            ]),
        ),
    ])
}

#[test]
// peer_feed.py: def share_presence(snapshot, host, *, version=None, dashboard_port=None, now=None)
fn share_projection_and_acceptance() {
    let mut random = rng();
    let mut mac = Vec::new();
    let mut pc = Vec::new();
    let mut shares = Vec::new();
    let mut components = Vec::new();
    let mut gpus = Vec::new();
    for i in 0..(cases() + 16) {
        let count = match i {
            0..=3 => [0, 31, 32, 33][i],
            4..=15 => 1,
            _ => random.below(6),
        };
        let mut snap = snapshot(&mut random, count);
        components.push(snap.clone());
        gpus.push(get(&snap, "macGpu").clone());
        let mut doc = mac_presence(&snap, "mac", None, None).expect("test document");
        let mut share = doc.clone();
        share.set("platform", Value::string("macos"));
        let index = if i < 16 { i } else { random.below(16) };
        match index {
            1 => doc.set("health", Value::string("ok\n")),
            2 => doc.set("host", Value::string("a".repeat(65))),
            3 => doc.set("gpus", Array(vec![Object(Vec::new()); 5])),
            4 => doc.set("memory", Value::object(vec![("level", Bool(true))])),
            5 => doc.set(
                "models",
                Array(vec![Value::object(vec![
                    ("id", Value::string("m")),
                    ("loadedState", Value::string("loaded")),
                    ("activity", Value::string("a".repeat(65))),
                ])]),
            ),
            6 => doc.set(
                "gpus",
                Array(vec![Value::object(vec![(
                    "temperatureC",
                    Value::string("1"),
                )])]),
            ),
            7 => doc.set("schemaVersion", Value::integer(2)),
            _ => {}
        }
        match index {
            1 => share.set("schemaVersion", Bool(true)),
            2 => share.set("host", Value::string("other")),
            3 => share.set("platform", Value::string("mac")),
            4 => share.set(
                "models",
                Array(vec![Value::object(vec![
                    ("id", Value::string(" ")),
                    ("loadedState", Value::string("loaded")),
                ])]),
            ),
            5 => share.set("models", Null),
            6 => share.set("observedUnix", Bool(true)),
            7 => share.set("models", Array(vec![Bool(false)])),
            8..=12 => share.set(
                "observedUnix",
                Float([969.9, 970.0, 1002.0, 1002.1, 1100.0][index - 8]),
            ),
            _ => {}
        }
        mac.push(doc);
        pc.push(share);
        let mut host = "mac";
        let mut now = 1000.0;
        let mut version = "1.0.0".to_string();
        match index {
            1 => host = "../host",
            2 => now += 30.1,
            3 => now -= 2.1,
            4 => now += 61.0,
            5 => snap.set(
                "machines",
                Array(vec![Value::object(vec![
                    ("host", Value::string("mac")),
                    ("platform", Value::string("mac")),
                ])]),
            ),
            6 => snap.set(
                "models",
                Array(vec![Value::object(vec![
                    ("host", Value::string("mac")),
                    ("id", Value::string("home/user")),
                ])]),
            ),
            7 => snap.set(
                "models",
                Array(vec![Value::object(vec![
                    ("host", Value::string("mac")),
                    ("id", Value::string("model")),
                ])]),
            ),
            _ => {}
        }
        if i == 15 {
            version = "💾".repeat(6000);
        }
        shares.push(Value::object(vec![
            ("snapshot", snap),
            ("host", Value::string(host)),
            ("version", Value::string(version)),
            ("dashboard_port", Value::integer(50001)),
            ("now", Float(now)),
        ]));
    }
    check("_mac_gpus", &gpus, mac_gpus);
    check("mac_components", &components, mac_components);
    check("_projection_keeps", &mac, |v| {
        projection_keeps(v).map(|()| Null)
    });
    let mut share = pc[0].clone();
    share.set(
        "models",
        Array(vec![Value::object(vec![
            ("id", Value::string(surrogate(0xdfff))),
            ("loadedState", Value::string("loaded")),
        ])]),
    );
    pc.push(share);
    check("pc_reader_accepts", &pc, |v| {
        pc_reader_accepts(v, "mac", 1000.0).map(Bool)
    });
    check("mac_presence", &shares, |v| {
        mac_presence(
            get(v, "snapshot"),
            as_str(get(v, "host")),
            Some(as_str(get(v, "version"))),
            Some(50001),
        )
    });
    check("share_presence", &shares, |v| {
        let Float(now) = get(v, "now") else {
            panic!("missing time")
        };
        share_presence_at(
            get(v, "snapshot"),
            as_str(get(v, "host")),
            Some(as_str(get(v, "version"))),
            Some(50001),
            *now,
        )
    });
}

#[test]
// peer_feed.py: def mac_presence(snapshot, host_name, *, version=None, dashboard_port=None)
fn surrogate_hosts_and_aliases() {
    let mut random = rng();
    let mut inputs = Vec::new();
    for code in [0xd800, 0xdfff]
        .into_iter()
        .chain((0..cases()).map(|_| 0xd800 + random.below(2048)))
    {
        let lone = surrogate(code);
        let row = Value::object(vec![
            ("host", Value::string("mac")),
            ("id", Value::string("model")),
            ("loaded", Bool(true)),
            (
                "loadedInstanceIds",
                Value::String(PyStr::from("a") + &lone + "ba" + &lone + "c"),
            ),
        ]);
        let snap = Value::object(vec![
            ("sampledAt", Float(1000.0)),
            ("activityKnown", Bool(true)),
            ("models", Array(vec![row])),
        ]);
        inputs.push(Value::object(vec![
            (
                "host",
                Value::String(PyStr::from("x".repeat(62)) + &lone + "y"),
            ),
            ("snapshot", snap),
        ]));
    }
    let row = |id| {
        Value::object(vec![
            ("host", Value::string("mac")),
            ("id", Value::string(id)),
            ("modelKey", Value::string(surrogate(0xd800))),
            ("loaded", Bool(true)),
        ])
    };
    inputs.push(Value::object(vec![
        ("host", Value::string("mac")),
        ("version", Value::string(surrogate(0xdfff))),
        (
            "snapshot",
            Value::object(vec![
                ("sampledAt", Float(1000.0)),
                ("activityKnown", Bool(true)),
                ("models", Array(vec![row("first"), row("second")])),
            ]),
        ),
    ]));
    check("mac_presence", &inputs, |v| {
        mac_presence_values(get(v, "snapshot"), get(v, "host"), get(v, "version"), &Null)
    });
}

#[test]
// peer_feed.py: def _projection_keeps(doc)
fn projection_length_boundaries() {
    let base = Value::object(vec![
        ("observedAt", Value::string("1970-01-01T00:00:00Z")),
        ("models", Array(vec![])),
        ("gpus", Array(vec![])),
        ("memory", Object(vec![])),
    ]);
    let model = Value::object(vec![
        ("id", Value::string("m")),
        ("loadedState", Value::string("loaded")),
    ]);
    let mut inputs = Vec::new();
    for (section, key, limit) in [
        ("", "kind", 64),
        ("", "host", 64),
        ("", "platform", 64),
        ("", "edition", 64),
        ("", "health", 64),
        ("", "producer", 64),
        ("", "version", 32),
        ("models", "id", 120),
        ("models", "host", 64),
        ("models", "activity", 64),
        ("models", "lane", 64),
        ("models", "servedModel", 64),
        ("gpus", "name", 80),
        ("memory", "level", 16),
    ] {
        for text in [
            "A".repeat(limit).into(),
            "A".repeat(limit + 1).into(),
            "🍎".repeat(limit).into(),
            "🍎".repeat(limit + 1).into(),
            format!("{}\n", "A".repeat(limit)).into(),
            surrogate(0xd800).repeat(limit / 2 + 1),
            surrogate(0xd800).repeat(limit),
            surrogate(0xd800).repeat(limit + 1),
        ] {
            let mut doc = base.clone();
            let value = Value::String(text);
            match section {
                "" => doc.set(key, value),
                "models" => {
                    let mut row = model.clone();
                    row.set(key, value);
                    doc.set(section, Array(vec![row]));
                }
                "gpus" => doc.set(section, Array(vec![Value::object(vec![(key, value)])])),
                "memory" => doc.set(section, Value::object(vec![(key, value)])),
                _ => unreachable!(),
            }
            inputs.push(doc);
        }
    }
    for (key, row, limit) in [
        ("models", model, 32),
        ("gpus", Object(vec![]), 4),
        ("components", Object(vec![]), 4),
    ] {
        for count in [limit, limit + 1] {
            let mut doc = base.clone();
            let mut rows = vec![row.clone(); count];
            if key == "components" {
                rows[count - 1].set("id", Value::string("nisi"));
            }
            doc.set(key, Array(rows));
            inputs.push(doc);
        }
    }
    assert_eq!(inputs.len(), 76 + 14 * 3);
    check("_projection_keeps", &inputs, |v| {
        projection_keeps(v).map(|()| Null)
    });
}

#[test]
// peer_feed.py: def _projection_keeps(doc)
fn malformed_projection_rows() {
    let mut inputs = Vec::new();
    let mut random = rng();
    let base = mac_presence(&snapshot(&mut random, 1), "mac", None, None).expect("fixture");
    for key in [
        "models",
        "gpus",
        "memory",
        "loadedState",
        "id",
        "observedAt",
    ] {
        for value in [
            Null,
            Value::integer(1),
            Object(Vec::new()),
            Array(vec![Bool(true)]),
            Value::string(""),
            Value::string("x"),
            Float(f64::NAN),
        ] {
            let mut doc = base.clone();
            if matches!(key, "id" | "loadedState") {
                let mut row = Value::object(vec![
                    ("id", Value::string("m")),
                    ("loadedState", Value::string("loaded")),
                ]);
                row.set(key, value);
                doc.set("models", Array(vec![row]));
            } else {
                doc.set(key, value);
            }
            inputs.push(doc);
        }
    }
    check("_projection_keeps", &inputs, |v| {
        projection_keeps(v).map(|()| Null)
    });
}

#[test]
fn colliding_public_names() {
    let snap = json::loads_with_message(
        r#"{"sampledAt":1700000000,"activityKnown":true,
        "sources":[{"id":"lmstudio-api","state":"live","route":"direct"}],
        "models":[{"id":"/a/foo.gguf","host":"mac","loaded":true,"state":"idle"},
                  {"id":"/b/foo.gguf","host":"mac","loaded":false}]}"#,
    )
    .unwrap();
    let doc = mac_presence(&snap, "example", None, None).unwrap();
    assert_eq!(doc.get("loadedListComplete"), Some(&Bool(false)));
    assert_eq!(doc.get("modelsComplete"), Some(&Bool(false)));
}
