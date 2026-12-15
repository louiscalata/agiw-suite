mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::gpu_probe;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import gpu_probe as g
for line in sys.stdin:
    case = json.loads(line)
    try:
        if case['kind'] == 'parse':
            answer = g.parse(case['value'])
        elif case['kind'] == 'snapshot':
            raw = case['ceiling']
            env = {g.CEILING_ENV: raw} if raw is not None else {}
            output = case['stdout']
            result = type('Result', (), {'returncode': case['code'], 'stdout': output})()
            def runner(*a, **kw):
                if case.get('raise'):
                    raise RuntimeError('runner failed')
                return result
            answer = g.mac_gpu(runner=runner, environ=env)
        else:
            raw = case['value']
            answer = list(g.working_set_ceiling({g.CEILING_ENV: raw} if raw is not None else {}))
    except Exception as exc:
        result = {'error': type(exc).__name__.upper()}
    else:
        result = {'ok': answer}
    print(json.dumps(result, sort_keys=True, separators=(',', ':')))
"#;

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn rust_answer(case: &Value) -> Value {
    let kind = case.get("kind").expect("kind");
    let value = case.get("value").expect("value");
    let text = match value {
        Value::String(text) => text.as_str(),
        Value::Null => "",
        _ => panic!("input string"),
    };
    match kind {
        Value::String(kind) if kind == "parse" => match gpu_probe::parse(text) {
            Ok(answer) => Value::object(vec![("ok", answer)]),
            Err(_) => Value::object(vec![("error", Value::string("VALUEERROR"))]),
        },
        Value::String(kind) if kind == "snapshot" => {
            let code = case.get("code").expect("code");
            let code = match code {
                Value::Integer(number) => number.parse::<i32>().expect("return code"),
                _ => panic!("return code integer"),
            };
            let stdout = match case.get("stdout").expect("stdout") {
                Value::String(text) => text.clone(),
                _ => panic!("stdout string"),
            };
            let ceiling = value_string(case.get("ceiling").expect("ceiling"));
            let runner = if case.get("raise").is_some_and(Value::truthy) {
                Err(())
            } else {
                Ok((code, stdout))
            };
            Value::object(vec![("ok", gpu_probe::mac_gpu_result(runner, ceiling))])
        }
        Value::String(_) => {
            let (number, source) = gpu_probe::working_set_ceiling(value_string(value));
            Value::object(vec![(
                "ok",
                Value::Array(vec![
                    number.map_or(Value::Null, |n| Value::integer(n as i128)),
                    Value::string(source),
                ]),
            )])
        }
        _ => panic!("kind string"),
    }
}

