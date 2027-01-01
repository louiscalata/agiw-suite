mod fuzz_support;
pub mod oracle_io;
mod python_version;
#[path = "live_feed/sources.rs"]
mod sources;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, s};
use agiw_orchestrator_mcp::inference_collect::Outcome;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::live_feed::{
    fingerprint, paths, replace_sources, shift_ages, Fingerprint, Fingerprints, LiveFeed,
};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Temp(PathBuf);

impl Drop for Temp {
    // live_feed.py: def _paths()
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// live_feed.py: def fingerprint(path)
fn print_value(v: Option<Fingerprint>) -> Value {
    v.map_or(Null, |(nanos, size, ino)| {
        Array(vec![
            Value::integer(nanos),
            Value::integer(size.into()),
            Value::integer(ino.into()),
        ])
    })
}

// live_feed.py: def fingerprints(self)
fn prints(v: &Fingerprints) -> Value {
    Object(
        v.iter()
            .map(|(name, values)| {
                (
                    name.into(),
                    Array(values.iter().copied().map(print_value).collect()),
                )
            })
            .collect(),
    )
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn capture(value: Outcome<Value>) -> Value {
    Array(match value {
        Ok(result) => vec![result],
        Err(e) => vec![s(e.code), s(&e.message)],
    })
}

// live_feed.py: def _paths()
fn path_values(home: &Path) -> Value {
    Object(
        paths(home)
            .into_iter()
            .map(|(group, paths)| {
                (
                    group.into(),
                    Array(paths.iter().map(|v| s(v.to_str().unwrap())).collect()),
                )
            })
            .collect(),
    )
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn check(
    feed: &mut LiveFeed<'_>,
    home: &Path,
    rng: &mut XorShift64Star,
    case: usize,
) -> (Value, Value) {
    let watched = paths(home);
    let path = &watched[case % 3].1[if case % 3 == 2 { (case / 3) % 9 } else { 0 }];
    if case.is_multiple_of(5) && !path.is_symlink() && !path.is_dir() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'!'; case % 71 + 1]).unwrap();
    }
    let ages = [
        Bool(true),
        Null,
        Value::integer(4),
        Float(-2.125),
        Value::integer(1 << 76),
        Array(vec![Value::object(vec![(
            "logAgeSeconds",
            Value::integer(3),
        )])]),
    ];
    let delta = match case {
        0 => Value::integer(1),
        1 => Null,
        2 => Float(f64::INFINITY),
        _ => Float(rng.below(10000) as f64 / 113.0 - 3.0),
    };
    let now = match case {
        0 => Value::integer(10),
        1 => Value::integer(0),
        2 => Float(10.0000005),
        3 => Float(1e30),
        4 => Value::integer(999999999999),
        _ => Float(10.0 + rng.below(2000) as f64 / 1000.0),
    };
    let mut base = Value::object(vec![
        ("sampledAt", Value::integer(9)),
        ("ageSeconds", rng.choice(&ages).clone()),
        (
            "sources",
            Array(vec![
                Value::object(vec![("id", s("jobs")), ("ageSeconds", Value::integer(1))]),
                Value::object(vec![("id", Bool(false))]),
                Object(vec![]),
            ]),
        ),
        (
            "windowsWorker",
            Value::object(vec![("expiresInSeconds", Value::integer(2))]),
        ),
        (
            "pair",
            Value::object(vec![(
                "nodes",
                Array(vec![Value::object(vec![
                    ("lastSeenAgeSeconds", Float(12.25)),
                    ("pairClaimLoadedModels", Array(vec![s("a")])),
                ])]),
            )]),
        ),
        (
            "nested",
            Array(vec![Value::object(vec![
                ("expiresInSeconds", Float(0.25)),
                ("ageSeconds", Bool(true)),
            ])]),
        ),
    ]);
    base.set(
        format!("{}AgeSeconds", soup(rng, 4)),
        rng.choice(&ages).clone(),
    );
    match case {
        5 => base.set("sampledAt", Null),
        6 => base.set(
            "pair",
            Value::object(vec![("nodes", Array(vec![Value::integer(1)]))]),
        ),
        7 => base.set("sources", Array(vec![s("bad")])),
        8 => base.set(
            "sources",
            Array(vec![Value::object(vec![("id", Object(vec![]))])]),
        ),
        9 => base.set("sources", Null),
        10 => base = Object(vec![]),
        11 => base.set("windowsWorker", Null),
        12 => base.set("pair", Null),
        13 => base.set("ageSeconds", Value::Integer("9".repeat(500))),
        14 => base.set("sampledAt", Float(-1.2)),
        15 => base.set("sampledAt", Bool(false)),
        _ => {}
    }
    let mut groups = vec![];
    for (group, _) in &watched {
        if case < 16 || rng.below(2) == 0 {
            groups.push(group.clone());
        }
    }
    if case.is_multiple_of(2) {
        groups.push("extra".into());
    }
    let fields = Array(groups.iter().cloned().map(Value::string).collect());
    let cached = if case.is_multiple_of(3) {
        Null
    } else {
        Value::object(vec![("state", s("fresh"))])
    };
    let activity = Value::object(vec![
        ("runs", Array(vec![Value::integer(1)])),
        (
            "sources",
            Array(vec![Value::object(vec![("id", s("activity"))])]),
        ),
    ]);
    let fresh = vec![
        Value::object(vec![("id", Value::integer(0))]),
        Object(vec![]),
    ];
    let request = Array(vec![
        base.clone(),
        now.clone(),
        fields,
        delta.clone(),
        Array(fresh.clone()),
        cached.clone(),
        activity.clone(),
        s(path.to_str().unwrap()),
    ]);
    let mut readers = sources::Fixture {
        cached,
        activity,
        trace: Vec::new(),
    };
    let overlay = capture(feed.overlay(&base, &groups, Some(&now), &mut readers));
    let shifted = capture(shift_ages(&mut base.clone(), &delta).cloned());
    let replaced = capture(replace_sources(
        base.get("sources").unwrap_or(&Array(vec![])),
        &fresh,
    ));
    let (changed, baseline) = feed.changed().unwrap();
    let changes = Array(vec![
        Array(changed.into_iter().map(Value::string).collect()),
        prints(&baseline),
    ]);
    feed.set_baseline(baseline);
    let result = Array(vec![
        path_values(home),
        print_value(fingerprint(path)),
        prints(&feed.fingerprints().unwrap()),
        changes,
        Null,
        shifted,
        replaced,
        overlay,
        Array(readers.trace),
        base,
    ]);
    (request, Array(vec![result, s(""), s("")]))
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn oracle(home: &Path) -> oracle_io::Oracle {
    oracle_io::Oracle::new(
        Command::new(oracle_io::python())
            .args(["-I", "-B", "-c", include_str!("live_feed.pyfragment")])
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .canonicalize()
                    .unwrap(),
            )
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home),
    )
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn router_overlay_refreshes_inventory_and_preserves_activity() {
    python_version::require_python();
    let temp = Temp(mkdtemp("live-feed-router-").expect("mkdtemp"));
    let mut pipe = oracle(&temp.0);
    let base = Value::object(vec![
        ("sampledAt", Float(1000.0)),
        (
            "sources",
            Array(vec![Value::object(vec![
                ("id", s("pipeline-router")),
                ("state", s("stale")),
                ("ageSeconds", Value::integer(40)),
            ])]),
        ),
    ]);
    let now = Float(1000.4);
    let request = Value::object(vec![
        ("base", base.clone()),
        ("now", now.clone()),
        ("wall", Float(1003.9)),
    ]);
    let line = pipe.ask(&json::dumps(&request, json::DUMPS_COMPACT));
    pipe.finish();
    let json::Parsed::Value(expected) = json::loads(&line, json::LOADS) else {
        panic!("invalid overlay oracle reply: {line}");
    };
    // Inject the raw collector response, then compare both the published snapshot
    // and the arguments Rust actually passed to the collector against Python.
    let collected = &array(&array(&expected)[0])[0];
    let mut readers = sources::Fixture {
        cached: Null,
        activity: collected.clone(),
        trace: vec![],
    };
    let overlay = LiveFeed::from_home(&temp.0)
        .overlay(&base, &["router".into()], Some(&now), &mut readers)
        .unwrap();
    assert_eq!(overlay.get("fullSampledAt"), base.get("sampledAt"));
    let result = Array(vec![readers.activity, overlay, Array(readers.trace)]);
    let actual = Array(vec![result, s(""), s("")]);
    assert_eq!(json::dumps(&actual, json::DUMPS_COMPACT) + "\n", line);
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn live_feed_parity() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x51A6_3321, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128_usize, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let temp = Temp(mkdtemp("live-feed-").expect("mkdtemp"));
    let home = &temp.0;
    let router = home.join(".local/state/codemode-router");
    fs::create_dir_all(router.join("active")).unwrap();
    symlink("missing", router.join("policy.json")).unwrap();
    let mut feed = LiveFeed::from_home(home);
    let mut pipe = oracle(home);
    for case in 0..16 + count {
        let (request, expected) = check(&mut feed, home, &mut rng, case);
        let line = pipe.ask(&json::dumps(&request, json::DUMPS_COMPACT));
        assert_eq!(
            line,
            json::dumps(&expected, json::DUMPS_COMPACT) + "\n",
            "case {case}, seed {seed}"
        );
    }
    pipe.finish();
}

// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn check_depth(now: Option<f64>, first_error: usize) {
    python_version::require_python();
    let mut pipe = oracle_io::Oracle::new(
        Command::new(oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("live_feed_depth.pyfragment"),
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap()),
    );
    let feed = LiveFeed::new(|| Ok(vec![]));
    let mut readers = sources::Fixture {
        cached: Null,
        activity: Null,
        trace: vec![],
    };
    let mut mismatches = vec![];
    for (shape, leaf, extra) in [
        ("array", Null, 0),
        ("object", Null, 0),
        ("mixed", Null, 0),
        ("rows", Null, 2),
        ("empty list", Array(vec![]), 0),
        ("empty dict", Object(vec![]), 0),
        (
            "age",
            Value::object(vec![("ageSeconds", Float(3.0))]),
            usize::from(now.is_some()),
        ),
        (
            "boolean",
            Value::object(vec![("ageSeconds", Bool(true))]),
            1,
        ),
    ] {
        let limit = first_error - extra;
        for depth in [limit - 2, limit - 1, limit, limit + 1, 9990] {
            let mut x = leaf.clone();
            for i in 0..depth {
                x = if shape == "object" || (shape == "mixed" && i % 2 == 0) {
                    Value::object(vec![("x", x)])
                } else {
                    Array(vec![x])
                };
            }
            if shape == "rows" {
                x = Array(vec![Value::object(vec![("x", x)])]);
            }
            let mut snapshot = Value::object(vec![
                ("sampledAt", Float(1.0)),
                ("ageSeconds", Float(1.0)),
                ("x", x),
                ("expiresInSeconds", Value::integer(2)),
            ]);
            let request = Array(vec![now.map_or(Null, Float), snapshot.clone()]);
            let expected = pipe.ask(&json::dumps(&request, json::DUMPS_COMPACT));
            let result = match now {
                Some(t) => feed.overlay(&snapshot, &[], Some(&Float(t)), &mut readers),
                None => shift_ages(&mut snapshot, &Float(1.0)).cloned(),
            };
            let actual = Array(vec![capture(result), snapshot]);
            if json::dumps(&actual, json::DUMPS_COMPACT) + "\n" != expected {
                mismatches.push((shape, depth));
            }
        }
    }
    pipe.finish();
    assert!(mismatches.is_empty(), "depth mismatches: {mismatches:?}");
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn overlay_copy_depth() {
    check_depth(Some(2.0), 496);
}

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn overlay_copy_depth_before_future_check() {
    check_depth(Some(0.0), 496);
}

#[test]
// live_feed.py: def shift_ages(value, delta)
fn shift_ages_depth() {
    check_depth(None, 994);
}
