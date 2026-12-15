mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::client_models::{
    collect_claude_subagents, model, normalize_claude_subagent_hook, project, read_subagent_feed,
    subagent_unknown, timestamp,
};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

// client_models.py: def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Integer(text) => text.parse().ok(),
        Value::Float(number) => Some(*number),
        _ => None,
    }
}

const ORACLE: &str = r#"
import json, sys, pathlib
sys.path.insert(0, sys.argv[1])
import client_models as cm
for line in sys.stdin:
 c=json.loads(line)
 try:
  if c['kind']=='model': answer=cm._model(c['value'])
  elif c['kind']=='timestamp': answer=cm._timestamp(c['value'])
  elif c['kind']=='normalize': answer=cm.normalize_claude_subagent_hook(c['payload'], __import__('datetime').datetime.fromisoformat(c['at'].replace('Z','+00:00')))
  elif c['kind']=='unknown': answer=cm._subagent_unknown(c['reason'], age=c['age'], complete=c['complete'], owner=c['owner'])
  elif c['kind']=='collect_unconfigured': answer=cm.collect_claude_subagents(c['now'])
  elif c['kind']=='collect_bad_feed': answer=cm.collect_claude_subagents(c['now'],feed_path=pathlib.Path('/dev/null'),owner_session_id='owner-1',source_complete=True)
  elif c['kind']=='read_bad_feed': answer=cm._read_subagent_feed(pathlib.Path('/dev/null'))
  else: answer=cm._project(c['client'], c['observations'], c['now'])
  result={'ok':answer}
 except Exception as exc: result={'error':type(exc).__name__.upper()}
 print(json.dumps(result,sort_keys=True,separators=(',',':')))
"#;

fn oracle(cases: &[Value]) -> Vec<Value> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut child = Command::new("python3")
        .args(["-I", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 root"))
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut input = String::new();
    for case in cases {
        input.push_str(&json::dumps(case, json::DUMPS_COMPACT));
        input.push('\n');
    }
    child
        .stdin
        .take()
        .expect("oracle stdin")
        .write_all(input.as_bytes())
        .expect("feed oracle");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value) => value.get("ok").cloned().unwrap_or_else(|| {
                Value::object(vec![(
                    "error",
                    value.get("error").expect("oracle result").clone(),
                )])
            }),
            other => panic!("oracle JSON: {other:?}"),
        })
        .collect()
}

fn run(case: &Value) -> Value {
    match case
        .get("kind")
        .and_then(|v| {
            if let Value::String(s) = v {
                Some(s.as_str())
            } else {
                None
            }
        })
        .expect("kind")
    {
        "model" => model(case.get("value").expect("value")).map_or(Value::Null, Value::String),
        "timestamp" => {
            timestamp(case.get("value").expect("value")).map_or(Value::Null, Value::Float)
        }
        "normalize" => normalize_claude_subagent_hook(
            case.get("payload").expect("payload"),
            match case.get("at").expect("at") {
                Value::String(s) => s,
                _ => panic!("at"),
            },
        )
        .unwrap_or_else(|error| Value::object(vec![("error", Value::string(error))])),
        "unknown" => subagent_unknown(
            match case.get("reason").expect("reason") {
                Value::String(s) => s,
                _ => panic!("reason"),
            },
            numeric(case.get("age").expect("age")),
            matches!(case.get("complete"), Some(Value::Bool(true))),
            match case.get("owner").expect("owner") {
                Value::String(s) => Some(s.as_str()),
                Value::Null => None,
                _ => panic!("owner"),
            },
        ),
        "collect_unconfigured" => collect_claude_subagents(
            numeric(case.get("now").expect("now")).expect("now"),
            None,
            None,
            false,
        ),
        "collect_bad_feed" => collect_claude_subagents(
            numeric(case.get("now").expect("now")).expect("now"),
            Some(std::path::Path::new("/dev/null")),
            Some("owner-1"),
            true,
        ),
        "read_bad_feed" => read_subagent_feed(std::path::Path::new("/dev/null")).map_or_else(
            |error| {
                Value::object(vec![(
                    "error",
                    Value::string(if error == "VALUEERROR" {
                        "VALUEERROR"
                    } else {
                        "OSError"
                    }),
                )])
            },
            |_| Value::Null,
        ),
        "project" => {
            let client = match case.get("client").expect("client") {
                Value::String(s) => s.as_str(),
                _ => panic!("client"),
            };
            let now = match case.get("now").expect("now") {
                Value::Float(n) => *n,
                Value::Integer(s) => s.parse().expect("numeric now"),
                _ => panic!("now"),
            };
            let observations = match case.get("observations").expect("observations") {
                Value::Array(rows) => rows
                    .iter()
                    .map(|row| match row {
                        Value::Array(fields) => fields.clone(),
                        _ => panic!("observation"),
                    })
                    .collect::<Vec<_>>(),
                _ => panic!("observations"),
            };
            let (row, source) = project(client, &observations, now);
            Value::Array(vec![row, source])
        }
        other => panic!("unknown kind {other}"),
    }
}

