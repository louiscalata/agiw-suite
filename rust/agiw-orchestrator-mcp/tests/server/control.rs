use super::{corpus, oracle, soup, Temp, XorShift64Star};
use agiw_orchestrator_mcp::eci_fast_check::values::{array, num, s, text};
use agiw_orchestrator_mcp::inference_collect::{Outcome, ProbeError};
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::server::{fresh_route, monitor_holds_router_owner, router_unload_guard};
use std::cell::RefCell;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn prepare(dir: &Path, kind: usize) {
    if kind == 1 {
        return;
    }
    fs::create_dir(dir).unwrap();
    fs::set_permissions(
        dir,
        Permissions::from_mode(if kind == 2 { 0o755 } else { 0o700 }),
    )
    .unwrap();
    let lock = dir.join("owner.lock");
    if kind == 3 {
        return;
    }
    if kind == 4 {
        symlink("absent", &lock).unwrap();
        return;
    }
    fs::write(&lock, b"").unwrap();
    fs::set_permissions(
        &lock,
        Permissions::from_mode(if kind == 5 { 0o640 } else { 0o600 }),
    )
    .unwrap();
    if kind == 6 {
        fs::hard_link(&lock, dir.join("other")).unwrap();
    }
    if (8..=14).contains(&kind) && kind != 9 {
        let metadata = lock.metadata().unwrap();
        let mut bound = Value::object(vec![
            ("dev", Value::integer(metadata.dev().into())),
            ("ino", Value::integer(metadata.ino().into())),
        ]);
        match kind {
            10 => bound.set("ino", num(0)),
            11 => bound.set("other", Null),
            _ => {}
        }
        let fence = dir.join("install-fence.json");
        let record = Value::object(vec![("ownerLock", bound)]);
        let raw = if kind == 12 {
            "{".to_owned()
        } else {
            json::dumps(&record, json::DUMPS_COMPACT)
        };
        fs::write(&fence, raw).unwrap();
        fs::set_permissions(
            fence,
            Permissions::from_mode(if kind == 13 { 0o644 } else { 0o600 }),
        )
        .unwrap();
    }
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn request(rng: &mut XorShift64Star, index: usize, home: &Path) -> Value {
    let kind = if index < 32 { index } else { rng.below(32) };
    let name = index.to_string();
    prepare(&home.join(&name), kind);
    let state = match kind {
        8..=14 => "installed",
        15 => "rolled-back",
        16 => "unknown",
        _ => "absent",
    };
    let install = if kind == 17 {
        Null
    } else {
        Value::object(vec![
            ("state", s(state)),
            ("inProgress", Bool(kind == 18)),
            ("ownerLockBound", Bool(kind != 14)),
        ])
    };
    let status = match kind {
        19 => s("running"),
        20 => s("stale"),
        21 => Array(vec![]),
        22 => s(&soup(rng, 5)),
        _ => s("idle"),
    };
    let pipeline = Value::object(vec![
        ("pendingMarkerObserved", Bool(kind == 23)),
        ("pendingMarkerUnreadable", Bool(false)),
        ("recoveryRequired", Bool(false)),
        ("status", status),
        ("pipelines", Array(vec![])),
    ]);
    let counts = Value::object(vec![
        ("running", num(0)),
        ("queued", num(0)),
        ("unresolved", num(usize::from(kind == 24))),
    ]);
    let mode = Value::object(vec![("active", Bool(kind == 25)), ("runCounts", counts)]);
    let route = if kind == 26 {
        Null
    } else {
        Value::object(vec![("pipeline", pipeline), ("onlineCodeMode", mode)])
    };
    let failure = match kind {
        27 => "route",
        28 => "observe",
        29 => "pipeline",
        30 => "mode",
        _ => "",
    };
    let now = match kind {
        0 => 0.0,
        9 => -0.9999999,
        10 => 1e24,
        11 => -90_000_000_000.0,
        _ => rng.next_u64() as f64 / 100_000_000. - 70_000_000_000.0,
    };
    Array(vec![
        s(&name),
        Bool(kind == 7),
        install,
        route,
        Float(now),
        s(failure),
    ])
}

// server.py: def fresh_route()
fn probe(
    events: &RefCell<Vec<Value>>,
    stage: &str,
    failure: &str,
    args: Vec<Value>,
) -> Outcome<()> {
    events
        .borrow_mut()
        .push(Array(std::iter::once(s(stage)).chain(args).collect()));
    if failure == stage {
        return Err(ProbeError {
            code: "VALUEERROR",
            message: "fixture".into(),
        });
    }
    Ok(())
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn busy(path: &Path) -> Value {
    let second = File::options().read(true).write(true).open(path).unwrap();
    match second.try_lock() {
        Ok(()) => Bool(false),
        Err(std::fs::TryLockError::WouldBlock) => Bool(true),
        Err(err) => panic!("unexpected lock error {err}"),
    }
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn run(home: &Path, case: &Value) -> Value {
    let [name, locked, install, route, Float(now), failure] = array(case) else {
        panic!("request")
    };
    let dir = home.join(text(name));
    let path = dir.join("owner.lock");
    let failure = text(failure);
    let events = RefCell::new(vec![]);
    let fresh = fresh_route(
        *now,
        |time| {
            probe(&events, "observe", failure, vec![Float(time)])?;
            Ok(Value::object(vec![("at", Float(time))]))
        },
        |time, observed| {
            probe(
                &events,
                "pipeline",
                failure,
                vec![Float(time), observed.clone()],
            )?;
            Ok((route.clone(), Null))
        },
        |time, stamp, observed| {
            probe(
                &events,
                "mode",
                failure,
                vec![Float(time), stamp.clone(), observed.clone()],
            )?;
            Ok(Value::object(vec![("clock", stamp.clone())]))
        },
    );
    let first = Array(match fresh {
        Ok(answer) => vec![answer],
        Err(err) => vec![s(err.code), Null, s(&err.message)],
    });
    let _block = locked.truthy().then(|| {
        let file = File::options().read(true).write(true).open(&path).unwrap();
        file.try_lock().unwrap();
        file
    });
    let held = || Bool(monitor_holds_router_owner());
    let result = router_unload_guard(
        &path,
        || {
            events.borrow_mut().push(Array(vec![s("route"), held()]));
            if failure == "route" {
                return Err(ProbeError {
                    code: "RUNTIMEERROR",
                    message: "fixture".into(),
                });
            }
            Ok(route.clone())
        },
        |root| {
            events
                .borrow_mut()
                .push(Array(vec![s("install"), Bool(root == dir), held()]));
            install.clone()
        },
    );
    let guarded = Array(match result {
        Ok(exit) => {
            events
                .borrow_mut()
                .push(Array(vec![s("enter"), held(), busy(&path)]));
            exit().unwrap();
            events
                .borrow_mut()
                .push(Array(vec![s("exit"), held(), busy(&path)]));
            vec![Null]
        }
        Err(err) => vec![
            s(&err.code()),
            err.status.map_or(Null, |status| num(status.into())),
            s(&err.message),
        ],
    });
    Array(vec![
        first,
        guarded,
        Array(events.into_inner()),
        held(),
        s(""),
        s(""),
    ])
}

#[test]
// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn route_and_owner_lock() {
    super::python_version::require_python();
    let (mut rng, n) = corpus();
    let home = Temp::new();
    let cases = (0..n + 32)
        .map(|index| request(&mut rng, index, &home.0))
        .collect::<Vec<_>>();
    let expected = oracle(
        include_str!("../server_control.pyfragment"),
        &home.0,
        &cases,
    );
    for (index, (case, result)) in cases.iter().zip(expected).enumerate() {
        assert_eq!(run(&home.0, case), result, "case {index}: {case:?}");
    }
}
