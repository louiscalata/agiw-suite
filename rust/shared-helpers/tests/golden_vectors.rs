use agiw_shared_helpers::{peer_iso, utc_iso, TimestampError, TimestampInput};
use serde::Deserialize;
use std::{fs, path::PathBuf};

#[derive(Deserialize)]
struct Vectors {
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    name: String,
    input: serde_json::Value,
    expected: Expected,
}
#[derive(Deserialize)]
struct Expected {
    utc_iso: Outcome,
    peer_iso: Outcome,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Outcome {
    Value { value: String },
    Error { code: String },
}

fn compare(name: &str, which: &str, actual: Result<String, TimestampError>, expected: Outcome) {
    match (actual, expected) {
        (Ok(actual), Outcome::Value { value }) => assert_eq!(actual, value, "case {name}: {which}"),
        (Err(actual), Outcome::Error { code }) => {
            assert_eq!(actual.code(), code, "case {name}: {which}")
        }
        (actual, expected) => {
            panic!("case {name}: {which}: outcome mismatch: {actual:?} vs {expected:?}")
        }
    }
}

#[test]
fn timestamp_vectors_match() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test_support/fixtures/shared-helper-timestamps.json");
    let vectors: Vectors =
        serde_json::from_slice(&fs::read(path).expect("read vectors")).expect("parse vectors");
    assert_eq!(vectors.cases.len(), 29, "fixture case count changed");
    let mut matched = 0;
    for case in vectors.cases {
        let descriptor = serde_json::to_string(&case.input).expect("serialize descriptor");
        let input = TimestampInput::from_json(&descriptor)
            .unwrap_or_else(|e| panic!("case {}: {e}", case.name));
        compare(
            &case.name,
            "utc_iso",
            utc_iso(&input),
            case.expected.utc_iso,
        );
        compare(
            &case.name,
            "peer_iso",
            peer_iso(&input),
            case.expected.peer_iso,
        );
        matched += 1;
    }
    println!("golden vectors: {matched} of 29 cases matched (utc_iso and peer_iso)");
    assert_eq!(matched, 29);
}

#[test]
fn frozen_contract_count_is_thirteen() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test_support/fixtures/shared-helper-frozen-contracts.json");
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("read contracts")).expect("parse contracts");
    assert_eq!(json["contracts"].as_array().map(Vec::len), Some(13));
}
