pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, peer_feed::app_version};
use std::fs;
use suite_oracle::{corpus, Oracle};

const SCRIPT: &str = include_str!("peer_plist.pyfragment");

// peer_feed.py: def app_version(here=None)
fn compare(oracle: &mut Oracle, case: Value) -> (Value, Value) {
    let expected = oracle.ask(&case);
    let actual = app_version(&oracle.home.join("Resources")).map_or(Value::Null, Value::string);
    (actual, expected)
}

#[test]
// peer_feed.py: def app_version(here=None)
fn verified_files() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut mismatches = vec![];
    for index in 1..=6 {
        let (got, want) = compare(&mut oracle, Value::integer(index));
        if got != want {
            mismatches.push((index, got, want));
        }
    }
    assert!(mismatches.is_empty(), "(row, Rust, Python): {mismatches:?}");
}

#[test]
// peer_feed.py: def app_version(here=None)
fn mutated_files() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, cases) = corpus(256);
    let count = oracle.ask(&Value::Null);
    let Value::Integer(n) = &count else {
        panic!("fixture count")
    };
    let count: usize = n.parse().unwrap();
    let root = oracle.home.join("Resources");
    let mut failures = vec![];
    let mut check = |bytes: &[u8], i: usize| {
        fs::write(root.join("Info.plist"), bytes).unwrap();
        let (got, want) = compare(&mut oracle, Value::Bool(false));
        if got != want && failures.len() < 12 {
            failures.push((
                i,
                got,
                want,
                String::from_utf8_lossy(bytes)
                    .chars()
                    .take(190)
                    .collect::<String>(),
            ));
        }
    };
    let fixtures: Vec<_> = (0..count)
        .map(|i| fs::read(root.join(i.to_string())).unwrap())
        .collect();
    for (i, bytes) in fixtures.iter().enumerate() {
        check(bytes, i);
    }
    for i in 0..cases {
        let mut data = fixtures[i % 2].clone();
        let index = rng.below(data.len());
        match rng.below(4) {
            0 => data.truncate(index),
            1 => data[index] ^= 1 << rng.below(8),
            2 => data[index] = rng.below(256) as u8,
            _ => {
                data.remove(index);
            }
        }
        check(&data, i + count);
    }
    assert!(
        failures.is_empty(),
        "(case, Rust, Python, data): {failures:?}"
    );
}
