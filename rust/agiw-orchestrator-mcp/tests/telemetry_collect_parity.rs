pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{at, s};
use agiw_orchestrator_mcp::inference_collect::{Outcome, ProbeError};
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::live_feed::Sources;
use agiw_orchestrator_mcp::live_feed_sources::{LiveFeedSources, Probes};
use agiw_orchestrator_mcp::nisi_v02::collect_nisi_v02;
use agiw_orchestrator_mcp::sha256::hexdigest;
use agiw_orchestrator_mcp::telemetry_collect::{Collector, Readers};
use agiw_orchestrator_mcp::telemetry_inventory::API_PORT;
use agiw_orchestrator_mcp::telemetry_inventory_collect::FetchError;
use agiw_orchestrator_mcp::telemetry_live::{
    CommandOutcome, CommandSpec, RouterRecordCache, TelemetryRoots,
};
use agiw_orchestrator_mcp::telemetry_online_code_mode::online_code_mode;
use agiw_orchestrator_mcp::telemetry_pipeline::pipeline;
use agiw_orchestrator_mcp::telemetry_records::TelemetryError;
use agiw_orchestrator_mcp::telemetry_router_listed::LastRouterObservation;
use agiw_orchestrator_mcp::telemetry_router_observation::ObservationContext;
use agiw_orchestrator_mcp::telemetry_windows_worker::{windows_worker_projection, worker_cache};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use suite_oracle::{corpus, Oracle};

const NOW: f64 = 1_700_000_010.125;
const ROUTER_AT: f64 = NOW + 0.25;
const FRAGMENT: &str = include_str!("telemetry_collect.pyfragment");

#[derive(Clone)]
struct Script {
    case: Arc<Value>,
    calls: Arc<Mutex<Vec<Value>>>,
}

// telemetry.py: def collect_snapshot()
fn fixture(home: &Path, name: &str, contents: &str, mode: u32) {
    let file = home.join(name);
    let parent = file.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&file, contents).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
}

// telemetry.py: def _canary(now)
fn ledger() -> String {
    let mut body = Value::object(vec![
        ("schema", Value::integer(1)),
        ("config", Value::object(vec![])),
        ("configHash", s(hexdigest(b"{}"))),
        ("enabled", Bool(true)),
        (
            "events",
            Value::object(vec![(
                "one",
                Value::object(vec![
                    ("eventId", s("one")),
                    ("state", s("READY")),
                    ("createdAt", Value::integer(1_700_000_000)),
                ]),
            )]),
        ),
    ]);
    let digest = hexdigest(json::dumps(&body, json::DUMPS_COMPACT_SORTED).as_bytes());
    body.set("integrityHash", s(digest));
    json::dumps(&body, json::DUMPS_COMPACT)
}

