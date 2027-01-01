pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, get, num, s, text};
use agiw_orchestrator_mcp::inference_collect::{Outcome, ProbeError, Reply};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::remote_machines::{self as remote, BackgroundProbes, Observation};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null, Object, String as Text};

const ORACLE: &str = include_str!("remote_machines.pyfragment");
const NOW: f64 = 1000.5;

// remote_machines.py: def validate_config(document)
fn compare(oracle: &mut Oracle, case: Vec<Value>, outcome: Outcome<Value>) {
    let result = match outcome {
        Ok(v) => Array(vec![s("ok"), v]),
        Err(e) => Array(vec![s(e.code), Value::string(e.message)]),
    };
    let request = Array(case);
    let expected = oracle.ask(&request);
    assert_eq!(Array(vec![result, s(""), s("")]), expected, "{request:?}");
}

// remote_machines.py: def validate_config(document)
fn lane(index: usize) -> Value {
    Value::object(vec![
        ("id", s(format!("lane{index}"))),
        ("label", s("Example")),
        ("localPort", num(44000 + index)),
    ])
}

// remote_machines.py: def validate_config(document)
fn machine(lanes: Vec<Value>) -> Value {
    Value::object(vec![
        ("id", s("compute")),
        ("label", s("Compute")),
        ("lanes", Array(lanes)),
    ])
}

// remote_machines.py: def validate_config(document)
fn registry(machines: Vec<Value>) -> Value {
    Value::object(vec![
        ("schemaVersion", num(1)),
        ("machines", Array(machines)),
    ])
}

#[test]
// remote_machines.py: def validate_config(document)
fn validation() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(128);
    let base = machine(vec![lane(0)]);
    let mut inputs = vec![
        Null,
        Object(vec![]),
        registry(vec![]),
        registry(vec![Null]),
        registry(vec![base.clone(), base.clone()]),
        registry(vec![machine(vec![lane(0), lane(0)])]),
        registry(vec![machine(vec![Null])]),
        registry(vec![machine(vec![])]),
        registry(vec![base.clone(); 33]),
    ];
    let mut machines = Vec::new();
    for i in 0..9 {
        let mut entry = machine((0..8).map(|j| lane(8 * i + j)).collect());
        entry.set("id", s(format!("m{i}")));
        machines.push(entry);
    }
    inputs.push(registry(machines.clone()));
    machines.pop();
    inputs.push(registry(machines));
    for port in remote::PROTECTED_PORTS {
        let mut entry = lane(0);
        entry.set("localPort", Value::integer(port));
        inputs.push(registry(vec![machine(vec![entry])]));
    }
    for spec in [
        Value::object(vec![("enabled", Bool(true))]),
        Value::object(vec![
            ("enabled", Bool(true)),
            ("backend", s("llama.cpp")),
            ("modelPath", s("demo")),
        ]),
        Value::object(vec![("nMin", num(6)), ("nMax", num(4))]),
        Value::object(vec![("backend", Array(vec![]))]),
        Value::object(vec![("fallback", s("other"))]),
    ] {
        let mut entry = base.clone();
        entry.set("speculative", spec);
        inputs.push(registry(vec![entry]));
    }
    assert_eq!(inputs.len(), 24);
    for _ in 0..count {
        let mut entry = lane(0);
        let value = rng
            .choice(&[
                Null,
                Bool(true),
                num(12),
                Float(1.5),
                num(0),
                s("unknown"),
                s("on"),
                s("alias"),
                Array(vec![]),
            ])
            .clone();
        let value = if rng.below(4) == 0 {
            Value::string(soup(&mut rng, 6))
        } else {
            value
        };
        let field = *rng.choice(&[
            "label",
            "id",
            "localPort",
            "contextTokens",
            "timeoutSeconds",
            "thinking",
            "extra",
            "speculative",
        ]);
        if field == "speculative" {
            entry.set(
                field,
                Value::object(vec![(
                    *rng.choice(&[
                        "backend",
                        "enabled",
                        "modelPath",
                        "type",
                        "nMin",
                        "gpuLayersDraft",
                        "deviceDraft",
                        "threadsDraft",
                    ]),
                    value,
                )]),
            );
        } else {
            entry.set(field, value);
        }
        inputs.push(registry(vec![machine(vec![entry])]));
    }
    for code in [0xd800, 0xdcff]
        .into_iter()
        .chain((0..count).map(|_| 0xd800 + rng.below(2048) as u32))
    {
        let mut key = json::PyStr::from("extra'");
        key.push_codepoint(code);
        let mut entry = base.clone();
        entry.set(&key, Null);
        inputs.push(registry(vec![entry]));
        let mut entry = base.clone();
        entry.set("speculative", Object(vec![(key, Null)]));
        inputs.push(registry(vec![entry]));
    }
    for input in inputs {
        compare(
            &mut oracle,
            vec![s("validate"), input.clone()],
            remote::validate_config(&input).cloned(),
        );
    }
}

