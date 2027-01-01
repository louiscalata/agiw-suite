pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{get, s};
use agiw_orchestrator_mcp::inference_collect::{iso, ProbeError};
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::live_feed::{LiveFeed, Sources};
use agiw_orchestrator_mcp::live_feed_sources::{LiveFeedSources, OverlayActivity, Probes};
use agiw_orchestrator_mcp::server::router_run_inventory;
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, TelemetryRoots};
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, UNIX_EPOCH};
use suite_oracle::{corpus, Oracle};

const FRAGMENT: &str = include_str!("live_feed_sources.pyfragment");
const NOW: f64 = 1_700_000_010.0;
const PAIR_LOG: &str =
    "Library/Application Support/Nvidia Corporation/Personal AI Router/logs/nvpair.jsonl";
const ENTRY: &str =
    r#"{"time":"2023-11-14T22:13:20Z","message":"discovery:nodes-changed","data":[]}"#;
const JOBS: &str = ".local/state/chami-dispatch/jobs.jsonl";
const SWITCH: &str = ".local/state/codemode-online/mode.json";
const ACTIVE: &str = ".local/state/codemode-router/active/run.json";
const JOURNAL: &str = r#"{"v":1,"event":"enqueued","id":"mac-00000000000000000001","unix":1700000000.0,"model":"m","pid":42,"timeout":60}
{"v":1,"event":"enqueued","id":"mac-00000000000000000002","unix":1700000001.0,"model":"m","pid":43,"timeout":60}
"#;

// live_feed.py: def _paths()
fn roots(home: &Path) -> TelemetryRoots {
    TelemetryRoots {
        home: home.into(),
        current_dir: home.into(),
        default_search_path: home.into(),
        router_root: home.join(".local/state/codemode-router"),
        router_script: home.join(".codex/skills/local-llm-orchestrator/scripts/pipeline_router.py"),
        system_applications: home.join("Applications"),
        uid: home.metadata().unwrap().uid(),
    }
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn probes(wall: f64) -> Probes {
    Probes {
        wall: Box::new(move || wall),
        monotonic: Box::new(|| 0.0),
        alive: Box::new(|pid| pid == Some(42)),
        runner: Box::new(|_| CommandOutcome::TimedOut),
        reader_blocked: Box::new(|_| true),
    }
}

// live_feed.py: def _paths()
fn write(path: &Path, content: &str, mode: u32) {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    fs::set_permissions(parent, Permissions::from_mode(0o700)).unwrap();
    fs::write(path, content).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
}

// telemetry.py: def observe_router(now)
fn journal(home: &Path) -> File {
    let root = roots(home).router_root;
    for name in ["archive", "checkpoints"] {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }
    write(&root.join("owner.lock"), "", 0o600);
    let path = root.join("locks/run.lock");
    write(&path, "", 0o600);
    let lock = File::options().read(true).write(true).open(path).unwrap();
    lock.try_lock().unwrap();
    let info = lock.metadata().unwrap();
    let mut run = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", s("run")),
        ("inputSha256", s("a".repeat(64))),
        ("sequence", Value::integer(1)),
        ("stage", s("validation")),
    ]);
    let mut checkpoint = run.clone();
    checkpoint.set("recordedUnix", Float(NOW - 1.0));
    checkpoint.set(
        "evidence",
        Value::object(vec![("recoveryRequired", Bool(true))]),
    );
    run.set("checkpoint", checkpoint);
    run.set("startedUnix", Float(NOW - 10.0));
    run.set(
        "runLock",
        Value::object(vec![
            ("dev", Value::integer(info.dev().into())),
            ("ino", Value::integer(info.ino().into())),
        ]),
    );
    write(
        &home.join(ACTIVE),
        &json::dumps(&run, json::DUMPS_COMPACT),
        0o600,
    );
    lock
}

