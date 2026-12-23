pub mod suite_oracle;
mod telemetry_router_fixture;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::telemetry_online_code_mode::{
    launcher_readiness, online_code_mode, online_code_mode_initial,
};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use suite_oracle::{corpus, Oracle};
use telemetry_router_fixture::{compare, initialize, router, row, sample, without, write, NOW};

// telemetry.py: def _online_code_mode(now, observed_at, router=None)
fn check(oracle: &mut Oracle, observation: Value) {
    let result = sample(&oracle.home, &mut |_| {}, |context| {
        online_code_mode(context, &oracle.home, NOW, "sample", Some(&observation))
    });
    let case = Value::object(vec![("now", Float(NOW)), ("router", observation)]);
    compare(&case, result, &oracle.ask(&case));
}

// telemetry.py: def _launcher_readiness(now)
fn receipt(elapsed: f64) -> Value {
    Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("source", s("online-code-mode")),
        ("status", s("PREFLIGHT_COMPLETED")),
        ("client", Null),
        ("chatId", Null),
        ("observedAtUnix", Float(NOW - elapsed)),
    ])
}

#[test]
// telemetry.py: def _launcher_readiness(now)
fn readiness_and_idle() {
    let mut oracle = Oracle::new(include_str!("telemetry_online_code_mode.pyfragment"));
    let dir = oracle.home.join(".local/state/codemode-launcher");
    let file = dir.join("readiness.json");
    let idle = router(Null, vec![]);
    check(&mut oracle, Null);
    check(&mut oracle, idle.clone());
    initialize(&oracle.home);
    check(&mut oracle, Null);
    check(&mut oracle, idle.clone());
    for raw in ["[]", "{", "{}", &" ".repeat(4097)] {
        write(&file, raw);
        check(&mut oracle, idle.clone());
    }
    for (key, value) in [
        ("schemaVersion", Bool(true)),
        ("schemaVersion", Float(1.0)),
        ("client", s("editor")),
        ("observedAtUnix", Bool(false)),
        ("observedAtUnix", Value::integer(1 << 53)),
        ("extra", Null),
        ("status", s("started")),
        ("source", s("other")),
    ] {
        let mut value_map = receipt(2.0);
        value_map.set(key, value);
        write(&file, &json::dumps(&value_map, json::DUMPS_COMPACT));
        check(&mut oracle, idle.clone());
    }
    for seconds in [
        -1.001, -1.0, -0.001, 0.0, 1.5, 2.5, 3.0625, 600.0, 600.0001, 610.1119, 7.0,
    ] {
        write(&file, &json::dumps(&receipt(seconds), json::DUMPS_COMPACT));
        let case = Value::object(vec![("initial", Bool(true)), ("now", Float(NOW))]);
        let (state, age) =
            launcher_readiness(&oracle.home, oracle.home.metadata().unwrap().uid(), NOW);
        compare(
            &case,
            online_code_mode_initial(state, age, "sample"),
            &oracle.ask(&case),
        );
        check(&mut oracle, idle.clone());
    }
    for state in ["missing", "invalid"] {
        let mut obs = idle.clone();
        obs.set(
            "install",
            Value::object(vec![("inProgress", Bool(false)), ("state", s(state))]),
        );
        check(&mut oracle, obs);
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    check(&mut oracle, idle.clone());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    check(&mut oracle, idle.clone());
    fs::remove_file(&file).unwrap();
    check(&mut oracle, idle.clone());
    let other = oracle.home.join("other");
    write(&other, &json::dumps(&receipt(5.0), json::DUMPS_COMPACT));
    symlink(&other, &file).unwrap();
    check(&mut oracle, idle);
}

#[test]
// telemetry.py: def _online_code_mode_primary(mode, primary)
fn primary_and_collisions() {
    let mut oracle = Oracle::new(include_str!("telemetry_online_code_mode.pyfragment"));
    initialize(&oracle.home);
    let mut legacy = Value::object(vec![("layout", s("legacy")), ("runId", Null)]);
    check(&mut oracle, router(legacy.clone(), vec![]));
    legacy.set("runId", s("run.A"));
    legacy.set("state", s("unresolved"));
    legacy.set("evidence", Array(vec![s("record")]));
    let mut collision = router(legacy, vec![]);
    collision.set(
        "collisions",
        Value::object(vec![("r1", Null), ("r2", Null)]),
    );
    check(&mut oracle, collision);
    let mut unverified = row("unverified", false);
    unverified.set("state", Array(vec![]));
    check(
        &mut oracle,
        router(without(unverified.clone(), "lock"), vec![]),
    );
    check(&mut oracle, router(unverified, vec![]));
    for verdict in [
        Null,
        s("invalid"),
        s("processing"),
        s("unfinished"),
        s("unknown"),
    ] {
        for stalled in [true, false] {
            let mut legacy = row(
                if verdict == Null {
                    "unreadable"
                } else {
                    "running"
                },
                true,
            );
            legacy.set("layout", s("legacy"));
            legacy.set("stalled", Bool(stalled));
            legacy.set("_verdict", verdict.clone());
            legacy.set("evidence", s("checkpoint"));
            check(&mut oracle, router(legacy.clone(), vec![legacy]));
        }
    }
    for state in [
        "running",
        "waiting",
        "admitting",
        "archived-uncleared",
        "unverified",
        "unreadable",
        "unresolved",
    ] {
        for held in [false, true] {
            let live = matches!(state, "running" | "waiting" | "admitting");
            let mut primary = row(state, live);
            primary.set("lockHeld", Bool(held));
            if held {
                primary.set("lock", s("held"));
                primary.set("pid", Value::integer(17));
            }
            let mut obs = router(primary.clone(), vec![primary.clone(), row("waiting", true)]);
            obs.set("collisions", Array(vec![s("run.A"), s("run.B")]));
            check(&mut oracle, obs);
            check(&mut oracle, router(without(primary, "lock"), vec![]));
        }
    }
    for bad in [s("bad"), Value::integer(2), Array(vec![]), Object(vec![])] {
        check(&mut oracle, router(bad.clone(), vec![]));
        check(&mut oracle, router(Null, vec![bad.clone()]));
        let mut obs = router(Null, vec![]);
        obs.set("collisions", Array(vec![bad]));
        check(&mut oracle, obs.clone());
        obs.set("install", Value::object(vec![("inProgress", Bool(true))]));
        check(&mut oracle, obs);
    }
}

#[test]
// telemetry.py: def _online_code_mode(now, observed_at, router=None)
fn fuzz_mode() {
    let mut oracle = Oracle::new(include_str!("telemetry_online_code_mode.pyfragment"));
    initialize(&oracle.home);
    let (mut rng, count) = corpus(96);
    let states = [
        "running",
        "waiting",
        "admitting",
        "unreadable",
        "unverified",
        "changing",
    ];
    let keys = [
        "note", "state", "layout", "lock", "runId", "live", "pid", "client",
    ];
    for _ in 0..count {
        let seconds = rng.below(650_000) as f64 / 1000.0 - 2.0;
        write(
            &oracle
                .home
                .join(".local/state/codemode-launcher/readiness.json"),
            &json::dumps(&receipt(seconds), json::DUMPS_COMPACT),
        );
        let mut primary = row(states[rng.below(states.len())], rng.below(2) == 0);
        let rows = vec![primary.clone(); rng.below(11)];
        let key = keys[rng.below(keys.len())];
        match rng.below(6) {
            0 => primary = without(primary, key),
            1 => primary.set(key, Array(vec![Null])),
            2 => primary.set(key, Value::integer(3)),
            3 => primary = Null,
            _ => (),
        }
        let mut obs = router(primary, rows);
        match rng.below(9) {
            0 => obs.set("error", s("incomplete")),
            1 => obs.set("truncated", Bool(true)),
            2 => obs.set("install", Null),
            3 => obs.set("collisions", s("xy")),
            4 => obs.set("collisions", Array(vec![Null])),
            5 => obs = without(obs, "primary"),
            _ => (),
        }
        check(&mut oracle, obs);
    }
}