#[test]
// remote_machines.py: def _identity(body)
fn identity() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(128);
    let mut cases: Vec<_> = [
        "{}",
        "NaN",
        "[Infinity]",
        "{",
        "null",
        "{\"data\":[{}]}",
        "{\"data\":[{\"id\":\" \"}]}",
        "{\"data\":[{\"id\":\"x\",\"id\":\"y\"}]}",
        "{\"data\":[{\"id\":\"demo\"}]}",
        "{\"data\":[{},{}]}",
        r#"{"data":[{"id":"\ud800"}]}"#,
        r#"{"data":[{"id":"\ufffd"}]}"#,
        r#"{"data":[{"id":"\ud83d\ude00"}]}"#,
        r#"{"data":[{"id":"\ufffd","other":"\ud800"}]}"#,
        r#"{"data":[{"id":"\udcff","other":"\ufffd"}]}"#,
        r#"{"data":[{"id":"ok","\ud800":1,"\ufffd":2}]}"#,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for _ in 0..count {
        let value = if rng.below(6) == 0 {
            "x".repeat(1023 + rng.below(4))
        } else {
            soup(&mut rng, 8)
        };
        let id = json::dumps(&Value::string(value), json::DUMPS_COMPACT);
        cases.push(format!(r#"{{"data":[{{"id":{id}}}]}}"#));
    }
    for body in cases {
        compare(
            &mut oracle,
            vec![s("identity"), s(&body)],
            remote::identity(&body).map(Value::string),
        );
    }
}

#[test]
// remote_machines.py: def load_config(path=None, environ=None)
fn default_config_path() {
    let mut oracle = Oracle::new(ORACLE);
    for home in [
        None,
        Some(oracle.home.as_os_str().to_owned()),
        Some("".into()),
    ] {
        let input = home.as_ref().map_or(Null, |h| s(h.to_str().unwrap()));
        let mut selected = Null;
        let (config, warning) = remote::load_config_with(
            None,
            Some(&HashMap::new()),
            || home.or_else(|| agiw_posix_sys::passwd_home(None)),
            |path| {
                selected = Value::string(agiw_orchestrator_mcp::sha256::hexdigest(
                    path.as_os_str().as_encoded_bytes(),
                ));
                Err(std::io::ErrorKind::NotFound.into())
            },
        )
        .unwrap();
        assert_eq!(warning, None);
        compare(
            &mut oracle,
            vec![s("default_config"), input],
            Ok(Array(vec![config, selected])),
        );
    }
}

#[test]
// remote_machines.py: def load_config(path=None, environ=None)
fn files() {
    let mut oracle = Oracle::new(ORACLE);
    let path = oracle.home.join("registry");
    let valid =
        json::dumps(&registry(vec![machine(vec![lane(0)])]), json::DUMPS_COMPACT).into_bytes();
    for index in 0..10 {
        let item = match index {
            0 => oracle.home.join("missing"),
            1 => oracle.home.clone(),
            2 => {
                let link = oracle.home.join("link");
                symlink(&path, &link).unwrap();
                link
            }
            _ => {
                let raw = match index {
                    3 => vec![255],
                    4 => vec![b' '; 65537],
                    5 => b"{}".to_vec(),
                    6 => b"{\"a\":1,\"a\":2}".to_vec(),
                    7 => b"NaN".to_vec(),
                    _ => valid.clone(),
                };
                fs::write(&path, raw).unwrap();
                fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(if index == 8 { 0o620 } else { 0o600 }),
                )
                .unwrap();
                path.clone()
            }
        };
        let (config, reason) = remote::load_config_observed(Some(&item), None).unwrap();
        let again = remote::load_config(Some(&item), None).unwrap();
        compare(
            &mut oracle,
            vec![s("load"), s(item.to_str().unwrap())],
            Ok(Array(vec![
                config,
                again,
                Array(reason.into_iter().map(Value::string).collect()),
            ])),
        );
    }
}