#[test]
// client_models.py: def _model(value: Any) -> str | None; def _timestamp(value: Any) -> float | None; def _project(client: str, observations: list[tuple], now: float) -> tuple[dict, dict]
fn client_models_match_python() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xC11E_1701, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    let mut boundaries = vec![
        String::new(),
        "a".to_string(),
        "A/1".to_string(),
        "1".repeat(160),
        "1".repeat(161),
        "_bad".to_string(),
        "a b".to_string(),
        "é".to_string(),
    ];
    for text in boundaries.drain(..) {
        cases.push(Value::object(vec![
            ("kind", Value::string("model")),
            ("value", Value::string(&text)),
        ]));
    }
    for value in [
        Value::Null,
        Value::Bool(true),
        Value::integer(946684800),
        Value::integer(4102444800),
        Value::integer(1_700_000_000_000),
        Value::Float(f64::INFINITY),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("timestamp")),
            ("value", value),
        ]));
    }
    for value in [
        Value::string("2000-01-01T00:00:00Z"),
        Value::string("2000-01-01T00:00:00.125+02:30"),
        Value::string("2000-01-01T00:00:00"),
        Value::string("bad"),
        Value::integer(946684799),
        Value::integer(4102444801),
        Value::integer(100_000_000_000),
        Value::Float(1_700_000_000.125),
        Value::Float(f64::NAN),
        Value::Array(Vec::new()),
        Value::object(Vec::new()),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("timestamp")),
            ("value", value),
        ]));
    }
    for value in [
        Value::Bool(false),
        Value::integer(1),
        Value::string("a\n"),
        Value::string("é"),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("model")),
            ("value", value),
        ]));
    }
    cases.push(Value::object(vec![
        ("kind", Value::string("normalize")),
        ("at", Value::string("2026-12-15T12:00:00Z")),
        (
            "payload",
            Value::object(vec![
                ("hook_event_name", Value::string("SubagentStart")),
                ("session_id", Value::string("owner-1")),
                ("agent_id", Value::string("agent-1")),
                ("agent_type", Value::string("worker")),
            ]),
        ),
    ]));
    cases.push(Value::object(vec![
        ("kind", Value::string("unknown")),
        ("reason", Value::string("test")),
        ("age", Value::Float(0.0)),
        ("complete", Value::Bool(true)),
        ("owner", Value::string("owner-1")),
    ]));
    cases.push(Value::object(vec![
        ("kind", Value::string("collect_unconfigured")),
        ("now", Value::Float(1_800_000_000.0)),
    ]));
    cases.push(Value::object(vec![
        ("kind", Value::string("collect_bad_feed")),
        ("now", Value::Float(1_800_000_000.0)),
    ]));
    cases.push(Value::object(vec![(
        "kind",
        Value::string("read_bad_feed"),
    )]));
    for age in [0.0, 0.0625, 0.1265, 1000.0005, -0.0, 0.0, 1e300] {
        let when = 1_700_000_000.0;
        let now = when + age;
        let fields = vec![
            Value::string("edge-model"),
            Value::Float(when),
            Value::string("edge-source"),
        ];
        cases.push(Value::object(vec![
            ("kind", Value::string("project")),
            ("client", Value::string("codex")),
            ("now", Value::Float(now)),
            ("observations", Value::Array(vec![Value::Array(fields)])),
        ]));
    }
    for _ in 0..count {
        if rng.below(2) == 0 {
            let value = if rng.below(4) == 0 {
                Value::integer((rng.next_u64() % 5_000_000_000) as i128)
            } else {
                Value::string(&soup(&mut rng, 6))
            };
            cases.push(Value::object(vec![
                (
                    "kind",
                    Value::string(if matches!(value, Value::String(_)) {
                        "model"
                    } else {
                        "timestamp"
                    }),
                ),
                ("value", value),
            ]));
        } else {
            let clients = ["codex", "claude", "opencode", "cursor", "grok"];
            let mut observations = Vec::new();
            for _ in 0..rng.below(7) {
                let mut fields = vec![
                    Value::string(&format!("model{}", rng.below(4))),
                    Value::Float(1_700_000_000.0 + rng.below(1000) as f64),
                    Value::string("source"),
                ];
                if rng.below(2) != 0 {
                    fields.push(Value::string(if rng.below(2) == 0 {
                        "observed"
                    } else {
                        "configured"
                    }));
                }
                observations.push(Value::Array(fields));
            }
            cases.push(Value::object(vec![
                ("kind", Value::string("project")),
                ("client", Value::string(clients[rng.below(clients.len())])),
                (
                    "now",
                    Value::Float(1_700_001_000.0 + if rng.below(2) == 0 { 0.0 } else { 0.0625 }),
                ),
                ("observations", Value::Array(observations)),
            ]));
        }
    }
    let expected = oracle(&cases);
    for (case, py) in cases.iter().zip(expected) {
        let rust = run(case);
        assert_eq!(
            json::dumps(&rust, json::DUMPS_COMPACT_SORTED),
            json::dumps(&py, json::DUMPS_COMPACT_SORTED),
            "case {}",
            json::dumps(case, json::DUMPS_COMPACT_SORTED)
        );
    }
}
