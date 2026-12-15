mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::machine_state;
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import machine_state as m
for line in sys.stdin:
 c=json.loads(line); v=c.get('value'); k=c['kind']
 if k=='finite': a=m.finite_number(v)
 elif k=='platform': a=m.platform_name(v)
 elif k=='utc': a=m.utc_iso(v)
 elif k=='utc_ms': a=m.utc_iso_milliseconds(v)
 elif k=='age': a=m.observation_age(v,c['now'])
 elif k=='counts': a=m._local_model_counts(v,c['cli_live'])
 elif k=='summary': a=m.machine_summary(c['host'],c['platform'],v,now=c['now'],trust=c['trust'])
 elif k=='local': a=m.local_summary(v)
 elif k=='peers': a=m.machines_summary(v,c['peers'])
 elif k=='expire': a=m.expire_machines(v,c['now'])
 elif k=='root': a=str(m.find_jaryo_root(c['path']))
 print(json.dumps({'ok':a},sort_keys=True,separators=(',',':')))
"#;

// machine_state.py: def finite_number(value)
fn oracle(cases: &[Value]) -> Vec<Value> {
    python_version::require_python();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root)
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
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write oracle input");
    let out = child.wait_with_output().expect("oracle output");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            json::Parsed::Value(v) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
// machine_state.py: def observation_age(report, now)
fn timestamp_age_count_and_summary_match_python() {
    python_version::require_python();
    let mut cases = Vec::new();
    for n in [-1.25, 0.0, 0.0000005, 1.25, 1_700_000_000.123456] {
        cases.push(Value::object(vec![
            ("kind", Value::string("utc")),
            ("value", Value::Float(n)),
        ]));
        cases.push(Value::object(vec![
            ("kind", Value::string("utc_ms")),
            ("value", Value::Float(n)),
        ]));
    }
    for (report, now) in [
        (
            r#"{"observedAt":"2024-01-01T00:00:00Z","ageSeconds":99}"#,
            1704067202.0,
        ),
        (
            r#"{"observedAt":"2024-01-01T00:00:00" ,"ageSeconds":4}"#,
            1704067202.0,
        ),
        (r#"{"ageSeconds":4}"#, 10.0),
        (r#"{"observedAt":4,"ageSeconds":4}"#, 10.0),
    ] {
        let value = match json::loads(report, json::LOADS) {
            json::Parsed::Value(v) => v,
            _ => panic!("json"),
        };
        cases.push(Value::object(vec![
            ("kind", Value::string("age")),
            ("value", value.clone()),
            ("now", Value::Float(now)),
            ("unused", Value::Null),
        ]));
    }
    for (rows, live) in [
        (r#"[]"#, false),
        (
            r#"[{"modelKey":"m","loaded":true,"source":"lms-ps","state":"idle","instanceId":"a","loadedInstanceIds":["a"]},{"modelKey":"m","loaded":true,"source":"api"}]"#,
            true,
        ),
        (r#"[{"loaded":false},{"loaded":null}]"#, false),
    ] {
        let value = match json::loads(rows, json::LOADS) {
            json::Parsed::Value(v) => v,
            _ => panic!("json"),
        };
        cases.push(Value::object(vec![
            ("kind", Value::string("counts")),
            ("value", value),
            ("cli_live", Value::Bool(live)),
        ]));
    }
    for report in [
        r#"{"health":"ok","ageSeconds":0,"modelsComplete":true,"models":[{"loadedState":"loaded","activity":"busy"}],"handsOff":true,"promptTokensPerSecond":2}"#,
        r#"{"health":"down","ageSeconds":0}"#,
        r#"{"health":"degraded","ageSeconds":0}"#,
    ] {
        let value = match json::loads(report, json::LOADS) {
            json::Parsed::Value(v) => v,
            _ => panic!("json"),
        };
        cases.push(Value::object(vec![
            ("kind", Value::string("summary")),
            ("value", value),
            ("host", Value::string("h")),
            ("platform", Value::string("windows")),
            ("now", Value::Float(10.0)),
            ("trust", Value::string("authenticated")),
        ]));
    }
    let expected = oracle(&cases);
    for (case, want) in cases.iter().zip(expected) {
        let kind = match case.get("kind") {
            Some(Value::String(s)) => s.as_str(),
            _ => panic!("kind"),
        };
        let v = case.get("value").expect("value");
        let answer = match kind {
            "utc" => Value::String(machine_state::utc_iso(as_number(v))),
            "utc_ms" => Value::String(machine_state::utc_iso_milliseconds(as_number(v))),
            "age" => machine_state::observation_age(v, as_number(case.get("now").unwrap()))
                .unwrap_or(Value::Null),
            "counts" => Value::Array(machine_state::local_model_counts(
                match v {
                    Value::Array(a) => a,
                    _ => panic!("array"),
                },
                matches!(case.get("cli_live"), Some(Value::Bool(true))),
            )),
            "summary" => machine_state::machine_summary(
                case.get("host").unwrap().clone(),
                case.get("platform").unwrap(),
                Some(v),
                as_number(case.get("now").unwrap()),
                "authenticated",
                None,
                None,
            ),
            _ => panic!("kind"),
        };
        let got = Value::object(vec![("ok", answer)]);
        assert_eq!(
            json::dumps(&got, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "{case:?}"
        );
    }
}

#[test]
// machine_state.py: def local_summary(snapshot)
fn aggregation_expiry_and_root_match_python() {
    python_version::require_python();
    let parse = |s: &str| match json::loads(s, json::LOADS) {
        json::Parsed::Value(v) => v,
        _ => panic!("json"),
    };
    let mut cases = vec![
        Value::object(vec![
            ("kind", Value::string("local")),
            ("value", parse(r#"{"sampledAt":10,"sources":[]}"#)),
        ]),
        Value::object(vec![
            ("kind", Value::string("local")),
            (
                "value",
                parse(
                    r#"{"sampledAt":10,"sources":[{"id":"lmstudio-api","state":"live","ageSeconds":1,"modelsComplete":true}],"models":[{"host":"mac","loaded":true,"source":"api","modelKey":"m"}],"localInstanceObservations":[]}"#,
                ),
            ),
        ]),
        Value::object(vec![
            ("kind", Value::string("peers")),
            ("value", parse(r#"{"sampledAt":10,"sources":[]}"#)),
            (
                "peers",
                parse(
                    r#"[{"source":{"platform":"windows","host":"pc","node":"n","state":"live","trust":"authenticated","ageSeconds":1},"feed":{"health":"ok","ageSeconds":1}}]"#,
                ),
            ),
        ]),
        Value::object(vec![
            ("kind", Value::string("expire")),
            (
                "value",
                parse(
                    r#"[{"platform":"mac","state":"up","observedAt":"1970-01-01T00:00:00Z","freshForSeconds":3,"loadedCount":2,"modelsComplete":true}]"#,
                ),
            ),
            ("now", Value::Float(10.0)),
        ]),
        Value::object(vec![
            ("kind", Value::string("root")),
            (
                "path",
                Value::string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/python_version/mod.rs"
                )),
            ),
        ]),
    ];
    cases.push(Value::object(vec![
        ("kind", Value::string("finite")),
        ("value", Value::Integer(format!("1{}", "0".repeat(400)))),
    ]));
    let expected = oracle(&cases);
    for (case, want) in cases.iter().zip(expected) {
        let kind = as_text(case.get("kind").unwrap());
        let result = match kind {
            "local" => machine_state::local_summary(case.get("value").unwrap()),
            "peers" => {
                let Value::Array(peers) = case.get("peers").unwrap() else {
                    panic!("peers")
                };
                Value::Array(machine_state::machines_summary(
                    case.get("value").unwrap(),
                    peers,
                ))
            }
            "expire" => {
                let Value::Array(items) = case.get("value").unwrap() else {
                    panic!("rows")
                };
                let mut rows = items.clone();
                let _ =
                    machine_state::expire_machines(&mut rows, as_number(case.get("now").unwrap()));
                Value::Array(rows)
            }
            "root" => Value::string(
                &machine_state::find_jaryo_root(std::path::Path::new(as_text(
                    case.get("path").unwrap(),
                )))
                .to_string_lossy(),
            ),
            "finite" => Value::Bool(machine_state::finite_number(case.get("value").unwrap())),
            _ => panic!("kind"),
        };
        let got = Value::object(vec![("ok", result)]);
        assert_eq!(
            json::dumps(&got, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "{case:?}"
        );
    }
}

// machine_state.py: def utc_iso(seconds)
fn as_number(v: &Value) -> f64 {
    match v {
        Value::Float(n) => *n,
        Value::Integer(s) => s.parse().expect("number"),
        _ => panic!("numeric"),
    }
}
// machine_state.py: def local_summary(snapshot)
fn as_text(v: &Value) -> &str {
    match v {
        Value::String(s) => s,
        _ => panic!("text"),
    }
}

#[test]
// machine_state.py: def finite_number(value)
fn finite_and_platform_match_python() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x4d41_4348_494e_4553);
    let count = std::env::var("AGIW_FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256usize);
    let mut rng = XorShift64Star::new(seed);
    let mut cases = vec![
        Value::object(vec![
            ("kind", Value::string("finite")),
            ("value", Value::Float(f64::NAN)),
        ]),
        Value::object(vec![
            ("kind", Value::string("finite")),
            ("value", Value::Float(f64::INFINITY)),
        ]),
    ];
    for _ in 0..count {
        let kind = if rng.below(2) == 0 {
            "finite"
        } else {
            "platform"
        };
        let value = match rng.below(8) {
            0 => Value::Null,
            1 => Value::Bool(true),
            2 => Value::integer((rng.next_u64() as i64).into()),
            3 => Value::Float(f64::from_bits(rng.next_u64())),
            4 => Value::string("macos"),
            5 => Value::string("windows"),
            6 => Value::string("linux"),
            _ => Value::String(soup(&mut rng, 4)),
        };
        cases.push(Value::object(vec![
            ("kind", Value::string(kind)),
            ("value", value),
        ]));
    }
    let expected = oracle(&cases);
    for (case, want) in cases.iter().zip(expected) {
        let kind = match case.get("kind") {
            Some(Value::String(value)) => value.as_str(),
            _ => panic!("kind"),
        };
        let v = case.get("value").expect("value");
        let got = if kind == "finite" {
            Value::object(vec![("ok", Value::Bool(machine_state::finite_number(v)))])
        } else {
            Value::object(vec![("ok", machine_state::platform_name(v))])
        };
        assert_eq!(
            json::dumps(&got, json::DUMPS_COMPACT_SORTED),
            json::dumps(&want, json::DUMPS_COMPACT_SORTED),
            "case {case:?}"
        );
    }
}