// remote_machines.py: def _probe(target, fetch)
fn fetch(reply: &Value) -> Outcome<Reply> {
    match reply {
        Text(t) if t == "timeout" => Err(ProbeError::new("timeout")),
        Text(_) => Err(ProbeError {
            code: "OSERROR",
            message: "private failure".into(),
        }),
        _ => {
            let items = array(reply);
            Ok((items[0].clone(), items[1].clone(), items[2].clone()))
        }
    }
}

// remote_machines.py: def collect(config, *, fetch=None, now=None)
fn observe(config: &Value, reply: &Value) -> Outcome<Value> {
    let targets = remote::lane_targets(config)?;
    let request = |url: &str| {
        assert!(url.ends_with("/v1/models"));
        fetch(reply)
    };
    let reading = remote::probe(&targets[0], &|url, _| request(url));
    let observation = Observation {
        reading: Some(reading.clone()),
        completed: Some(NOW - 2.0),
        success: Some((s("previous"), NOW - 3.0)),
        started: Some(NOW - 1.0),
        running: true,
    };
    let evidence: HashMap<_, _> = targets
        .iter()
        .map(|t| (text(get(t, "id")).into(), observation.clone()))
        .collect();
    let lane = remote::lane_node(&targets[0], &observation, NOW, 3.0)?;
    let nodes = remote::nodes(config, &targets, &evidence, NOW + 6.0, 3.0)?;
    let current = remote::collect(config, Some(&request), Some(NOW))?;
    let missing = remote::unavailable_nodes(config, Some(NOW))?;
    let mut document = Value::object(vec![("nodes", Array(vec![])), ("tunnel", Object(vec![]))]);
    remote::extend_map(&mut document, config, current)?;
    let mut snapshot = Value::object(vec![
        (
            "machines",
            Array(vec![Value::object(vec![
                ("platform", s("windows")),
                ("host", s("pc")),
            ])]),
        ),
        ("inference", document),
    ]);
    remote::project_snapshot(&mut snapshot)?;
    Ok(Array(vec![
        Bool(remote::replaces_legacy_pc(config)?),
        Array(targets),
        Array(vec![reading.model, reading.latency, reading.reason]),
        lane,
        Array(nodes),
        Array(missing),
        snapshot,
    ]))
}

#[test]
// remote_machines.py: def project_snapshot(snapshot)
fn projected_lane_identity() {
    let mut oracle = Oracle::new(ORACLE);
    let mut snapshot = json::loads_with_message(
        r#"{"inference":{"nodes":[
        {"role":"machine","observationSource":"registry","label":"Fixture","id":{"a":1,"b":[0]}},
        {"role":"lane","health":"ok","modelId":"m","machine":{"b":[false],"a":1.0}}
    ]}}"#,
    )
    .unwrap();
    let request = vec![s("project"), snapshot.clone()];
    compare(
        &mut oracle,
        request,
        remote::project_snapshot(&mut snapshot).map(|()| snapshot),
    );
}

