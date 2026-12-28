#[path = "server/cli.rs"]
mod cli;
#[path = "server/fixtures.rs"]
mod fixtures;
#[path = "server/handler.rs"]
mod handler;
#[path = "server/launch.rs"]
mod launch;
#[path = "server/control.rs"]
mod owner_cases;
#[path = "server/owner_lock_race.rs"]
mod owner_lock_race;
#[path = "server/sample.rs"]
mod sample;
mod socket_resets;
pub mod suite_oracle;
use suite_oracle::{fuzz_support, oracle_io, oracle_io::child as oracle_child, python_version};

use agiw_orchestrator_mcp::eci_fast_check::values::{array, get, num, s};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::server::*;
use fixtures::{decode, oracle, runner, Temp};
use fuzz_support::{soup, XorShift64Star};
use std::time::Duration;
use Value::{Array, Bool, Float, Null, Object};

const NOW: f64 = 1000.125;

#[test]
// server.py: def host_liveness(machines)
fn non_dict_machine() {
    let root = Temp::new();
    let machines = Array(vec![Null]);
    let case = Array(vec![s("invalid_machine"), machines.clone()]);
    let expected = oracle(include_str!("server.pyfragment"), &root.0, &[case]);
    let actual = host_liveness(array(&machines))
        .unwrap_or_else(|err| Array(vec![s(err.code), Value::string(err.message)]));
    assert_eq!(Array(vec![actual, s(""), s("")]), expected[0]);
}

// server.py: def publish(self, data, *, partial=False)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(1729, |n| n.parse().unwrap());
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(128, |n| n.parse().unwrap());
    (XorShift64Star::new(seed), cases)
}