// telemetry.py: def _windows_headless(now)
fn switch(expires: f64, client: &str) -> String {
    let mode = Value::object(vec![
        ("kind", s("codemode.online-mode.v1")),
        ("schemaVersion", Value::integer(1)),
        ("state", s("on")),
        ("grantedAtUnix", Float(NOW - 10.0)),
        ("expiresAtUnix", Float(expires)),
        ("grantedBy", s(client)),
    ]);
    json::dumps(&mode, json::DUMPS_COMPACT)
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn same(actual: &Value, expected: &Value) {
    assert_eq!(
        json::dumps(actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(expected, json::DUMPS_COMPACT_SORTED)
    );
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn check(oracle: &mut Oracle, now: f64, wall: f64) -> Value {
    let snapshot = Value::object(vec![
        ("sampledAt", Float(now - 2.5)),
        (
            "pair",
            Value::object(vec![
                ("state", s("up")),
                (
                    "nodes",
                    Array(vec![Value::object(vec![(
                        "pairClaimLoadedCount",
                        Value::integer(2),
                    )])]),
                ),
            ]),
        ),
        ("windowsWorker", Value::object(vec![])),
        (
            "sources",
            Array(
                [
                    "other",
                    "nvidia-pair",
                    "windows-jobs",
                    "pipeline-router",
                    "router-active",
                ]
                .into_iter()
                .map(|id| Value::object(vec![("id", s(id)), ("ageSeconds", Float(2.0))]))
                .collect(),
            ),
        ),
    ]);
    let evidence = Value::object(vec![
        ("complete", Bool(true)),
        ("observedAt", Float(now)),
        (
            "counts",
            Value::object(vec![
                ("running", Value::integer(1)),
                ("queued", Value::integer(0)),
                ("unresolved", Value::integer(0)),
            ]),
        ),
    ]);
    let groups = ["router", "jobs", "headless"];
    let blocked = wall <= now;
    let expected = oracle.ask(&Value::object(vec![
        ("now", Float(now)),
        ("wall", Float(wall)),
        ("clock", Float(0.0)),
        ("snapshot", snapshot.clone()),
        ("evidence", evidence.clone()),
        ("groups", Array(groups.map(s).into())),
        ("blocked", Bool(blocked)),
    ]));
    let value = |key: &str| expected.get(key).unwrap().clone();
    let router = value("router");
    let pipeline = value("pipeline");
    let source = value("source");
    let mode = value("mode");
    let observed = value("observed");
    let mode_router = router.clone();
    let checks = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::clone(&checks);
    let runs = Arc::clone(&checks);
    let mut probes = probes(wall);
    probes.reader_blocked = Box::new(move |_| {
        calls.lock().unwrap().push(s("blocked"));
        blocked
    });
    probes.runner = Box::new(move |_| {
        runs.lock().unwrap().push(s("command"));
        CommandOutcome::Exited {
            code: Some(0),
            stdout: vec![],
        }
    });
    let mut readers = LiveFeedSources::with_probes(
        roots(&oracle.home),
        probes,
        Box::new(move |stamp, observation| {
            assert_eq!(stamp, &Float(now));
            same(observation, &router);
            Ok((pipeline.clone(), source.clone()))
        }),
        Box::new(move |stamp, iso_stamp, observation| {
            assert_eq!(stamp, &Float(now));
            assert_eq!(iso_stamp, &observed);
            same(observation, &mode_router);
            Ok(mode.clone())
        }),
    );
    let feed = LiveFeed::from_home(&oracle.home);
    let stamp = Float(now);
    let cold = feed
        .overlay(&snapshot, &[], Some(&stamp), &mut readers)
        .unwrap();
    same(&cold, &value("cold"));
    let fresh = readers
        .pair_snapshot(&Float(now - 1.0), true)
        .unwrap()
        .unwrap();
    same(&fresh, &value("fresh"));
    let pair = readers.pair_snapshot(&stamp, false).unwrap().unwrap();
    same(&pair, &value("pair"));
    same(&readers.pair_source(&pair).unwrap().unwrap(), &value("row"));
    let (jobs, row) = readers.windows_jobs(&stamp).unwrap();
    same(&Array(vec![jobs, row]), &value("jobs"));
    same(
        &readers.windows_headless(&stamp).unwrap(),
        &value("headless"),
    );
    let router = readers.observe_router(&stamp).unwrap();
    same(&router, &value("router"));
    same(&readers.last_router_observation(), &value("last"));
    let (mut pipeline, mut source) = readers.pipeline(&stamp, &router).unwrap();
    let mut mode = readers
        .online_code_mode(&stamp, &iso(&stamp).unwrap(), &router)
        .unwrap();
    same(&pipeline, &value("pipeline"));
    same(&source, &value("source"));
    same(&mode, &value("mode"));
    readers
        .mark_live_route(&mut pipeline, &mut source, &mut mode)
        .unwrap();
    same(&Array(vec![pipeline, source, mode]), &value("marked"));
    same(
        &readers.collect_activity(Some(&evidence)).unwrap(),
        &value("activity"),
    );
    let overlay = feed
        .overlay(
            &snapshot,
            &groups.map(String::from),
            Some(&stamp),
            &mut readers,
        )
        .unwrap();
    same(&overlay, &value("overlay"));
    same(&Array(checks.lock().unwrap().clone()), &value("checks"));
    overlay
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn all_sources_and_overlay_share_one_home() {
    let mut oracle = Oracle::new(FRAGMENT);
    let home = oracle.home.clone();
    check(&mut oracle, NOW, NOW);
    let lock = journal(&home);
    write(&home.join(JOBS), JOURNAL, 0o600);
    write(&home.join(SWITCH), &switch(NOW + 30.5, "client"), 0o600);
    write(&home.join(PAIR_LOG), ENTRY, 0o600);
    let live = check(&mut oracle, NOW, NOW + 0.25);
    assert_eq!(get(get(&live, "pipeline"), "status"), &s("running"));
    check(&mut oracle, NOW, NOW);
    check(&mut oracle, NOW, NOW + 3.5);
    check(&mut oracle, NOW, NOW + 5.5);
    drop(lock);
    check(&mut oracle, NOW, NOW);
    for name in [JOBS, SWITCH, ACTIVE, PAIR_LOG] {
        fs::set_permissions(home.join(name), Permissions::from_mode(0o644)).unwrap();
    }
    check(&mut oracle, NOW, NOW);
    for name in [
        JOBS,
        SWITCH,
        ACTIVE,
        PAIR_LOG,
        ".local/state/codemode-router/archive/bad.json",
    ] {
        write(&home.join(name), "{broken", 0o600);
    }
    check(&mut oracle, NOW, NOW);
    fs::set_permissions(
        roots(&home).router_root.join("active"),
        Permissions::from_mode(0o755),
    )
    .unwrap();
    check(&mut oracle, NOW, NOW);
}

#[test]
// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn overlay_and_full_activity_use_distinct_clocks() {
    let mut oracle = Oracle::new(FRAGMENT);
    let home = oracle.home.clone();
    let _lock = journal(&home);
    let receipts = home.join(".local/state/inference-monitor/receipts");
    fs::create_dir_all(&receipts).unwrap();
    fs::set_permissions(receipts, Permissions::from_mode(0o700)).unwrap();
    let now = Float(NOW);
    let snapshot = Value::object(vec![
        ("sampledAt", Float(NOW - 0.4)),
        (
            "sources",
            Array(vec![Value::object(vec![
                ("id", s("pipeline-router")),
                ("state", s("stale")),
                ("ageSeconds", Value::integer(40)),
            ])]),
        ),
    ]);
    let mut check = |offset: f64, state: &str, rows: Vec<Value>| {
        let wall = NOW + offset;
        let pipeline = Value::object(vec![
            ("pipelinesComplete", Bool(true)),
            ("pipelines", Array(rows)),
        ]);
        let source = Value::object(vec![
            ("id", s("pipeline-router")),
            ("state", s(state)),
            ("observationAgeSeconds", Float(0.0)),
        ]);
        let data = Value::object(vec![
            ("pipeline", pipeline.clone()),
            ("sources", Array(vec![source.clone()])),
        ]);
        let expected = oracle.ask(&Value::object(vec![
            ("now", now.clone()),
            ("wall", Float(wall)),
            ("blocked", Bool(true)),
            ("inventoryData", data.clone()),
        ]));
        // Both cache lookups read the wall. Only the full sample should read it for sampledAt.
        let calls = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&calls);
        let mut clock = probes(wall);
        clock.wall = Box::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            wall
        });
        let mut readers = LiveFeedSources::with_probes(
            roots(&home),
            clock,
            Box::new(|_, _| Err(ProbeError::new("unexpected pipeline"))),
            Box::new(|_, _, _| Err(ProbeError::new("unexpected mode"))),
        );
        readers.observe_router(&now).unwrap();
        let observed = OverlayActivity::last_router_observation(&readers);
        let inventory = router_run_inventory(&data, &observed).unwrap();
        let overlay = readers.collect_overlay_activity(&now, &inventory).unwrap();
        let reads = || Value::integer(calls.load(Ordering::Relaxed).into());
        let overlay_reads = reads();
        let full = readers.collect_activity(Some(&inventory)).unwrap();
        same(
            &Array(vec![inventory, overlay, overlay_reads, full, reads()]),
            &expected,
        );

        // Start from stale data and exercise the caller and real collector together.
        let expected = oracle.ask(&Value::object(vec![
            ("now", now.clone()),
            ("wall", Float(wall)),
            ("blocked", Bool(true)),
            ("routerOverlay", snapshot.clone()),
            ("pipeline", pipeline.clone()),
            ("source", source.clone()),
        ]));
        let mut readers = LiveFeedSources::with_probes(
            roots(&home),
            probes(wall),
            Box::new(move |_, _| Ok((pipeline.clone(), source.clone()))),
            Box::new(|_, _, _| Ok(Value::object(vec![]))),
        );
        let published = LiveFeed::from_home(&home)
            .overlay(&snapshot, &["router".into()], Some(&now), &mut readers)
            .unwrap();
        same(&published, &expected);
    };
    let row = |live, status: &str| Value::object(vec![("live", Bool(live)), ("status", s(status))]);
    let running = || row(true, "running");
    for offset in [-1.25, -1.0, 0.5, 3.0, 3.25, 3.5, 5.0, 5.25, 5.5] {
        check(offset, "live", vec![running()]);
    }
    check(0.0, "stale", vec![running()]);
    check(
        0.0,
        "live",
        vec![running(), row(true, "waiting"), row(false, "unresolved")],
    );
    // Without an unverified record the collector retains the missing timestamp reason.
    fs::remove_file(home.join(ACTIVE)).unwrap();
    check(5.5, "live", vec![running()]);
}

