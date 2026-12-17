mod fuzz_support;
mod python_version;
#[path = "live_feed/sources.rs"]
mod sources;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::inference_collect::Outcome;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::live_feed::{
    fingerprint, paths, replace_sources, shift_ages, Fingerprint, Fingerprints, LiveFeed,
};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
                    name.clone(),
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
                    group,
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
        &format!("{}AgeSeconds", soup(rng, 4)),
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
    let fields = Array(groups.iter().cloned().map(Value::String).collect());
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
        Array(changed.into_iter().map(Value::String).collect()),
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

#[test]
// live_feed.py: def overlay(self, snapshot, groups, now=None)
fn live_feed_parity() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x51A6_3321, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128_usize, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let temp = Temp(mkdtemp("live-feed-"));
    let home = &temp.0;
    let router = home.join(".local/state/codemode-router");
    fs::create_dir_all(router.join("active")).unwrap();
    symlink("missing", router.join("policy.json")).unwrap();
    let mut feed = LiveFeed::from_home(home);
    let mut child = ChildGuard(
        Command::new("python3")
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
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = child.0.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
    for case in 0..16 + count {
        let (request, expected) = check(&mut feed, home, &mut rng, case);
        writeln!(stdin, "{}", json::dumps(&request, json::DUMPS_COMPACT)).unwrap();
        let mut line = String::new();
        if stdout.read_line(&mut line).unwrap() == 0 {
            let mut errors = String::new();
            child
                .0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut errors)
                .unwrap();
            panic!("oracle stopped early: {errors}");
        }
        assert_eq!(
            line,
            json::dumps(&expected, json::DUMPS_COMPACT) + "\n",
            "case {case}, seed {seed}"
        );
    }
    drop(stdin);
    let mut extra = String::new();
    stdout.read_to_string(&mut extra).unwrap();
    let mut errors = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut errors)
        .unwrap();
    assert_eq!(child.0.wait().unwrap().code(), Some(0), "{errors}");
    assert_eq!((extra, errors), (String::new(), String::new()));
}