// server.py: def enforce_snapshot_evidence(data)
fn snapshot(rng: &mut XorShift64Star, i: usize) -> Value {
    let pick = |r: &mut XorShift64Star| {
        r.choice(&[
            Null,
            Bool(false),
            Bool(true),
            num(0),
            num(3),
            Float(3.01),
            Float(-1.),
            num(30),
            num(60),
            num(61),
            s("2"),
        ])
        .clone()
    };
    let mut row = decode(
        r#"{"id":"m","host":"mac","modelKey":"a","name":"Test","loaded":true,"source":"lms-ps","state":"busy","ageSeconds":0,"metadata":{"loadedInstances":[1]}}"#,
    );
    if !i.is_multiple_of(4) {
        row.set("ageSeconds", pick(rng));
        row.set(
            "loaded",
            rng.choice(&[Null, Bool(true), Bool(false), num(1)]).clone(),
        );
    }
    let mut peer = row.clone();
    peer.set("host", s("pc"));
    peer.set("platform", s("windows"));
    peer.set("ageSeconds", pick(rng));
    peer.set("representedByInstances", Bool(i.is_multiple_of(3)));
    let mut models = vec![row];
    if !i.is_multiple_of(2) {
        models.push(peer);
    }
    let mut sources = vec![];
    let windows = *rng.choice(&[
        "windows:pc-telemetry",
        "windows:.-telemetry",
        "windows:bad/pc-telemetry",
        "windows-telemetry",
        "windows:x.1_A-telemetry",
    ]);
    for id in [
        "lms-ps",
        "lmstudio-api",
        "pipeline-router",
        "windows-worker",
        windows,
        "mac-gpu",
        "mem-guard",
        "windows-jobs",
        "local-callers",
    ] {
        let mut src = Value::object(vec![
            ("id", s(id)),
            ("state", s("live")),
            ("ageSeconds", num(0)),
        ]);
        if !i.is_multiple_of(4) || id == "windows-worker" {
            src.set(
                "state",
                s(rng.choice(&["live", "recorded", "live", "unavailable"])),
            );
            src.set("ageSeconds", pick(rng));
            src.set(
                rng.choice(&[
                    "complete",
                    "truncated",
                    "observationAgeSeconds",
                    "modelsComplete",
                ]),
                pick(rng),
            );
        }
        if id == windows {
            src.set("platform", s("windows"));
        }
        if id == "lmstudio-api" {
            src.set(
                "endpoint",
                s(rng.choice(&[
                    "127.0.0.1:0",
                    "127.0.0.1:009",
                    "127.0.0.1:65535",
                    "127.0.0.1:65536",
                    "127.0.0.1:42",
                    "127.0.0.1:6\n",
                    "127.0.0.1:+1",
                    "other:2",
                ])),
            );
            src.set(
                "route",
                s(if i.is_multiple_of(5) {
                    "proxy"
                } else {
                    "direct"
                }),
            );
            let pid = if i.is_multiple_of(2) {
                num(5)
            } else {
                pick(rng)
            };
            src.set(
                "verifiedListener",
                Value::object(vec![
                    ("kind", s("lmstudio")),
                    ("pid", pid),
                    ("executable", s("fixture")),
                ]),
            );
        }
        sources.push(src);
    }
    if i % 7 == 1 {
        sources.push(sources[1].clone());
    }
    let mut machines = vec![];
    if !i.is_multiple_of(3) {
        machines.push(decode(r#"{"platform":"mac","host":"mac","modelsComplete":true,"state":"up","loadedCount":2,"busyCount":1,"ageSeconds":0.25}"#));
    }
    if !i.is_multiple_of(2) {
        machines.push(decode(
            r#"{"platform":"windows","id":"pc","host":"pc","state":"up","ageSeconds":0}"#,
        ));
    }
    if i % 5 == 1 {
        machines.push(decode(
            r#"{"platform":"linux","id":"peer","host":"pc","state":"up","ageSeconds":0.25}"#,
        ));
    }
    if i % 7 == 2 {
        machines.push(decode(r#"{"platform":"remote","host":"test","state":"unknown","observationSource":"registry","replaces":"legacy-pc","freshForSeconds":3.0}"#));
    }
    let mut data = decode(
        r#"{"windowsJobs":{},"windowsLive":{},"windowsWorker":{},"localCallers":[],"macGpu":{"allocatedBytes":2},"memory":{},"onlineCodeMode":{"setupState":"expired"},"inference":{"nodes":[]}}"#,
    );
    let mut pipeline = decode(
        r#"{"status":"idle","pipelines":[{"live":true,"status":"running"},{"status":"waiting","live":true},{"live":false}],"pipelinesComplete":true,"runId":"r"}"#,
    );
    pipeline.set(
        "status",
        s(rng.choice(&["running", "idle", "queued", "unknown"])),
    );
    pipeline.set("ageSeconds", pick(rng));
    pipeline.set("pipelinesComplete", Bool(i.is_multiple_of(2)));
    let age = *rng.choice(&[-1.25, -1., 0., 3., 3.125, 5.]);
    let sampled = Float(NOW - age);
    let mut component =
        decode(r#"{"id":"nisi","authorModel":"a","reviewerModel":"b","state":"ready"}"#);
    if i % 3 == 1 {
        component.set("state", s("in-use"));
    }
    if i % 5 == 2 {
        component.set("reviewerModel", s("A"));
    }
    if i % 6 == 1 {
        component.set("reviewerModel", s(soup(rng, 4)));
    }
    let mut activity = decode(
        r#"{"complete":true,"runs":[{"activity":"running"}],"current":[{"activity":"queued","livenessObservedAt":1000.125}]}"#,
    );
    activity.set("sampledAt", sampled.clone());
    activity.set(
        "currentEvidence",
        if i.is_multiple_of(2) {
            Value::object(vec![("observedAt", sampled.clone())])
        } else {
            decode(r#"{"complete":false,"reason":"fixture"}"#)
        },
    );
    data.set("activity", activity);
    data.set("pipeline", pipeline);
    data.set("components", Array(vec![component]));
    data.set("models", Array(models));
    data.set("sources", Array(sources));
    data.set("machines", Array(machines));
    data.set("sampledAt", sampled);
    if i % 4 == 2 {
        data.set("fullSampledAt", pick(rng));
    }
    data
}

// server.py: def memory_sample(guard, data)
fn evidence(data: &Value, fail: bool, stderr: &mut String) -> Value {
    let mut sources = Object(vec![]);
    let mut status = Object(vec![]);
    for row in array(get(data, "sources")) {
        let Value::String(id) = get(row, "id") else {
            panic!("fixture id")
        };
        sources.set(id, row.clone());
        status.set(id, get(row, "state").clone());
    }
    let models = array(get(data, "models"));
    let live = host_liveness(array(get(data, "machines"))).unwrap();
    let mut aged = data.clone();
    expire_run_evidence(&mut aged, NOW).unwrap();
    let (pair, running) = memory_route_context(data);
    let guard = memory_guard(
        || if fail { Err("ValueError") } else { Ok(()) },
        |row| {
            *stderr = format!(
                "{}\n",
                json::dumps(
                    &row,
                    json::Dumps {
                        separators: json::DEFAULT,
                        ..json::DUMPS_COMPACT
                    }
                )
            );
        },
    );
    let (reading, source) = memory_sample(data, NOW, |gpu, rows, route, active| {
        guard?;
        let mut kwargs = Object(vec![]);
        if let Some(pair) = route {
            kwargs.set("route_pair", pair.clone());
        }
        if active {
            kwargs.set("route_live", Bool(true));
        }
        Some((
            Array(vec![gpu.clone(), rows.map_or(Null, |r| Array(r.to_vec()))]),
            kwargs,
        ))
    });
    let observation = Value::object(vec![("observedAt", Float(NOW - 1.))]);
    Array(vec![
        read_only_diagnosis(Some("check"), data, NOW),
        cached_readiness(data, NOW).unwrap(),
        Bool(mac_online_code_controls_enabled()),
        Bool(inventory_is_known(models, &status).unwrap()),
        Bool(observation_is_current(get(&models[0], "ageSeconds"), 3.)),
        live.clone(),
        Bool(row_is_live(&models[0], &live).unwrap()),
        Bool(activity_is_known(models, &status, Some(&live)).unwrap()),
        Bool(source_current(&array(get(data, "sources"))[0])),
        Bool(windows_telemetry_current(&sources)),
        enforce_snapshot_evidence(data, NOW).unwrap(),
        router_run_inventory(data, &observation).unwrap(),
        aged,
        Array(vec![pair.unwrap_or(Null), Bool(running)]),
        Bool(guard.is_some()),
        Array(vec![reading, source]),
        verified_direct_lmstudio_port(data).map_or(Null, |n| num(n.into())),
        verified_direct_lmstudio_listener(data)
            .map_or(Null, |(pid, exe)| Array(vec![pid, s(&exe)])),
    ])
}

// server.py: def wait_for_change(self, last_sequence, timeout)
fn wait(store: &SnapshotStore, last: u64) -> Value {
    let (data, seq) = store.wait_for_change(last, Duration::ZERO).unwrap();
    Array(vec![data.unwrap_or(Null), Value::integer(seq.into())])
}

// server.py: def publish(self, data, *, partial=False)
fn sequence(mut data: Value, count: usize, errors: usize) -> Value {
    let store = SnapshotStore::with_clock(|| NOW);
    let before = wait(&store, 0);
    for i in 0..count {
        for (key, states) in [
            ("models", ["generating", "idle", "unloaded"]),
            ("sources", ["live", "unavailable", "live"]),
        ] {
            let mut rows = array(get(&data, key)).to_vec();
            rows[0].set("state", s(states[i % 3]));
            data.set(key, Array(rows));
        }
        data.set("sampledAt", Float(NOW - count as f64 + i as f64));
        store.publish(&data, i % 4 == 1).unwrap();
    }
    for i in 0..errors {
        store
            .publish_error(
                &format!("stage{}", i % 9),
                [
                    "TYPEERROR",
                    "VALUEERROR",
                    "TIMEOUTERROR",
                    "KEYERROR",
                    "OSERROR",
                ][i % 5],
            )
            .unwrap();
    }
    Array(vec![
        before,
        store.diagnostics(),
        store.read().unwrap().unwrap_or(Null),
        wait(&store, 0),
        wait(&store, (count + errors) as u64),
    ])
}

// server.py: def _read_locked(self)
fn compare_rows(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Object(a), Object(b)) => {
            assert_eq!(a.len(), b.len(), "{path}: actual {a:?}, expected {b:?}");
            for (key, v) in a {
                compare_rows(
                    v,
                    expected
                        .get(key)
                        .unwrap_or_else(|| panic!("missing at {path}.{key:?}")),
                    &format!("{path}.{key:?}"),
                );
            }
        }
        (Array(a), Array(b)) => {
            assert_eq!(a.len(), b.len(), "{path}");
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                compare_rows(x, y, &format!("{path}[{i}]"));
            }
        }
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

#[test]
// server.py: def publish(self, data, *, partial=False)
fn surrogate_snapshot_identity() {
    let root = Temp::new();
    let mut rows = vec![];
    let live = decode(
        r#"[{"host":"x\ud800","observationSource":"registry","replaces":"legacy-pc"},{"host":"y\ud800","platform":"windows","state":"up"}]"#,
    );
    let liveness = host_liveness(array(&live)).unwrap();
    let models = decode(
        r#"[{"host":"windows","ageSeconds":0},{"host":"y\ud800","platform":"windows","ageSeconds":0}]"#,
    );
    rows.push(Array(vec![s("liveness"), live, models.clone()]));
    let actual = Array(vec![
        Array(vec![
            liveness.clone(),
            Array(
                array(&models)
                    .iter()
                    .map(|m| Bool(row_is_live(m, &liveness).unwrap()))
                    .collect(),
            ),
        ]),
        s(""),
        s(""),
    ]);
    for publications in [
        decode(r#"[{"sampledAt":1,"sources":[{"id":"\ud800","state":"down"}]}]"#),
        decode(
            r#"[{"sampledAt":1,"models":[{"id":"\ud800","name":"a","host":"windows","ageSeconds":0,"source":"fixture","state":"busy"}]},{"sampledAt":2,"models":[{"id":"\\ud800","name":"b","host":"windows","ageSeconds":0,"source":"fixture","state":"idle"}]}]"#,
        ),
    ] {
        rows.push(Array(vec![s("publish"), publications]));
    }
    let output = oracle(include_str!("server.pyfragment"), &root.0, &rows);
    compare_rows(&actual, &output[0], "host liveness");
    for (row, answer) in rows.iter().zip(output).skip(1) {
        let store = SnapshotStore::with_clock(|| NOW);
        for data in array(&array(row)[1]) {
            store.publish(data, false).unwrap();
        }
        compare_rows(
            &Array(vec![store.latest().unwrap().unwrap(), s(""), s("")]),
            &answer,
            "publish",
        );
    }
}

#[test]
// server.py: def enforce_snapshot_evidence(data)
fn evidence_and_aging() {
    python_version::require_python();
    let root = Temp::new();
    let (mut rng, n) = corpus();
    let mut cases = vec![];
    let mut route = snapshot(&mut corpus().0, 0);
    route.set(
        "components",
        decode(
            r#"[{"id":"nisi","state":"ready","authorModel":"a\ud800","reviewerModel":"a\\ud800"}]"#,
        ),
    );
    route.set(
        "models",
        decode(r#"[{"modelKey":"a\ud800","id":"x\ud800","host":"mac","ageSeconds":0}]"#),
    );
    cases.push(Array(vec![s("evidence"), route, Bool(false)]));
    let mut row = snapshot(&mut corpus().0, 0);
    row.set("sources",decode(r#"[{"id":"lmstudio-api","state":"live","route":"direct","endpoint":"127.0.0.1:4321","verifiedListener":{"pid":982,"kind":"lmstudio","executable":"/x\udcff"}},{"id":"\ud800","state":"down"}]"#));
    cases.push(Array(vec![s("evidence"), row, Bool(false)]));
    for i in 0..n + 24 {
        cases.push(Array(vec![
            s("evidence"),
            snapshot(&mut rng, i),
            Bool(i % 4 == 1),
        ]));
    }
    let output = oracle(include_str!("server.pyfragment"), &root.0, &cases);
    for (i, (case, expected)) in cases.iter().zip(output).enumerate() {
        let row = array(case);
        let mut stderr = String::new();
        let actual = Array(vec![
            evidence(&row[1], row[2].truthy(), &mut stderr),
            s(""),
            s(&stderr),
        ]);
        compare_rows(&actual, &expected, &format!("evidence {i}"));
    }
}

#[test]
// server.py: def wait_for_change(self, last_sequence, timeout)
fn snapshots() {
    let root = Temp::new();
    let (mut rng, n) = corpus();
    let mut cases = vec![];
    let mut answers = vec![];
    for i in 0..n + 12 {
        let count = match i {
            0 => 128,
            1 => 0,
            _ => 3,
        };
        let errors = if i < 4 { 10 } else { rng.below(4) };
        let data = snapshot(&mut rng, i);
        cases.push(Array(vec![
            s("store"),
            data.clone(),
            num(count),
            num(errors),
        ]));
        answers.push(Array(vec![sequence(data, count, errors), s(""), s("")]));
    }
    let output = oracle(include_str!("server.pyfragment"), &root.0, &cases);
    for (i, (actual, expected)) in answers.iter().zip(output).enumerate() {
        compare_rows(actual, &expected, &format!("store {i}"));
    }
}

#[test]
// server.py: def publish(self, data, *, partial=False)
fn malformed_snapshot_parity() {
    use agiw_orchestrator_mcp::server::handler::{Handler, Options};
    use std::sync::Arc;
    python_version::require_python();
    let root = Temp::new();
    let output = runner::run(include_str!("server/store.pyfragment"), &root.0, &[]);
    let mut cases = 0;
    for line in output.lines() {
        let case = decode(line);
        let [name, snapshots, trace] = array(&case) else {
            panic!("store case")
        };
        let store = Arc::new(SnapshotStore::with_clock(|| NOW));
        let mut options = Options::new(&root.0);
        options.home = Some(root.0.clone());
        options.clock = Arc::new(|| NOW);
        let handler = Handler::new(0, store.clone(), options);
        let error = |err: agiw_orchestrator_mcp::inference_collect::ProbeError| match err.code {
            "KEYERROR" => Array(vec![s(err.code), s(err.message)]),
            _ => s(err.code),
        };
        for (i, (data, expected)) in array(snapshots).iter().zip(array(trace)).enumerate() {
            let published = store.publish(data, false).map_or_else(error, |()| Null);
            let latest = store.latest().unwrap().unwrap_or(Null);
            let read = store.read().map_or_else(error, |v| v.unwrap_or(Null));
            let waited = store
                .wait_for_change(0, Duration::ZERO)
                .map_or_else(error, |(v, seq)| {
                    Array(vec![v.unwrap_or(Null), Value::integer(seq.into())])
                });
            let mut replies = Object(vec![]);
            let headers = [("Host".into(), "127.0.0.1:0".into())];
            for path in [
                "/api/snapshot",
                "/api/inference",
                "/api/online-code-mode/readiness",
                "/api/models/control",
            ] {
                let reply = handler.dispatch("GET", path, &headers, |_| unreachable!());
                replies.set(
                    path,
                    reply.map_or(Null, |r| {
                        Array(vec![
                            num(r.status.into()),
                            decode(std::str::from_utf8(&r.payload).unwrap()),
                        ])
                    }),
                );
            }
            compare_rows(
                &Array(vec![
                    published,
                    latest,
                    store.diagnostics(),
                    read,
                    waited,
                    replies,
                ]),
                expected,
                &format!("{name:?} step {i}"),
            );
        }
        cases += 1;
    }
    assert_eq!(cases, 139);
}

#[test]
fn monitor_history_counts_cli_residency_without_activity() {
    let mut data = decode(
        r#"{"sampledAt":100,"sources":[{"id":"lms-ps","state":"live"}],"models":[{"host":"mac","id":"m","state":"loaded","loaded":true,"source":"lms-ps","ageSeconds":0}]}"#,
    );
    let machines =
        agiw_orchestrator_mcp::machine_state::machines_summary(&data, &Array(vec![])).unwrap();
    data.set("machines", machines);
    data.set("components", decode(r#"[{"id":"nisi","state":"partial"}]"#));
    let store = SnapshotStore::with_clock(|| 100.);
    store.publish(&data, false).unwrap();
    let result = store.read().unwrap().unwrap();
    let point = &array(get(&result, "history"))[0];
    assert_eq!(get(point, "active"), &Null);
    assert_eq!(get(point, "loaded"), &num(1));
    assert_eq!(
        get(&array(get(&result, "components"))[0], "state"),
        &s("unknown")
    );
}

#[test]
fn monitor_remote_mac_has_peer_window() {
    let data =
        decode(r#"{"sampledAt":100,"sources":[{"id":"lms-ps","state":"live","ageSeconds":4}]}"#);
    let peers = decode(
        r#"[{"feed":{"health":"ok","ageSeconds":4},"source":{"host":"other","platform":"mac","state":"live","trust":"authenticated"}}]"#,
    );
    let machines = agiw_orchestrator_mcp::machine_state::machines_summary(&data, &peers).unwrap();
    let live = host_liveness(array(&machines)).unwrap();
    assert_eq!(get(get(&live, "mac"), "state"), &s("unknown"));
    assert_eq!(get(get(&live, "mac:other"), "state"), &s("up"));
    assert_eq!(get(get(&live, "other"), "freshForSeconds"), &Float(30.));
}

#[test]
fn monitor_overlay_does_not_refresh_models() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let now = Arc::new(AtomicUsize::new(103));
    let clock = now.clone();
    let store = SnapshotStore::with_clock(move || clock.load(Ordering::Relaxed) as f64);
    let data = decode(
        r#"{"sampledAt":101,"fullSampledAt":100,"sources":[{"id":"lms-ps","state":"live","ageSeconds":1}],"models":[{"host":"mac","id":"m","state":"idle","loaded":true,"source":"lms-ps","ageSeconds":1}]}"#,
    );
    store.publish(&data, true).unwrap();
    assert_eq!(
        get(&store.read().unwrap().unwrap(), "activityKnown"),
        &Bool(true)
    );
    now.store(104, Ordering::Relaxed);
    let result = store.read().unwrap().unwrap();
    assert_eq!(get(&result, "activityKnown"), &Bool(false));
    let model = &array(get(&result, "models"))[0];
    assert_eq!(get(model, "state"), &s("unknown"));
    assert_eq!(get(model, "loaded"), &Null);

    let mut empty = data;
    empty.set("models", Array(vec![]));
    store.publish(&empty, true).unwrap();
    assert_eq!(
        get(&store.read().unwrap().unwrap(), "activityKnown"),
        &Bool(false)
    );
}

#[test]
fn liveness_preserves_numeric_kind_and_precision() {
    for (input, expected) in [
        (
            "1000000000000000000000000000000",
            "1000000000000000000000000000000",
        ),
        ("7", "7"),
        ("7.0", "7.0"),
        ("0.25", "0.25"),
        ("true", "30.0"),
        ("0", "30.0"),
        ("-1", "30.0"),
        ("1e400", "30.0"),
    ] {
        let mut row = decode(r#"{"platform":"windows","host":"peer"}"#);
        row.set("freshForSeconds", decode(input));
        let table = host_liveness(&[row]).unwrap();
        for key in ["peer", "windows:peer"] {
            assert_eq!(
                json::dumps(
                    get(get(&table, key), "freshForSeconds"),
                    json::DUMPS_COMPACT
                ),
                expected
            );
        }
    }
}

#[test]
fn reading_overlay_keeps_presence_time() {
    let data = decode(r#"{"sampledAt":101,"fullSampledAt":100,"activityKnown":true,"models":[]}"#);
    let doc = agiw_orchestrator_mcp::peer_feed::mac_presence(&data, "mac", None, None).unwrap();
    assert_eq!(get(&doc, "observedUnix"), &Float(100.));
}

#[test]
fn reading_separate_instance_expires() {
    let data = decode(
        r#"{"sampledAt":100,"localInstanceObservations":[{"host":"mac","id":"m","state":"idle","loaded":true,"ageSeconds":0}]}"#,
    );
    let store = SnapshotStore::with_clock(|| 160.);
    store.publish(&data, false).unwrap();
    let result = store.read().unwrap().unwrap();
    let row = &array(get(&result, "localInstanceObservations"))[0];
    assert_eq!(get(row, "state"), &s("unknown"));
    assert_eq!(get(row, "loaded"), &Null);
}