// telemetry.py: def collect_snapshot()
fn fixtures(home: &Path, flags: &[&str]) -> TelemetryRoots {
    let router_root = home.join(".local/state/codemode-router");
    fixture(home, "bin/lms", "", 0o700);
    fixture(
        home,
        "bin/afm",
        "",
        if flags.contains(&"afm") { 0o600 } else { 0o700 },
    );
    fixture(&router_root, "owner.lock", "", 0o600);
    fixture(&router_root, "checkpoints/empty", "", 0o600);
    let archive = r#"{"finishedUnix":1699999940,"stages":{"intake":{"status":"JUDGED","kind":"chami.intake.typesafe.v1","model":"alpha"}}}"#;
    fixture(
        &router_root,
        "archive/one.json",
        if flags.contains(&"archive") {
            "!"
        } else {
            archive
        },
        0o600,
    );
    let active = router_root.join("active");
    if flags.contains(&"router") {
        fs::write(&active, "").unwrap();
    } else if active.exists() {
        fs::remove_file(active).unwrap();
    }
    let receipt = r#"{"schemaVersion":1,"status":"PREFLIGHT_COMPLETED","observedAtUnix":1700000000,"source":"online-code-mode","client":null,"chatId":null}"#;
    fixture(
        home,
        ".local/state/codemode-launcher/readiness.json",
        if flags.contains(&"readiness") {
            "{}"
        } else {
            receipt
        },
        0o600,
    );
    let mode = r#"{"kind":"codemode.online-mode.v1","schemaVersion":1,"state":"on","grantedAtUnix":1700000000,"expiresAtUnix":1700000600,"grantedBy":"codex"}"#;
    fixture(
        home,
        ".local/state/codemode-online/mode.json",
        if flags.contains(&"badMode") {
            "null"
        } else {
            mode
        },
        0o600,
    );
    let journal = r#"{"v":1,"event":"enqueued","id":"mac-00000000000000000001","unix":1700000000.0,"model":"alpha","pid":42,"timeout":60}
"#;
    fixture(
        home,
        ".local/state/chami-dispatch/jobs.jsonl",
        if flags.contains(&"badJournal") {
            "!\n"
        } else {
            journal
        },
        0o600,
    );
    let state = if flags.contains(&"canary") {
        "{}".into()
    } else {
        ledger()
    };
    fixture(home, ".local/state/nisi-canary/state.json", &state, 0o600);
    TelemetryRoots {
        home: home.into(),
        current_dir: home.into(),
        default_search_path: home.into(),
        router_root,
        router_script: home.join(".codex/skills/local-llm-orchestrator/scripts/pipeline_router.py"),
        system_applications: home.join("Applications"),
        uid: home.metadata().unwrap().uid(),
    }
}

// telemetry.py: def _peers_or_error(sampled)
fn feeds(flags: &[&str]) -> Value {
    if flags.contains(&"badPeer") {
        return Array(vec![Value::object(vec![("source", Null)])]);
    }
    if flags.contains(&"empty") {
        return Array(vec![]);
    }
    let feed = Value::object(vec![
        ("ageSeconds", Float(1.0)),
        ("health", s("ok")),
        ("modelsComplete", Bool(true)),
        (
            "models",
            Array(vec![Value::object(vec![
                ("loadedState", s("loaded")),
                ("activity", s("idle")),
            ])]),
        ),
    ]);
    let state = if flags.contains(&"recorded") {
        "recorded"
    } else {
        "live"
    };
    let source = Value::object(vec![
        ("id", s("windows-telemetry")),
        ("host", s("windows")),
        ("platform", s("windows")),
        ("state", s(state)),
        ("trust", s("authenticated")),
    ]);
    let mut stale = source.clone();
    stale.set("state", s("unavailable"));
    stale.set("node", s("stale"));
    Array(vec![
        Value::object(vec![("feed", Null), ("source", stale)]),
        Value::object(vec![("feed", feed), ("source", source)]),
    ])
}

// telemetry.py: def collect_snapshot()
fn answers(flags: &[&str], api_count: usize, cli_count: usize) -> Value {
    let has = |name: &str| flags.contains(&name);
    let mut cache = worker_cache();
    cache.set("checkedMonotonic", Float(0.75));
    cache.set("probeRunning", Bool(true));
    cache.set("probeError", Bool(has("worker")));
    if !has("worker") {
        cache.set("heartbeatUnix", Float(NOW - 0.5));
        cache.set("modelsAdvertised", Array(vec![s("alpha")]));
        cache.set("modelCount", Value::integer(1));
    }
    let mut api = Vec::new();
    for i in 0..api_count {
        let id = s(format!("m{i}"));
        api.push(Value::object(vec![
            ("key", id.clone()),
            (
                "loaded_instances",
                Array(vec![Value::object(vec![("id", id)])]),
            ),
        ]));
    }
    if has("badApi") {
        api.push(Null);
    }
    let mut cli = Vec::new();
    for i in 0..cli_count {
        let id = if has("distinct") {
            s(format!("instance{i}"))
        } else {
            s(format!("m{i}"))
        };
        let model = if has("collision") && i == 0 {
            s("other")
        } else {
            id.clone()
        };
        cli.push(Value::object(vec![
            ("identifier", id),
            ("modelKey", model),
            ("status", s(if i == 0 { "busy" } else { "idle" })),
        ]));
    }
    if has("badCli") {
        cli.push(Value::object(vec![("id", s("not an id"))]));
    }
    let status = Value::object(vec![
        (
            "port",
            if has("badStatus") {
                Null
            } else {
                Value::integer(API_PORT)
            },
        ),
        ("running", Bool(!has("stopped"))),
    ]);
    let env = if has("badEnv") {
        s("0")
    } else if has("configured") {
        s(API_PORT.to_string())
    } else {
        Null
    };
    Value::object(vec![
        (
            "flags",
            Value::object(flags.iter().map(|&key| (key, Bool(true))).collect()),
        ),
        ("repeat", Bool(false)),
        ("now", Float(NOW)),
        ("routerAt", Float(ROUTER_AT)),
        ("cache", cache),
        ("feeds", feeds(flags)),
        ("env", env),
        ("status", status),
        (
            "api",
            if has("badPayload") {
                Array(vec![])
            } else {
                Value::object(vec![("models", Array(api))])
            },
        ),
        ("cli", if has("badList") { Null } else { Array(cli) }),
    ])
}