#[test]
// telemetry.py: def observe_router(now)
fn router_cache_tracks_changed_and_removed_records() {
    let mut oracle = Oracle::new(FRAGMENT);
    let home = oracle.home.clone();
    let _lock = journal(&home);
    let mut readers = LiveFeedSources::with_probes(
        roots(&home),
        probes(NOW),
        Box::new(|_, _| Err(ProbeError::new("unexpected pipeline"))),
        Box::new(|_, _, _| Err(ProbeError::new("unexpected mode"))),
    );
    let active = home.join(ACTIVE);
    let legacy = roots(&home).router_root.join("active.json");
    let mut observe = || {
        let expected = oracle.ask(&Value::object(vec![
            ("now", Float(NOW)),
            ("wall", Float(NOW)),
            ("clock", Float(0.0)),
            ("observe", Bool(true)),
            ("blocked", Bool(true)),
        ]));
        same(&readers.observe_router(&Float(NOW)).unwrap(), &expected);
        same(&readers.last_router_observation(), &expected);
    };
    observe();
    let mut big = match json::loads(&fs::read_to_string(&active).unwrap(), json::LOADS) {
        json::Parsed::Value(v) => v,
        _ => unreachable!(),
    };
    big.set(
        "runLock",
        Value::object(vec![
            ("dev", Value::integer(1)),
            ("ino", Value::integer(1_i128 << 64)),
        ]),
    );
    write(&active, &json::dumps(&big, json::DUMPS_COMPACT), 0o600);
    observe();
    write(&active, "{", 0o600);
    observe();
    fs::remove_file(active).unwrap();
    observe();
    let run = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", s("legacy")),
        ("inputSha256", s("b".repeat(64))),
        ("stage", s("started")),
        ("startedUnix", Float(NOW - 5.0)),
        ("checkpoint", Null),
    ]);
    write(&legacy, &json::dumps(&run, json::DUMPS_COMPACT), 0o600);
    observe();
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn changing_evidence_and_clocks() {
    let mut oracle = Oracle::new(FRAGMENT);
    let (mut rng, cases) = corpus(24);
    let home = oracle.home.clone();
    let _lock = journal(&home);
    for _ in 0..cases {
        let now = NOW + rng.below(800) as f64 / 4.0;
        let wall = now + *rng.choice(&[-1.25, -1.0, 0.5, 3.0, 3.25, 5.0, 5.25]);
        let expires = NOW + rng.below(500) as f64 / 2.0;
        let client = *rng.choice(&["client", "", "bad name", "a.b-c", "9"]);
        write(
            &home.join(SWITCH),
            &switch(expires, client),
            *rng.choice(&[0o600, 0o640]),
        );
        write(
            &home.join(JOBS),
            rng.choice(&[JOURNAL, "", "[]", "{"]),
            0o600,
        );
        write(
            &home.join(PAIR_LOG),
            rng.choice(&[ENTRY, "", "null", "{"]),
            0o600,
        );
        fs::set_permissions(
            home.join(ACTIVE),
            Permissions::from_mode(*rng.choice(&[0o600, 0o604])),
        )
        .unwrap();
        check(&mut oracle, now, wall);
    }
}