#[test]
// remote_machines.py: def collect(config, *, fetch=None, now=None)
fn projections() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(32);
    for index in 0..count + 8 {
        let mut lanes: Vec<_> = (0..rng.below(3) + 1).map(lane).collect();
        lanes[0].set("thinking", s("on"));
        lanes[0].set("contextTokens", num(rng.below(65536)));
        let mut entry = machine(lanes);
        if index % 2 == 0 {
            entry.set("replaces", s("legacy-pc"))
        }
        let config = registry(vec![entry]);
        let body = s(r#"{"data":[{"id":"demo"}]}"#);
        let reply = match index % 8 {
            0 => s("failed"),
            1 => s("timeout"),
            2 => Array(vec![num(500), body, Null]),
            3 => Array(vec![num(200), s("bad"), Float(0.125)]),
            4 => Array(vec![num(200), body, Float(-1.0)]),
            5 => Array(vec![num(200), body, Bool(true)]),
            _ => Array(vec![num(200), body, Float(rng.below(800) as f64 / 8.0)]),
        };
        compare(
            &mut oracle,
            vec![s("observe"), config.clone(), reply.clone()],
            observe(&config, &reply),
        );
    }
}

#[test]
// remote_machines.py: def snapshot(self, config, *, now=None)
fn background() {
    let mut oracle = Oracle::new(ORACLE);
    for n in [-1.0, 0.0, 2.0] {
        compare(
            &mut oracle,
            vec![s("interval"), Float(n)],
            BackgroundProbes::new(n).map(|_| Null),
        );
    }
    let config = registry(vec![machine(vec![lane(0)])]);
    let probes = BackgroundProbes::with_fetch(
        60.0,
        |url, timeout| {
            assert!(url.ends_with("/v1/models"));
            assert_eq!(timeout, 1.5);
            Ok((num(200), s(r#"{"data":[{"id":"demo"}]}"#), Float(0.125)))
        },
        || NOW,
    )
    .unwrap();
    let pending = probes.snapshot(&config, None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let complete = loop {
        let result = probes.snapshot(&config, None).unwrap();
        if get(&result[1], "probeState") == &s("completed") {
            break result;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    let removed = probes.snapshot(&Null, None).unwrap();
    let reset = probes.snapshot(&config, None).unwrap();
    probes.close();
    let absent = remote::background_snapshot(&Null, Some(NOW)).unwrap();
    compare(
        &mut oracle,
        vec![s("background"), config],
        Ok(Array(
            [pending, complete, removed, reset, absent]
                .into_iter()
                .map(Array)
                .collect(),
        )),
    );
}

#[test]
// remote_machines.py: def _probe(target, fetch)
fn surrogate_identity_fields() {
    let mut oracle = Oracle::new(ORACLE);
    let (mut rng, count) = corpus(32);
    let config = registry(vec![machine(vec![lane(0)])]);
    for i in 0..count + 2 {
        let mut body = json::PyStr::from(if i % 2 == 0 {
            r#"{"data":[{"id":"demo","unused":""#
        } else {
            r#"{"data":[{"id":"demo"#
        });
        body.push_codepoint(match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        body.push_str(r#""}]}"#);
        compare(
            &mut oracle,
            vec![s("identity"), s(&body)],
            remote::identity(&body).map(Value::string),
        );
        let reply = Array(vec![num(200), s(body), Float(0.125)]);
        compare(
            &mut oracle,
            vec![s("observe"), config.clone(), reply.clone()],
            observe(&config, &reply),
        );
    }
}

#[test]
// remote_machines.py: def load_config(path=None, environ=None)
fn missing_home() {
    let mut oracle = Oracle::new(ORACLE);
    for home in [Some(oracle.home.clone()), None] {
        let input = home.as_ref().map_or(Null, |p| s(p.to_str().unwrap()));
        let mut opened = false;
        let result = remote::load_config_with(
            None,
            Some(&HashMap::new()),
            || home.clone().map(Into::into),
            |_| {
                opened = true;
                Err(std::io::ErrorKind::NotFound.into())
            },
        );
        assert_eq!(opened, home.is_some());
        compare(
            &mut oracle,
            vec![s("missing_home"), input],
            result.map(|r| r.0),
        );
    }
}

#[test]
// remote_machines.py: def load_config(path=None, environ=None)
fn config_path_suffixes() {
    let mut oracle = Oracle::new(ORACLE);
    let file = oracle.home.join("config.json");
    let config = registry(vec![machine(vec![lane(0), lane(1)])]);
    fs::write(&file, json::dumps(&config, json::DUMPS_COMPACT)).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    for suffix in ["", "/", "/."] {
        let path = format!("{}{suffix}", file.display());
        let direct = remote::load_config(Some(path.as_ref()), None).unwrap();
        let env = HashMap::from([("AGIW_REMOTE_MACHINES_CONFIG".to_owned(), path.clone())]);
        let from_env = remote::load_config(None, Some(&env)).unwrap();
        compare(
            &mut oracle,
            vec![s("load"), s(path)],
            Ok(Array(vec![direct, from_env, Array(vec![])])),
        );
    }
}

#[test]
fn panic_in_probe_completes_unknown_and_retries() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let config = registry(vec![machine(vec![lane(0)])]);
    let first = AtomicBool::new(true);
    let probes = BackgroundProbes::with_fetch(
        0.2,
        move |_, _| {
            assert!(!first.swap(false, Ordering::Relaxed));
            Ok((num(200), s(r#"{"data":[{"id":"demo"}]}"#), Float(0.125)))
        },
        || NOW,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    for expected in [Null, s("demo")] {
        loop {
            let result = probes.snapshot(&config, None).unwrap();
            if get(&result[1], "probeState") == &s("completed")
                && get(&result[1], "modelId") == &expected
            {
                break;
            }
            assert!(Instant::now() < deadline, "{result:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn scoped_probe_panic_is_local_to_one_lane() {
    let config = registry(vec![machine(vec![lane(0), lane(1)])]);
    let rows = remote::collect(
        &config,
        Some(&|url| {
            assert!(!url.contains(":44000/"));
            Ok((num(200), s(r#"{"data":[{"id":"demo"}]}"#), Float(0.125)))
        }),
        Some(NOW),
    )
    .unwrap();
    assert_eq!(get(&rows[1], "modelId"), &Null);
    assert_eq!(get(&rows[2], "modelId"), &s("demo"));
}

#[test]
fn scheduler_and_completion_clock_panics_clear_reading_and_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let config = registry(vec![machine(vec![lane(0)])]);
    let probes = BackgroundProbes::with_fetch(
        0.1,
        |_, _| Ok((num(200), s(r#"{"data":[{"id":"demo"}]}"#), Float(0.125))),
        || {
            let call = CALLS.fetch_add(1, Ordering::SeqCst);
            assert!(!matches!(call, 2 | 4));
            NOW
        },
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    for (calls, expected) in [(2, s("demo")), (3, Null), (5, Null), (7, s("demo"))] {
        loop {
            let rows = probes.snapshot(&config, Some(NOW)).unwrap();
            if CALLS.load(Ordering::SeqCst) >= calls
                && get(&rows[1], "modelId") == &expected
                && get(&rows[1], "probeState") != &s("running")
            {
                break;
            }
            assert!(Instant::now() < deadline, "{rows:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn reading_machine_uses_oldest_lane() {
    let config = registry(vec![machine(vec![lane(0), lane(1)])]);
    let targets = remote::lane_targets(&config).unwrap();
    let observations = targets
        .iter()
        .zip([1000., 1000.5])
        .map(|(target, at)| {
            (
                text(get(target, "id")).to_owned(),
                Observation {
                    completed: Some(at),
                    ..Observation::default()
                },
            )
        })
        .collect();
    let nodes = remote::nodes(&config, &targets, &observations, 1006.25, 3.).unwrap();
    assert_eq!(get(&nodes[0], "observedAt"), get(&nodes[1], "observedAt"));
}