impl Script {
    // telemetry.py: def collect_snapshot()
    fn has(&self, name: &str) -> bool {
        at(&self.case, "flags").contains_key(name)
    }

    // telemetry.py: def collect_snapshot()
    fn trace(&self, name: &str) -> usize {
        let mut calls = self.calls.lock().expect("script calls");
        calls.push(s(name));
        calls.iter().filter(|v| v.as_str() == Some(name)).count()
    }

    // telemetry.py: def collect_snapshot()
    fn check(&self, name: &str) -> Outcome<()> {
        self.trace(name);
        if self.has(name) {
            return Err(ProbeError {
                code: "OSERROR",
                message: name.into(),
            });
        }
        Ok(())
    }

    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn run(&self, spec: &CommandSpec) -> CommandOutcome {
        if spec.arguments.first().is_some_and(|arg| arg == "/bin/ps") {
            assert_eq!(spec.arguments, ["/bin/ps", "-axo", "uid=,comm=", "-ww"]);
            // The Python snapshot fixture replaces _bounded_lms_json above this check.
            return CommandOutcome::Exited {
                code: Some(0),
                stdout: format!("{} llmster\n", agiw_posix_sys::getuid()).into_bytes(),
            };
        }
        let key = match spec.arguments[1].as_str() {
            "server" => "status",
            "ps" => "cli",
            "-nP" => "listener",
            _ => panic!("unexpected command"),
        };
        let count = self.trace(key);
        if self.has(key) {
            return CommandOutcome::ReadFailed(TelemetryError("OSERROR"));
        }
        if key == "status" && self.has("missing") {
            return CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR"));
        }
        if key == "cli" && self.has("cliTimeout") {
            return CommandOutcome::TimedOut;
        }
        let stdout = if key == "listener" {
            let pid = if count == 2 && self.has("changed") {
                12
            } else {
                11
            };
            format!("p{pid}\nn*:{API_PORT}\n")
        } else {
            json::dumps(at(&self.case, key), json::DUMPS_COMPACT)
        };
        CommandOutcome::Exited {
            code: Some(0),
            stdout: stdout.into_bytes(),
        }
    }

    // telemetry.py: def _bounded_http(endpoint=None)
    fn http(&self, port: u16) -> Result<Value, FetchError> {
        assert_eq!(i128::from(port), API_PORT);
        self.trace("http");
        for (key, error) in [
            ("http", FetchError::Os),
            ("timeout", FetchError::Timeout),
            ("refused", FetchError::Refused),
            ("nonJson", FetchError::NonJson),
            ("oversize", FetchError::Oversize),
            ("invalid", FetchError::Other),
        ] {
            if self.has(key) {
                return Err(error);
            }
        }
        Ok(at(&self.case, "api").clone())
    }