#[test]
// telemetry.py: def _pair_snapshot(now=None, *, refresh=True)
fn refresh_deadline_is_monotonic_and_overlays_only_reage() {
    let mut oracle = Oracle::new(FRAGMENT);
    let clock = Arc::new(AtomicU64::new(0));
    let read_clock = Arc::clone(&clock);
    let mut probes = probes(NOW);
    probes.monotonic = Box::new(move || read_clock.load(Ordering::Relaxed) as f64);
    let mut readers = LiveFeedSources::with_probes(
        roots(&oracle.home),
        probes,
        Box::new(|_, _| Err(ProbeError::new("unexpected pipeline"))),
        Box::new(|_, _, _| Err(ProbeError::new("unexpected mode"))),
    );
    for (tick, age, refresh) in [
        (0, 0.0, false),
        (1, 0.0, true),
        (5, 125.0, true),
        (6, 1.0, false),
        (6, 2.0, true),
    ] {
        if tick == 1 {
            write(&oracle.home.join(PAIR_LOG), ENTRY, 0o600);
        } else if tick == 5 {
            fs::remove_file(oracle.home.join(PAIR_LOG)).unwrap();
        }
        clock.store(tick, Ordering::Relaxed);
        let now = Float(NOW + age);
        let expected = oracle.ask(&Value::object(vec![
            ("now", now.clone()),
            ("wall", now.clone()),
            ("clock", Float(tick as f64)),
            ("refresh", Bool(refresh)),
        ]));
        same(
            &readers
                .pair_snapshot(&now, refresh)
                .unwrap()
                .unwrap_or(Null),
            &expected,
        );
    }
    for invalid in [Null, Bool(true), s("bad"), Array(vec![])] {
        let expected = oracle.ask(&Value::object(vec![
            ("now", Float(NOW)),
            ("wall", Float(NOW)),
            ("clock", Float(0.0)),
            ("invalid", invalid.clone()),
        ]));
        let pair = readers.pair_source(&invalid).unwrap_err();
        let mark = readers
            .mark_live_route(
                &mut Value::object(vec![]),
                &mut Value::object(vec![]),
                &mut invalid.clone(),
            )
            .unwrap_err();
        let errors = [pair, mark].map(|e| Array(vec![s(e.code), s(e.message)]));
        same(&Array(errors.into()), &expected);
    }
}