// gpu_probe.py: def working_set_ceiling(environ: Mapping[str, str] | None = None) -> tuple[int | None, str]
fn value_string(value: &Value) -> Option<&str> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text),
        _ => panic!("ceiling input string or null"),
    }
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
#[test]
fn parsing_and_ceiling_match_python() {
    python_version::require_python();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut cases = Vec::new();
    let mut rng = XorShift64Star::new(
        std::env::var("AGIW_FUZZ_SEED").map_or(0x4750_5550_524f_4245, |s| s.parse().expect("seed")),
    );
    let rounds = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().expect("cases"));
    let mut outputs = vec![
        String::new(),
        "\"PerformanceStatistics\" = {}".to_string(),
        "\"model\" = \"M\"\n\"gpu-core-count\" = 12\n\"PerformanceStatistics\" = {\"Device Utilization %\"=50 \"Alloc system memory\"=1073741824}".to_string(),
        "\"PerformanceStatistics\" = {\"Renderer Utilization %\"=101 \"Tiler Utilization %\"=0}".to_string(),
        "\"PerformanceStatistics\" = {\"\"Device Utilization %\"=50}".to_string(),
        "\"PerformanceStatistics\" = {\"stray\"Device Utilization %\"=50}".to_string(),
        "\"PerformanceStatistics\" = {\"foo\"=\"=1\"Device Utilization %\"=50}".to_string(),
        "\"PerformanceStatistics\" = {\"Device Utilization %\"=000000000000000000005}".to_string(),
        "\"PerformanceStatistics\" = {\"Device Utilization %\"=50 \"Device Utilization %\"=101}".to_string(),
        "\"PerformanceStatistics\" = {\"Alloc system memory\"=1125899906842624 \"In use system memory\"=1125899906842625}".to_string(),
        "\"model\" = \"\"\n\"model\" = \"Apple M3\"\n\"gpu-core-count\" = none\n\"gpu-core-count\" = 16\n\"PerformanceStatistics\" = {}".to_string(),
        "\"model\" = \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"\n\"model\" = \"éééééééééééééééééééééééééééééééééééééééé\"\n\"gpu-core-count\" = 01234\n\"PerformanceStatistics\" = {}".to_string(),
        "\"gpu-core-count\" = 10000\n\"PerformanceStatistics\" = {}".to_string(),
        "\"gpu-core-count\" = 2048\n\"PerformanceStatistics\" = {}".to_string(),
        "\"gpu-core-count\" = １２\n\"PerformanceStatistics\" = {\"Device Utilization %\"=５０}".to_string(),
    ];
    for _ in 0..rounds {
        outputs.push(soup(&mut rng, 24));
        let key = rng.choice(&[
            "Device Utilization %",
            "Renderer Utilization %",
            "Tiler Utilization %",
            "Alloc system memory",
            "In use system memory",
            "",
            "duplicate",
        ]);
        let digits = match rng.below(6) {
            0 => "０１２345678901234567890".to_string(),
            1 => String::new(),
            _ => format!("{}{}", "0".repeat(rng.below(24)), rng.below(120)),
        };
        let model = "é".repeat(rng.below(67));
        let cores = format!("{}{}", "0".repeat(rng.below(7)), rng.below(3000));
        outputs.push(format!(
            "noise \"model\" = \"\" \"model\" = \"{model}\" \"gpu-core-count\" = none \"gpu-core-count\" = {cores} \"PerformanceStatistics\" = {{\"{key}\"={digits} \"In use system memory\"=1125899906842624}}"
        ));
    }
    for output in outputs {
        cases.push(Value::object(vec![
            ("kind", Value::string("parse")),
            ("value", Value::string(&output)),
        ]));
    }
    for (code, stdout, ceiling, raise) in [
        (0, "\"PerformanceStatistics\" = {}".to_string(), None, false),
        (
            1,
            "\"PerformanceStatistics\" = {}".to_string(),
            Some("1073741824"),
            false,
        ),
        (0, "missing".to_string(), Some("1073741824"), false),
        (0, "missing".to_string(), None, false),
        (
            0,
            "\"PerformanceStatistics\" = {}".to_string(),
            Some("not-valid"),
            false,
        ),
        (
            0,
            "\"PerformanceStatistics\" = {}".to_string(),
            Some("1073741824"),
            true,
        ),
        (
            0,
            format!(
                "\"PerformanceStatistics\" = {{{}}}",
                "x".repeat((1 << 20) - 28)
            ),
            None,
            false,
        ),
        (
            0,
            format!(
                "\"PerformanceStatistics\" = {{{}}}",
                "x".repeat((1 << 20) - 27)
            ),
            None,
            false,
        ),
        (
            0,
            format!("\"PerformanceStatistics\" = {{{}}}", "é".repeat(1 << 19)),
            None,
            false,
        ),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("snapshot")),
            ("code", Value::integer(i128::from(code))),
            ("stdout", Value::string(&stdout)),
            ("value", ceiling.map_or(Value::Null, Value::string)),
            ("ceiling", ceiling.map_or(Value::Null, Value::string)),
            ("raise", Value::Bool(raise)),
        ]));
    }
    let oversized_ceiling = "9".repeat(17);
    let ceilings = [
        None,
        Some(""),
        Some("0"),
        Some("01"),
        Some("1073741823"),
        Some("1073741824"),
        Some("1125899906842624"),
        Some("1125899906842625"),
        Some(oversized_ceiling.as_str()),
    ];
    for ceiling in ceilings {
        cases.push(Value::object(vec![
            ("kind", Value::string("ceiling")),
            ("value", ceiling.map_or(Value::Null, Value::string)),
        ]));
    }
    for _ in 0..rounds {
        let raw = match rng.below(4) {
            0 => None,
            1 => Some(rng.next_u64().to_string()),
            _ => Some(soup(&mut rng, 6)),
        };
        cases.push(Value::object(vec![
            ("kind", Value::string("ceiling")),
            ("value", raw.map_or(Value::Null, |s| Value::string(&s))),
        ]));
    }
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("repository root UTF-8"))
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut input = String::new();
    for case in &cases {
        input.push_str(&json::dumps(case, json::DUMPS_COMPACT));
        input.push('\n');
    }
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("oracle input");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Vec<Value> = String::from_utf8(output.stdout)
        .expect("oracle UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("oracle JSON: {other:?}"),
        })
        .collect();
    assert_eq!(expected.len(), cases.len());
    for (case, python) in cases.iter().zip(expected.iter()) {
        let rust = rust_answer(case);
        assert_eq!(
            json::dumps(&rust, json::DUMPS_COMPACT_SORTED),
            json::dumps(python, json::DUMPS_COMPACT_SORTED),
            "case {}",
            json::dumps(case, json::DUMPS_COMPACT)
        );
    }
}