    // telemetry.py: def collect_snapshot()
    fn readers(&self, roots: TelemetryRoots) -> Readers {
        let wall = self.clone();
        let path = self.clone();
        let env = self.clone();
        let run = self.clone();
        let executable = self.clone();
        let http = self.clone();
        let worker = self.clone();
        let headless = self.clone();
        let peers = self.clone();
        let jobs = self.clone();
        let nisi = self.clone();
        let home = roots.home.clone();
        let bin = home.join("bin").into_os_string();
        let app = roots
            .system_applications
            .join("LM Studio.app/Contents/MacOS/LM Studio");
        Readers {
            roots,
            wall: Box::new(move || {
                if wall.trace("wall") == 1 {
                    NOW
                } else {
                    ROUTER_AT
                }
            }),
            monotonic: Box::new(|| 0.75),
            path: Box::new(move || {
                path.trace("path");
                Some(if path.has("noPath") {
                    Default::default()
                } else {
                    bin.clone()
                })
            }),
            port_env: Box::new(move || {
                env.trace("env");
                at(&env.case, "env").as_str().map(str::to_owned)
            }),
            run: Box::new(move |spec| run.run(spec)),
            executable: Box::new(move |_| {
                executable.trace("executable");
                (!executable.has("noExecutable")).then(|| app.clone())
            }),
            http: Box::new(move |port| http.http(port)),
            worker: Box::new(move |now| {
                worker.trace("worker");
                windows_worker_projection(at(&worker.case, "cache"), false, now)
            }),
            headless: Box::new(move |live, now| {
                headless.check("headless")?;
                live.windows_headless(now)
            }),
            peers: Box::new(move |now| {
                assert_eq!(now, NOW);
                peers.check("peers")?;
                let Array(feeds) = at(&peers.case, "feeds") else {
                    unreachable!()
                };
                Ok(feeds.clone())
            }),
            jobs: Box::new(move |live, now| {
                jobs.check("jobs")?;
                live.windows_jobs(now)
            }),
            nisi: Box::new(move |now| {
                nisi.check("nisi")?;
                let (mut pins, mut source) = collect_nisi_v02(now, &home).unwrap();
                if !nisi.has("unverified") {
                    pins.set("runtimeIntegrity", s("VERIFIED"));
                    pins.set("hostBinding", s("VERIFIED"));
                    source.set("state", s("recorded"));
                    source.set("ageSeconds", Float(0.0));
                }
                Ok((pins, source))
            }),
        }
    }

    // telemetry.py: def collect_snapshot()
    fn live(&self, roots: TelemetryRoots) -> LiveFeedSources {
        let wall = self.clone();
        let pipe = self.clone();
        let mode = self.clone();
        let pipe_roots = roots.clone();
        let mode_roots = roots.clone();
        let probes = Probes {
            wall: Box::new(move || {
                wall.trace("wall");
                ROUTER_AT
            }),
            monotonic: Box::new(|| 0.75),
            alive: Box::new(|_| false),
            runner: Box::new(|_| CommandOutcome::TimedOut),
            reader_blocked: Box::new(|_| true),
        };
        LiveFeedSources::with_probes(
            roots,
            probes,
            Box::new(move |stamp, router| {
                pipe.check("pipeline")?;
                assert_eq!(stamp, &Float(ROUTER_AT));
                assert_eq!(at(router, "observedAt"), stamp);
                let (mut row, source) = project(&pipe_roots, |context| {
                    pipeline(context, &pipe_roots.home, ROUTER_AT, Some(router))
                })
                .unwrap();
                if pipe.has("live") {
                    row.set("runId", s("run"));
                    row.set("status", s("unresolved"));
                    row.set("pendingMarkerAttributedTo", s("run"));
                    row.set(
                        "steps",
                        Array(vec![Value::object(vec![("state", s("blocked"))])]),
                    );
                }
                Ok((row, source))
            }),
            Box::new(move |stamp, observed, router| {
                mode.check("mode")?;
                assert_eq!(stamp, &Float(NOW));
                assert_eq!(at(router, "observedAt"), &Float(ROUTER_AT));
                let mut row = project(&mode_roots, |context| {
                    online_code_mode(
                        context,
                        &mode_roots.home,
                        NOW,
                        observed.as_str().unwrap(),
                        Some(router),
                    )
                })
                .unwrap();
                if mode.has("live") {
                    row.set("state", s("processing"));
                    row.set("routeId", s("run"));
                }
                Ok(row)
            }),
        )
    }
}