#[test]
// telemetry.py: def observe_router(now)
fn production_router_paths() {
    use agiw_orchestrator_mcp::agiw_monitor::live_services;
    use agiw_orchestrator_mcp::server::{sample::Runtime, SampleContext};
    use std::os::unix::ffi::OsStrExt;
    let mut oracle = Oracle::new(FRAGMENT);
    let home = oracle.home.clone();
    write(
        &roots(&home).router_script.with_file_name("router_fence.py"),
        "",
        0o600,
    );
    let mut comparisons = vec![];
    for raw in [false, true] {
        let path = if raw {
            home.join(std::ffi::OsStr::from_bytes(b"bad-\xff"))
        } else {
            home.clone()
        };
        let mut services = live_services(&home, &path).unwrap();
        Arc::get_mut(&mut services).unwrap().probes = |_| probes(NOW);
        let mut runtime = services.runtime(SampleContext {
            stop: Default::default(),
            server: Default::default(),
            auto: None,
            publisher: None,
        });
        let expected = oracle.ask(&Value::object(vec![
            ("now", Float(NOW)),
            ("raw", Bool(raw)),
            ("blocked", Bool(true)),
        ]));
        let result = runtime.sources().observe_router(&Float(NOW));
        comparisons.push((result.ok(), Some(expected)));
    }
    for (actual, expected) in comparisons {
        same(&actual.unwrap(), &expected.unwrap());
    }
}

#[test]
// activity.py: def collect_activity(now=None, *, current_evidence=None)
fn activity_reads_before_cache_lookup() {
    let mut oracle = Oracle::new(FRAGMENT);
    let home = oracle.home.clone();
    let _lock = journal(&home);
    let active = home.join(ACTIVE);
    let mut clock = probes(NOW);
    let calls = AtomicU64::new(0);
    clock.wall = Box::new(move || {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            NOW + 2.0
        } else {
            fs::remove_file(&active).unwrap();
            NOW + 6.0
        }
    });
    let mut readers = LiveFeedSources::with_probes(
        roots(&home),
        clock,
        Box::new(|_, _| Err(ProbeError::new("pipeline"))),
        Box::new(|_, _, _| Err(ProbeError::new("mode"))),
    );
    readers.observe_router(&Float(NOW)).unwrap();
    let expected = oracle.ask(&Value::object(vec![
        ("now", Float(NOW)),
        ("delay", Bool(true)),
        ("blocked", Bool(true)),
    ]));
    same(&readers.collect_activity(None).unwrap(), &expected);
}
