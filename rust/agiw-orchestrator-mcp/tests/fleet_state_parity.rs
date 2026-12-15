mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::fleet_state;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"import json,sys
sys.path.insert(0,sys.argv[1])
import fleet_state as f
for line in sys.stdin:
 x=json.loads(line)
 if isinstance(x,dict) and x.get('__summary__'):
  y=f._compose_summary(x['lanes'],x['counts'],x['partial'],x['registry'])
 elif isinstance(x,dict) and x.get('__build__'):
  y=f.build_fleet_state(x['snapshot'],x.get('inference'),x['now'])
 else: y=f._coverage(x)
 print(json.dumps(y,sort_keys=True,separators=(',',':')))
"#;

#[test]
// fleet_state.py: def _coverage(lanes)
fn coverage_matches_python() {
    python_version::require_python();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut rng = XorShift64Star::new(
        std::env::var("AGIW_FUZZ_SEED")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0x464c_4545_5453_5441),
    );
    let cases = std::env::var("AGIW_FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(512);
    let states = [
        "endpoint answering",
        "endpoint unavailable",
        "stale",
        "unknown",
        "other",
    ];
    let mut lanes = Vec::new();
    for _ in 0..cases {
        let n = rng.below(8);
        let mut lane = Vec::new();
        for _ in 0..n {
            lane.push(Value::object(vec![
                ("state", Value::string(rng.choice(&states))),
                ("noise", Value::string(&soup(&mut rng, 3))),
            ]));
        }
        lanes.push(Value::Array(lane));
    }
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 root"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut input = String::new();
    for case in &lanes {
        input.push_str(&json::dumps(case, json::DUMPS_COMPACT));
        input.push('\n');
    }
    child
        .stdin
        .take()
        .expect("oracle stdin")
        .write_all(input.as_bytes())
        .expect("oracle input");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle error: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = String::from_utf8(output.stdout).expect("UTF-8 output");
    let lines: Vec<&str> = expected.lines().collect();
    assert_eq!(lines.len(), lanes.len(), "oracle output line count");
    for (case, line) in lanes.iter().zip(lines) {
        let actual = fleet_state::coverage(match case {
            Value::Array(values) => values,
            _ => unreachable!(),
        });
        let parsed = match json::loads(line, json::LOADS) {
            Parsed::Value(v) => v,
            other => panic!("oracle JSON {other:?}"),
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&parsed, json::DUMPS_COMPACT_SORTED)
        );
    }
}

#[test]
// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn build_matches_python_fixtures() {
    python_version::require_python();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let cases = [
        (Value::object(vec![]), Value::object(vec![]), 100.0),
        (
            Value::object(vec![
                ("host", Value::string("windows")),
                ("platform", Value::string("windows")),
            ]),
            Value::object(vec![(
                "nodes",
                Value::Array(vec![Value::object(vec![
                    ("id", Value::string("gpu")),
                    ("machine", Value::string("pc")),
                    ("modelId", Value::string("m")),
                    ("health", Value::string("ok")),
                    ("observedAt", Value::string("1970-01-01T00:01:30Z")),
                ])]),
            )]),
            100.0,
        ),
        (
            Value::object(vec![]),
            Value::object(vec![(
                "nodes",
                Value::Array(vec![Value::object(vec![
                    ("id", Value::string("lane")),
                    ("reason", Value::string("refused")),
                    ("observedAt", Value::string("1970-01-01T00:01:30Z")),
                ])]),
            )]),
            100.0,
        ),
        (
            Value::object(vec![]),
            Value::object(vec![
                (
                    "nodes",
                    Value::Array(vec![Value::object(vec![
                        ("id", Value::string("lane")),
                        ("reason", Value::string("no_models")),
                        ("observedAt", Value::string("1970-01-01T00:01:30Z")),
                    ])]),
                ),
                (
                    "remoteMachines",
                    Value::object(vec![("state", Value::string("configured"))]),
                ),
                ("observedAt", Value::string("1970-01-01T00:01:35Z")),
            ]),
            100.0,
        ),
    ];
    let mut inputs = String::new();
    for (snapshot, inference, now) in &cases {
        inputs.push_str(&json::dumps(
            &Value::object(vec![
                ("__build__", Value::Bool(true)),
                ("snapshot", snapshot.clone()),
                ("inference", inference.clone()),
                ("now", Value::Float(*now)),
            ]),
            json::DUMPS_COMPACT,
        ));
        inputs.push('\n');
    }
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 root"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    child
        .stdin
        .take()
        .expect("oracle stdin")
        .write_all(inputs.as_bytes())
        .expect("oracle input");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), cases.len());
    for ((snapshot, inference, now), line) in cases.iter().zip(lines) {
        let actual = fleet_state::build_fleet_state(snapshot, Some(inference), Some(*now));
        let expected = match json::loads(line, json::LOADS) {
            Parsed::Value(v) => v,
            other => panic!("oracle JSON {other:?}"),
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
            "snapshot {}",
            json::dumps(snapshot, json::DUMPS_COMPACT)
        );
    }
}

#[test]
// fleet_state.py: def _compose_summary(lanes, counts, registry_partial, registry)
fn summary_rounding_and_annotations_match_python() {
    python_version::require_python();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let ages = [Value::Float(12.5), Value::Float(12.9), Value::integer(23)];
    let cases: Vec<Value> = ages
        .into_iter()
        .map(|age| {
            let lane = Value::object(vec![
                ("state", Value::string("stale")),
                ("label", Value::integer(4)),
                ("id", Value::Bool(true)),
                ("ageSeconds", age),
                ("evidence", Value::object(vec![])),
            ]);
            Value::object(vec![
                ("__summary__", Value::Bool(true)),
                ("lanes", Value::Array(vec![lane])),
                (
                    "counts",
                    Value::object(vec![
                        ("lanes", Value::integer(1)),
                        ("answering", Value::integer(0)),
                    ]),
                ),
                ("partial", Value::Bool(false)),
                ("registry", Value::Null),
            ])
        })
        .collect();
    let mut input = String::new();
    for c in &cases {
        input.push_str(&json::dumps(c, json::DUMPS_COMPACT));
        input.push('\n');
    }
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 root"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("input");
    let output = child.wait_with_output().expect("output");
    assert!(
        output.status.success(),
        "oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8");
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), cases.len());
    for (case, line) in cases.iter().zip(lines) {
        let lane = match case.get("lanes").unwrap() {
            Value::Array(v) => v,
            _ => unreachable!(),
        };
        let actual =
            fleet_state::compose_summary(lane, case.get("counts").unwrap(), false, &Value::Null);
        let expected = match json::loads(line, json::LOADS) {
            Parsed::Value(Value::String(s)) => s,
            other => panic!("oracle output {other:?}"),
        };
        assert_eq!(actual, expected);
    }
}
