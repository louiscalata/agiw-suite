mod checkout;
pub mod l18;
mod recursion;
use agiw_orchestrator_mcp::{
    argparse::Parsed,
    fleet::{self, ROUTER_CONFIG, WORKERS},
    fleet_local_pilot as p,
    json::{self, PyStr, Value as V},
    urandom,
};
use l18::fuzz_support::{soup, XorShift64Star};
use std::{collections::HashMap, fs, path::Path};

const URL: &str = "http://127.0.0.1:49160/v1/chat/completions";

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn result<T>(r: Result<T, p::PilotError>, value: impl FnOnce(T) -> V) -> V {
    match r {
        Ok(v) => value(v),
        Err(e) => V::Array(vec![V::string(e.code), V::string(e.message)]),
    }
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn compare(cases: &[V], expected: Vec<V>) {
    for (i, (a, b)) in expected
        .iter()
        .zip(l18::oracle(
            include_str!("fleet_local_pilot.pyfragment"),
            cases,
        ))
        .enumerate()
    {
        if let (V::Array(x), V::Array(y)) = (a, &b) {
            for (j, (v, w)) in x.iter().zip(y).enumerate() {
                assert_eq!(v, w, "case {i} item {j}")
            }
        }
        assert_eq!(a, &b, "case {i}")
    }
}

// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn router_paths(name: &str, read: impl Fn(&Path, Option<&Path>) -> V) {
    let tmp = l18::Temp(urandom::mkdtemp("pilot-router-").expect("mkdtemp"));
    let default = tmp.0.join(ROUTER_CONFIG);
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    let workers = V::Array(WORKERS.iter().rev().map(V::string).collect());
    let config = V::object(vec![
        ("schemaVersion", V::integer(1)),
        ("workers", workers),
        (
            "lanes",
            V::object(vec![("fixture", V::object(vec![("x", V::integer(11))]))]),
        ),
    ]);
    fs::write(&default, json::dumps(&config, json::DUMPS_COMPACT)).unwrap();
    let override_file = tmp.0.join("override.json");
    fs::write(&override_file, r#"{"lanes":false}"#).unwrap();
    let options = [Some(Path::new("")), None, Some(override_file.as_path())];
    let (seed, n) = l18::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for i in 0..6 + n {
        let index = if i < 6 { i } else { rng.below(6) };
        let absent = tmp.0.join(format!("absent-{}", rng.next_u64()));
        let missing = absent.join(ROUTER_CONFIG);
        let (root, fallback) = if index < 3 {
            (&tmp.0, &default)
        } else {
            (&absent, &missing)
        };
        let path = options[index % 3];
        cases.push(V::Array(vec![
            V::string("router"),
            V::string(name),
            V::string(fallback.to_str().unwrap()),
            path.map_or(V::Null, |p| V::string(p.to_str().unwrap())),
        ]));
        expected.push(read(root, path));
    }
    if name == "known_workers" {
        let mismatch = tmp.0.join("mismatch");
        fs::write(&mismatch, r#"{"schemaVersion":1,"workers":["test\ud800"]}"#).unwrap();
        cases.push(V::Array(vec![
            V::string("router"),
            V::string(name),
            V::string(default.to_str().unwrap()),
            V::string(mismatch.to_str().unwrap()),
        ]));
        expected.push(read(&tmp.0, Some(&mismatch)));
    }
    compare(&cases, expected);
}

#[test]
// fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn lane_defaults_empty_path_uses_router_config() {
    router_paths("lane_defaults", |root, path| {
        result(p::lane_defaults(root, "fixture", path), |v| v)
    });
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn fleet_defaults_follow_checkout_edits() -> std::io::Result<()> {
    let root = l18::Temp(
        urandom::mkdtemp("fleet-defaults-")
            .map_err(|(_, message)| std::io::Error::other(message))?,
    );
    let path = root.0.join("preview-pilot/fleet-workers.json");
    fs::create_dir(root.0.join("preview-pilot"))?;
    let cases = [V::Array(vec![
        V::string("router"),
        V::string("lane_defaults"),
        V::string(agiw_orchestrator_mcp::python_str::fsdecode(
            path.as_os_str(),
        )),
        V::Null,
    ])];
    for data in [
        r#"{"lanes":{"fixture":{"job_timeout_s":12}}}"#,
        r#"{"lanes":{"fixture":{"job_timeout_s":45}}}"#,
        r#"{"lanes":{}}"#,
    ] {
        fs::write(&path, data)?;
        let lane = fleet::lane_defaults(&root.0, "fixture").map_err(std::io::Error::other)?;
        compare(&cases, vec![lane]);
    }
    Ok(())
}

#[test]
// fleet_local_pilot.py: def known_workers(path=None)
fn known_workers_empty_path_uses_router_config() {
    router_paths("known_workers", |root, path| {
        result(p::known_workers(root, path), |workers| {
            V::Array(workers.into_iter().map(V::string).collect())
        })
    });
}

#[test]
// fleet_local_pilot.py: def preview_post_text(program, result)
fn evidence() {
    let (seed, n) = l18::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut cases = vec![];
    let mut expected = vec![];
    let s = |value: &str| V::string(value);
    let examples = [
        "",
        "x\0\u{1f}y",
        " /var/demo 'C:\\one'",
        "Token abc",
        "a/leaf (=/path)",
        "ſecret: abc",
        "api-KeY= sample",
        "a\nb\rc\nd",
        "bearer= ",
        "\u{1c}\r\u{1d}",
        "A23456789012345678901234",
        "safe",
    ];
    let V::String(lone) = &mut json::loads_with_message(r#""\ud800""#).unwrap() else {
        panic!("string fixture")
    };
    let lone = std::mem::take(lone);
    let boundaries = [
        lone.repeat(150),
        "ab\u{d7ff} \u{10f800}".into(),
        "ab\u{d7ff}\u{10f800}".into(),
        json::PyStr::from("x".repeat(199)) + &lone,
        json::PyStr::from("·".repeat(199)) + &lone + "tail",
        json::PyStr::from("ab") + &lone + " /fixture",
        json::PyStr::from("\t") + &lone + " password=" + &lone + " /" + &lone + " " + &lone + "\n",
        lone.clone(),
    ];
    for i in 0..24 + n + boundaries.len() {
        let value = if i >= 24 + n {
            boundaries[i - 24 - n].clone()
        } else if i < 24 {
            examples[i % examples.len()].into()
        } else {
            soup(&mut rng, 18).into()
        };
        let r = if i < 24 {
            i
        } else if i == 24 + n + boundaries.len() - 1 {
            3
        } else {
            rng.below(192)
        };
        let setting = [
            V::Null,
            V::integer(30),
            V::Bool(false),
            V::Float(33.5),
            s("chat"),
            s("json-object"),
            V::integer(4097),
            V::Array(vec![]),
        ][r % 8]
            .clone();
        let program = if r % 4 == 3 {
            "unknown"
        } else {
            p::PROGRAMS[r % 3]
        };
        let worker = if r % 5 == 1 { "test" } else { WORKERS[r % 3] };
        let author = V::Array(vec![
            V::object(vec![
                ("httpStatus", V::Bool(true)),
                ("elapsedMs", setting.clone()),
                ("outputSample", V::String(value.clone())),
                ("errorCode", s("test")),
                ("extra", s("bad")),
            ]),
            V::Null,
        ]);
        let stage = V::object(vec![
            ("stage", s("validate")),
            (
                "status",
                if i == 24 + n + boundaries.len() - 1 {
                    V::string(&lone)
                } else {
                    s(if r % 3 == 0 { "PASS" } else { "FAIL" })
                },
            ),
            (
                "evidence",
                V::object(vec![
                    ("summary", V::String(value.clone())),
                    ("assertionsExecuted", setting.clone()),
                    (
                        "failures",
                        V::Array(vec![V::object(vec![("reason", V::String(value.clone()))])]),
                    ),
                ]),
            ),
        ]);
        let candidate = V::object(vec![(
            "files",
            V::Array(vec![V::object(vec![
                ("path", s(if r % 2 == 0 { "result.txt" } else { "../test" })),
                ("content", V::String(value.clone())),
            ])]),
        )]);
        let report = V::object(vec![
            (
                "outcome",
                s(if r % 5 == 0 { "BLOCKED" } else { "COMPLETED" }),
            ),
            ("code", V::String(value.clone())),
            ("stages", V::Array(vec![stage])),
            ("candidate", candidate),
        ]);
        let data = V::object(vec![
            ("report", report.clone()),
            ("authorReceipts", author.clone()),
            ("childExitCode", setting.clone()),
        ]);
        let record = V::object(vec![("status", s("ok")), ("verdict", s("OK"))]);
        let url = [
            URL,
            "http://127.0.0.1:65536/v1/chat/completions",
            "bad",
            "http://127.0.0.1:x/v1/chat/completions",
            "http://127.0.0.1:0/v1/chat/completions",
            "http://@127.0.0.1:81/v1/chat/completions",
        ][r % 6];
        let mode = if r % 2 == 0 { "live" } else { "fixture" };
        let major = 20 + (r % 9) as u64;
        let jev = V::object(vec![
            ("plan", s("direct")),
            ("confidence", V::Null),
            ("underspecified", V::Float(0.1)),
            ("jevModel", s("test")),
        ]);
        let route = V::object(vec![
            ("preanalysis", s(if r % 3 == 1 { "local" } else { "jev" })),
            ("jev", jev.clone()),
        ]);
        let mut projection = jev;
        projection.set(
            "requestSha256",
            s(&"a".repeat(if r % 2 == 0 { 64 } else { 10 })),
        );
        projection.set("extra", s("hidden"));
        let mut child = V::object(vec![
            ("childExitCode", V::integer(1)),
            (
                "code",
                s(if r % 7 == 0 { "JEV_PLAN_REFUSED" } else { "ok" }),
            ),
            ("jevPlan", projection),
        ]);
        cases.push(V::Array(vec![
            s("logic"),
            V::String(value.clone()),
            s(program),
            data.clone(),
            s(worker),
            setting.clone(),
            s(url),
            V::integer(major.into()),
            s(mode),
            child.clone(),
            route.clone(),
        ]));
        expected.push(V::Array(vec![
            p::sanitize_text(&value, 200).map_or(V::Null, V::String),
            p::author_evidence(&author),
            V::Array(
                p::acceptance_criteria(checkout::root(), program)
                    .into_iter()
                    .map(V::String)
                    .collect(),
            ),
            p::count(&setting).map_or(V::Null, V::Integer),
            V::Array(p::stage_lines(&report).into_iter().map(V::String).collect()),
            V::Array(
                p::candidate_file_lines(&report)
                    .into_iter()
                    .map(V::String)
                    .collect(),
            ),
            V::Bool(p::preview_run_failed(&data)),
            p::apply_preview_post_verdict(&record, &data),
            V::String(p::preview_post_text(checkout::root(), program, &data)),
            V::String(p::dirty_summary(&value)),
            result(p::endpoint(url), V::string),
            result(p::check_worker_id(checkout::root(), worker), s),
            V::Array(
                p::known_workers(checkout::root(), None)
                    .unwrap()
                    .into_iter()
                    .map(V::string)
                    .collect(),
            ),
            p::lane_defaults(checkout::root(), worker, None).unwrap(),
            result(
                p::model_timeout_s(checkout::root(), worker, Some(&setting)),
                |n| V::integer(n.into()),
            ),
            result(
                p::max_tokens(checkout::root(), worker, Some(&setting)),
                |v| v,
            ),
            result(
                p::request_mode(checkout::root(), worker, Some(&setting)),
                |v| v,
            ),
            result(
                p::response_format(checkout::root(), worker, Some(&setting)),
                |v| v,
            ),
            p::completion_settings(checkout::root(), worker).unwrap(),
            result(p::net_flags(major, mode), |v| {
                V::Array(v.into_iter().map(V::string).collect())
            }),
            result(p::check_child_plan(&mut child, &route), |v| {
                v.map_or(V::Null, s)
            }),
            child,
        ]));
    }
    compare(&cases, expected)
}

#[test]
fn router_residency() {
    let rows = json::loads_with_message(
        r#"[{"id":"plain"},{"id":"a","status":{"value":"loaded"}},
            {"id":"b","status":{"value":"unloaded"}},{"id":"c","status":{"value":"loading"}},
            {"id":"d","status":{}}]"#,
    )
    .unwrap();
    let V::Array(rows) = &rows else {
        unreachable!()
    };
    assert_eq!(
        p::model_ids(rows, false).unwrap(),
        vec![PyStr::from("plain"), PyStr::from("a")]
    );
}

#[test]
// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn probes() {
    let (models, source) = p::detect_models("base", |url| {
        Ok(match url {
            "base/health" => V::Null,
            "base/v1/models" => json::loads_with_message(r#"{"data":[{"id":"demo"}]}"#).unwrap(),
            "base/api/v0/models" => {
                json::loads_with_message(r#"{"data":[{"id":"demo","state":"not-loaded"}]}"#)
                    .unwrap()
            }
            _ => panic!("unexpected path"),
        })
    })
    .unwrap();
    assert_eq!(source, "lm-studio");
    assert!(models.is_empty());

    let (mut seed, n) = l18::fuzz();
    let mut cases = vec![];
    let mut expected = vec![];
    let s = |value: &str| V::string(value);
    for i in 0..17 + n {
        let r = if i < 17 {
            i
        } else {
            l18::next(&mut seed) as usize % 16
        };
        let id = match r {
            1 => s("other"),
            16 => json::loads_with_message(&format!(r#""{}\ud800""#, "x".repeat(199))).unwrap(),
            _ => s("demo"),
        };
        let model = V::object(vec![
            ("id", id),
            ("state", s(if r == 2 { "idle" } else { "loaded" })),
            (
                "loaded_context_length",
                if r == 3 {
                    V::Bool(true)
                } else {
                    V::integer(20)
                },
            ),
        ]);
        let rows = vec![model; if r == 4 { 65 } else { 1 }];
        let catalog = V::object(vec![("data", V::Array(rows.clone()))]);
        let mut replies = V::Object(vec![]);
        if r >= 5 {
            replies.set("/health", V::object(vec![("status", s("ok"))]))
        }
        if r != 7 && r != 8 {
            replies.set("/v1/models", if r == 9 { V::Null } else { catalog.clone() })
        }
        if r != 8 {
            replies.set("/api/v0/models", catalog)
        }
        if r != 10 {
            replies.set(
                "/slots",
                if r == 11 {
                    V::Array(vec![])
                } else {
                    V::Array(vec![V::object(vec![(
                        "is_processing",
                        if r == 12 { V::Null } else { V::Bool(r == 13) },
                    )])])
                },
            )
        }
        let mut trace = vec![];
        let base = p::endpoint(URL).unwrap();
        let mut getter = |url: &str| {
            let path = url.strip_prefix(&base).unwrap();
            trace.push(s(path));
            replies.get(path).cloned().ok_or_else(|| p::PilotError {
                code: "OSERROR",
                message: "offline".into(),
            })
        };
        let status = if r == 5 { 500 } else { 200 };
        let payload = match r {
            0 => "x".repeat(65537),
            1 => "{".into(),
            16 => r#"{"\ud800":"\udfff","id":"\udc80"}"#.into(),
            _ => "{}".into(),
        };
        let get = result(
            p::get(URL, |url, t, cap| {
                assert_eq!((url, t, cap), (URL, 2, 65537));
                Ok((status, payload.as_bytes().to_vec()))
            }),
            |v| v,
        );
        let detect = result(p::detect_models(&base, &mut getter), |(v, src)| {
            V::Array(vec![
                V::Array(v.into_iter().map(V::String).collect()),
                s(src),
            ])
        });
        let ready = result(p::readiness(URL, "demo", getter, || 88.0), |v| v.as_dict());
        expected.push(V::Array(vec![
            get,
            result(p::model_ids(&rows, true), |v| {
                V::Array(v.into_iter().map(V::String).collect())
            }),
            V::Array(
                rows.iter()
                    .map(|row| V::Bool(p::lmstudio_loaded(row, "demo")))
                    .collect(),
            ),
            detect,
            ready,
            V::Array(trace),
            result::<V>(Err(p::redirect_request()), |v| v),
        ]));
        cases.push(V::Array(vec![
            s("probe"),
            s(URL),
            replies,
            V::Array(rows),
            V::integer(status.into()),
            s(&payload),
        ]));
    }
    compare(&cases, expected)
}

#[test]
// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn execution() {
    execution_cases(0..33);
}

#[test]
// fleet_local_pilot.py: def main()
fn missing_model_calls_after_evidence() {
    execution_cases([24, 33]);
}

#[test]
// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn malformed_live_slots() {
    execution_cases([36, 34, 35, 40]);
}

#[test]
// fleet_local_pilot.py: def _verify_stored(store, data)
fn non_object_stored_report() {
    execution_cases([0, 37, 38, 39, 41]);
}

// fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn execution_cases(scenarios: impl IntoIterator<Item = i128>) {
    let tmp = l18::Temp(urandom::mkdtemp("pilot-fixture-").expect("mkdtemp"));
    let mut expected = vec![];
    let mut cases = vec![];
    let s = |value: &str| V::string(value);
    for scenario in scenarios {
        let root = tmp.0.join(scenario.to_string());
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let refused = matches!(scenario, 25 | 26 | 30..=32);
        let store = if refused {
            root.join("report-store")
        } else {
            p::report_store_dir(&root.join("report-store"))
        };
        let path = store.join("report.json");
        let report = V::object(vec![
            ("outcome", s("COMPLETED")),
            ("runId", s("id")),
            ("reportStored", V::Bool(scenario != 10)),
        ]);
        let raw = V::object(vec![
            ("modelCalls", V::integer(0)),
            ("report", report.clone()),
            ("reportStorePath", s(path.to_str().unwrap())),
        ]);
        let child = match scenario {
            6 => String::new(),
            7 => "[]".into(),
            11 => "{}".into(),
            12 => "bad".into(),
            33 => r#"{"report":{"outcome":"BLOCKED"},"reportStored":false,"reportPath":null,"runId":null}"#.into(),
            _ => json::dumps(&raw, json::DUMPS_COMPACT),
        };
        if scenario != 13 && !refused {
            fs::write(
                &path,
                match scenario {
                    14 => "bad".into(),
                    15 => "{}".into(),
                    37 | 41 => "[]".into(),
                    38 => "1".into(),
                    39 => r#""x""#.into(),
                    _ => json::dumps(&report, json::DUMPS_COMPACT),
                },
            )
            .unwrap()
        }
        let mut trace = vec![];
        let mut run = |cmd: p::Command<'_>| {
            let args = cmd.argv;
            trace.push(V::Array(vec![
                V::Array(args.iter().map(V::string).collect()),
                cmd.env,
                V::integer(cmd.timeout_s.into()),
                cmd.input.map_or(V::Null, V::string),
                cmd.cwd.map_or(V::Null, |v| s(v.to_str().unwrap())),
            ]));
            let (code, stdout, stderr) = if args[1] == "--version" {
                (0, if scenario == 2 { "v21.2.3" } else { "v25.1.0" }, "")
            } else if args.iter().any(|a| a == "rev-parse") {
                (
                    if scenario == 3 { 3 } else { 0 },
                    if scenario == 4 { "bad" } else { p::PIN },
                    "failed /path",
                )
            } else if args.iter().any(|a| a == "status") {
                (0, if scenario == 5 { " M file\n?? new" } else { "" }, "")
            } else {
                (i32::from(scenario == 8), child.as_str(), "bad /path")
            };
            Ok(p::Output {
                code,
                stdout: stdout.into(),
                stderr: stderr.into(),
            })
        };
        let env = V::object(vec![("AGIW_NODE", s("node")), ("AGIW_GIT", s("git"))]);
        let mut getter = |uri: &str| {
            if matches!(scenario, 34..=36 | 40) {
                if uri.ends_with("/health") {
                    return Ok(V::object(vec![("status", s("ok"))]));
                }
                if uri.ends_with("/slots") {
                    return Ok(V::Array(match scenario {
                        34 | 40 => vec![V::Null],
                        35 => vec![V::integer(1)],
                        _ => vec![V::object(vec![("is_processing", V::Bool(true))]), V::Null],
                    }));
                }
            }
            Ok(V::object(vec![(
                "data",
                V::Array(vec![V::object(vec![
                    ("id", s("demo")),
                    ("state", s("loaded")),
                    ("loaded_context_length", V::integer(10)),
                ])]),
            )]))
        };
        let mut pilot = p::Pilot {
            checkout: checkout::root(),
            root: &root,
            env: &env,
            windows: false,
            run: &mut run,
            getter: &mut getter,
            clock: &|| 88.0,
            time_ns: &|| 111,
            node_versions: HashMap::new(),
        };
        let options = match scenario {
            25 => json::loads_with_message(r#"{"program":"bad\ud800"}"#).unwrap(),
            26 => json::loads_with_message(r#"{"worker_id":"bad\ud800"}"#).unwrap(),
            27 => json::loads_with_message(r#"{"node":"node-\udcff"}"#).unwrap(),
            28 => json::loads_with_message(r#"{"source":"agent\ud800"}"#).unwrap(),
            29 => V::object(vec![("report_store", V::string(agiw_orchestrator_mcp::json::PyStr::from(root.to_str().unwrap()) + "/reports-" + &std::iter::once(0xdcffu32).collect::<agiw_orchestrator_mcp::json::PyStr>()))]),
            30 => json::loads_with_message(r#"{"worker_id":"bad\ud800","route":{"worker":"bad\ud800","reason":"strict-local","preanalysis":"local"}}"#).unwrap(),
            31 => V::object(vec![("report_store", V::integer(1))]),
            32 => json::loads_with_message(r#"{"report_store":"invalid-\ud800"}"#).unwrap(),
            1 => V::object(vec![("worker_id", s(WORKERS[2]))]),
            16 => V::object(vec![("program", s("bad"))]),
            17 => V::object(vec![("route", V::Object(vec![]))]),
            18 => V::object(vec![("source", s("notion"))]),
            _ => V::Object(vec![]),
        };
        let mut cli = V::Null;
        let value = if matches!(scenario, 19..=24 | 33 | 40 | 41) {
            let args: Vec<_> = match scenario {
                19 => vec!["--help"],
                20 => vec!["--mode", "bad"],
                21 => vec!["--mode", "live"],
                22 => vec!["--endpoint", "bad"],
                23 => vec!["--unknown"],
                33 | 41 => vec![],
                40 => vec!["--mode", "live", "--model", "demo", "--endpoint", URL],
                _ => vec!["--endpoint", URL],
            };
            cli = V::Array(args.iter().map(|v| s(v)).collect());
            let Parsed::Exit {
                code,
                stdout,
                stderr,
            } = p::main(
                &mut pilot,
                &args.into_iter().map(String::from).collect::<Vec<_>>(),
                "pilot",
                Some("80"),
            )
            else {
                unreachable!()
            };
            let file = root.join("evidence/fixture-111.json");
            let written = if file.exists() {
                let body = fs::read_to_string(&file).unwrap();
                fs::remove_file(file).unwrap();
                V::string(body)
            } else {
                V::Null
            };
            V::Array(vec![
                V::integer(code.into()),
                V::string(stdout),
                V::string(stderr),
                written,
            ])
        } else {
            result(
                p::execute(
                    &mut pilot,
                    if matches!(scenario, 9 | 34..=36) {
                        "live"
                    } else {
                        "fixture"
                    },
                    URL,
                    "demo",
                    &options,
                ),
                |v| v,
            )
        };
        if refused {
            assert!(!store.exists());
            assert!(trace.is_empty());
            assert!(!root.join("pilot.lock").exists());
        }
        expected.push(V::Array(vec![value, V::Array(trace)]));
        cases.push(V::Array(vec![
            s("execute"),
            s(root.to_str().unwrap()),
            V::integer(scenario),
            s(URL),
            cli,
            options,
            s(&child),
        ]));
    }
    compare(&cases, expected)
}

// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn assert_attribute_error<T>(case: V, actual: Result<T, p::PilotError>) {
    let oracle = l18::oracle(include_str!("fleet_local_pilot.pyfragment"), &[case]);
    assert_eq!(oracle, [result(actual, |_| V::Null)]);
}

#[test]
// fleet_local_pilot.py: def _verify_stored(store, data)
fn stored_list_has_no_get() {
    let tmp = l18::Temp(urandom::mkdtemp("pilot-report-").expect("mkdtemp"));
    let store = tmp.0.canonicalize().unwrap();
    let path = store.join("report.json");
    fs::write(&path, "[]").unwrap();
    let data = V::object(vec![
        ("report", V::object(vec![("reportStored", V::Bool(true))])),
        ("reportStorePath", V::string(path.to_str().unwrap())),
    ]);
    assert_attribute_error(
        V::Array(vec![
            V::string("stored"),
            V::string(store.to_str().unwrap()),
            data.clone(),
        ]),
        p::verify_stored(&store, &data),
    );
}

#[test]
// fleet_local_pilot.py: def readiness(url, model, getter=get)
fn null_slot_has_no_get() {
    let s = |value: &str| V::string(value);
    let replies = V::object(vec![
        ("/health", V::object(vec![("status", s("ok"))])),
        (
            "/v1/models",
            V::object(vec![(
                "data",
                V::Array(vec![V::object(vec![("id", s("demo"))])]),
            )]),
        ),
        ("/slots", V::Array(vec![V::Null])),
    ]);
    let base = p::endpoint(URL).unwrap();
    let getter = |url: &str| {
        Ok(replies
            .get(url.strip_prefix(&base).unwrap())
            .unwrap()
            .clone())
    };
    assert_attribute_error(
        V::Array(vec![s("slots"), s(URL), replies.clone()]),
        p::readiness(URL, "demo", getter, || 88.0),
    );
}

#[test]
// fleet_local_pilot.py: def _acceptance_criteria(program)
fn deep_program_manifest() {
    let dir = l18::Temp(urandom::mkdtemp("pilot-tasks-").expect("mkdtemp"));
    let path = dir.0.join("program-tasks.json");
    for input in recursion::documents() {
        fs::write(&path, &input).unwrap();
        let cases = ["", "demo"].map(|program| {
            V::Array(vec![
                V::string("criteria"),
                V::string(dir.0.to_str().unwrap()),
                V::string(program),
            ])
        });
        let expected = l18::oracle(include_str!("fleet_local_pilot.pyfragment"), &cases);
        assert!(p::acceptance_criteria_at("", &path).is_empty());
        let error = recursion::exception(|| {
            p::acceptance_criteria_at("demo", &path);
        });
        assert_eq!(expected, [V::Array(vec![]), V::Array(error.into())]);
        assert_eq!(fs::read_to_string(&path).unwrap(), input);
    }
}

#[test]
// fleet_local_pilot.py: def clean_env()
fn pilot_tools_and_paths() {
    let dir = l18::Temp(urandom::mkdtemp("pilot-paths-").expect("mkdtemp"));
    let root = dir.0.to_str().unwrap();
    let path = agiw_orchestrator_mcp::python_str::fsdecode(dir.0.join("missing-").as_os_str());
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for point in [0xdcff, 0xd800] {
        let suffix = std::iter::once(point).collect::<json::PyStr>();
        let data = V::object(vec![
            ("report", V::object(vec![("reportStored", V::Bool(true))])),
            ("reportStorePath", V::string(path.clone() + &suffix)),
        ]);
        let env = V::object(vec![
            (
                "AGIW_NODE",
                V::string(json::PyStr::from(r"C:\node-") + &suffix + r"\node"),
            ),
            (
                "AGIW_GIT",
                V::string(json::PyStr::from(r"C:\git-") + &suffix + r"\git"),
            ),
            (
                "SYSTEMROOT",
                V::string(json::PyStr::from(r"C:\system-") + &suffix),
            ),
            ("PATH", V::string(root)),
        ]);
        expected.push(V::Array(vec![
            result(p::node_binary(&env, true), V::string),
            result(p::git_binary(&env), V::string),
            p::clean_env(&dir.0, &env, true),
            p::verify_stored(&dir.0, &data)
                .unwrap()
                .map_or(V::Null, V::string),
        ]));
        cases.push(V::Array(vec![V::string(root), env, data]));
    }
    assert_eq!(
        expected,
        l18::oracle(include_str!("fleet_pilot_tools.pyfragment"), &cases)
    );
}

#[test]
// agiw/fleet_local_pilot.py: def execute(mode, url, model, **kwargs)
fn pilot_spawn_error_path() {
    let root = l18::Temp(urandom::mkdtemp("pilot-spawn-").unwrap());
    let missing = root.0.join("missing");
    let mut cases = vec![];
    let mut expected = vec![];
    for (cwd, program) in [
        (&root.0, "missing-program"),
        (&missing, "/bin/true"),
        (&missing, "/usr/bin/true"),
    ] {
        for input in [None, Some("{}".to_string())] {
            cases.push(V::Array(vec![
                V::string("spawn"),
                V::string(program),
                V::string(cwd.to_str().unwrap()),
                input.as_deref().map_or(V::Null, V::string),
            ]));
            let err = agiw_orchestrator_mcp::tool_programs::run_pilot(p::Command {
                argv: vec![program.into()],
                env: V::Object(vec![]),
                cwd: Some(cwd),
                timeout_s: 10,
                input,
            })
            .err()
            .expect("spawn error");
            expected.push(V::Array(vec![V::string(err.code), V::string(err.message)]));
        }
    }
    compare(&cases, expected);
}