type Runner = fn(&CommandSpec) -> CommandOutcome;

// telemetry.py: def observe_router(now)
fn project<T>(
    roots: &TelemetryRoots,
    apply: impl FnOnce(&mut ObservationContext<'_, Runner>) -> T,
) -> T {
    let mut runner: Runner = |_| CommandOutcome::TimedOut;
    apply(&mut ObservationContext {
        runner: &mut runner,
        root: &roots.router_root,
        router_script: roots.router_script.to_str().unwrap(),
        uid: roots.uid,
        active_path: &roots.router_root.join("active.json"),
        reader_blocked: true,
        monitor_holds: false,
        cache: &mut RouterRecordCache::default(),
        sleeper: &mut |_| {},
        last: &LastRouterObservation::new(),
    })
}

// telemetry.py: def collect_snapshot()
fn compare(oracle: &mut Oracle, flags: &[&str], api_count: usize, cli_count: usize) {
    let roots = fixtures(&oracle.home, flags);
    let mut case = answers(flags, api_count, cli_count);
    let script = Script {
        case: Arc::new(case.clone()),
        calls: Arc::default(),
    };
    let mut live = script.live(roots.clone());
    let sampler = Collector::new(script.readers(roots)).into_sampler();
    for repeat in [false, true] {
        case.set("repeat", Bool(repeat));
        let expected = oracle.ask(&case);
        let actual = sampler(&mut live).unwrap_or_else(|error| {
            Value::object(vec![
                ("error", s(error.code)),
                ("message", s(error.message)),
            ])
        });
        let last = live.last_router_observation();
        let calls = std::mem::take(&mut *script.calls.lock().expect("script calls"));
        assert_eq!(
            Array(vec![actual, last, Array(calls)]),
            expected,
            "{flags:?}, repeat={repeat}"
        );
        if !flags.contains(&"missing") && !flags.contains(&"noPath") && !flags.is_empty() {
            break;
        }
    }
}

#[test]
// telemetry.py: def collect_snapshot()
fn snapshot_parity() {
    let mut oracle = Oracle::new(FRAGMENT);
    compare(&mut oracle, &[], 2, 2);
    for flag in [
        "noPath",
        "missing",
        "status",
        "badStatus",
        "stopped",
        "badEnv",
        "configured",
        "listener",
        "changed",
        "noExecutable",
        "http",
        "timeout",
        "refused",
        "nonJson",
        "oversize",
        "invalid",
        "badPayload",
        "badApi",
        "cli",
        "cliTimeout",
        "badList",
        "badCli",
        "collision",
        "afm",
        "router",
        "readiness",
        "pipeline",
        "mode",
        "live",
        "worker",
        "headless",
        "badMode",
        "peers",
        "badPeer",
        "empty",
        "recorded",
        "jobs",
        "badJournal",
        "canary",
        "nisi",
        "unverified",
        "archive",
    ] {
        compare(&mut oracle, &[flag], 2, 2);
    }
    compare(&mut oracle, &["distinct"], 128, 128);
    compare(&mut oracle, &["distinct"], 256, 1);
    compare(&mut oracle, &["distinct"], 256, 256);
    compare(&mut oracle, &["distinct"], 257, 2);
    compare(&mut oracle, &["distinct"], 2, 257);
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        let mut flags = Vec::new();
        for group in [
            &["badStatus", "stopped", "configured", "badEnv", "listener"][..],
            &["nonJson", "refused", "badApi", "timeout", "changed"],
            &["cli", "badCli", "cliTimeout", "collision", "distinct"],
            &["afm", "readiness", "archive", "router", "live"],
            &["headless", "worker", "peers", "empty", "recorded"],
            &["nisi", "unverified", "badJournal", "jobs", "canary"],
        ] {
            if rng.below(2) != 0 {
                flags.push(*rng.choice(group));
            }
        }
        compare(&mut oracle, &flags, rng.below(9), rng.below(9));
    }
}
