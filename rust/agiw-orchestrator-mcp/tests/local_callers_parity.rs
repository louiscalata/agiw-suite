mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::local_callers;
use fuzz_support::{soup, XorShift64Star};
use std::cell::Cell;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;

const ORACLE: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import local_callers as lc
for line in sys.stdin:
    case = json.loads(line)
    if case['kind'] == 'endpoint':
        value = lc._endpoint(case['value'])
    elif case['kind'] == 'listeners':
        value = sorted(lc._listeners(case['output'], case['port']))
    elif case['kind'] == 'parse':
        value = lc.parse(case['output'], {int(pid) for pid in case['servers']}, case['port'], wildcard=case['wildcard'])
    elif case['kind'] == 'sampler':
        import types
        clock = [0.0]
        def runner(args, **kwargs):
            listen = '-sTCP:LISTEN' in args
            return types.SimpleNamespace(returncode=0, stdout=case['listen'] if listen else case['established'], stderr='')
        caller = lc.LocalCallers(runner=runner, clock=lambda: clock[0], executable=lambda pid: case['executable'])
        value = []
        for step in case['steps']:
            clock[0] = step['now']
            listener = None if step['listener'] is None else tuple(step['listener'])
            value.append(caller.sample(step['models'], port=step['port'], listener=listener, activity_known=step['known']))
    elif case['kind'] == 'pids':
        import types
        runner = lambda args, **kwargs: types.SimpleNamespace(returncode=case['rc'], stdout=case['output'], stderr=case['stderr'])
        caller = lc.LocalCallers(runner=runner, clock=lambda:case['now'], executable=lambda pid:None)
        try:
            value = {'ok': caller._pids(case['state'], case['port'], case['now'] + 0.5)}
        except Exception as exc:
            value = {'error': type(exc).__name__.upper()}
    print(json.dumps(value, sort_keys=True, separators=(',', ':')))
"#;

// local_callers.py: def parse(...) parity oracle harness
fn oracle(cases: &[Value]) -> Vec<Value> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../B-local_callers")
        .canonicalize()
        .expect("source root");
    let mut child = Command::new("python3")
        .args(["-I", "-c", ORACLE])
        .arg(root)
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
        .expect("oracle input");
    let output = child.wait_with_output().expect("oracle output");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("oracle UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value) => value,
            other => panic!("bad oracle value {other:?}"),
        })
        .collect()
}

// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None parity case
fn case_endpoint(value: String) -> Value {
    Value::object(vec![
        ("kind", Value::string("endpoint")),
        ("value", Value::string(&value)),
    ])
}
// local_callers.py: def parse(...) parity case
fn case_parse(output: String, wildcard: bool) -> Value {
    case_parse_for(output, wildcard, vec!["10".to_string()], 5000)
}
// local_callers.py: def parse(...) parity case with varied server identity
fn case_parse_for(output: String, wildcard: bool, servers: Vec<String>, port: u16) -> Value {
    Value::object(vec![
        ("kind", Value::string("parse")),
        ("output", Value::string(&output)),
        (
            "servers",
            Value::Array(servers.iter().map(|pid| Value::string(pid)).collect()),
        ),
        ("port", Value::integer(port.into())),
        ("wildcard", Value::Bool(wildcard)),
    ])
}
// local_callers.py: def _listeners(output: str, port: int) -> set[int] parity case
fn case_listeners(output: String) -> Value {
    Value::object(vec![
        ("kind", Value::string("listeners")),
        ("output", Value::string(&output)),
        ("port", Value::integer(5000)),
    ])
}

// local_callers.py: def sample(...) parity case
fn sampler_case(steps: Vec<Value>) -> Value {
    Value::object(vec![
        ("kind", Value::string("sampler")),
        ("listen", Value::string("p77\ncserver\nn127.0.0.1:5000\n")),
        ("established", Value::string("p77\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np88ccurl\nn127.0.0.1:6000->127.0.0.1:5000\n")),
        ("executable", Value::string("/model/server")),
        ("steps", Value::Array(steps)),
    ])
}

// local_callers.py: def sample(...) state input
fn sampler_step(now: f64, busy: bool, port: Option<i128>, known: bool) -> Value {
    let models = if busy {
        vec![Value::object(vec![
            ("host", Value::string("mac")),
            ("state", Value::string("busy")),
            ("loaded", Value::Bool(true)),
        ])]
    } else {
        vec![Value::object(vec![
            ("host", Value::string("mac")),
            ("loaded", Value::Bool(true)),
        ])]
    };
    Value::object(vec![
        ("now", Value::Float(now)),
        ("models", Value::Array(models)),
        ("port", port.map_or(Value::Null, Value::integer)),
        (
            "listener",
            Value::Array(vec![Value::integer(77), Value::string("/model/server")]),
        ),
        ("known", Value::Bool(known)),
    ])
}

struct FakeIo {
    clock: Rc<Cell<f64>>,
    listen: String,
    established: String,
    returncode: i32,
    stderr: String,
}

impl local_callers::LocalCallersIo for FakeIo {
    // local_callers.py: def __init__(self, runner=None, clock=time.monotonic, executable=None)
    fn clock(&mut self) -> f64 {
        self.clock.get()
    }
    // local_callers.py: def _pids(self, state: str, port: int, deadline: float)
    fn run(
        &mut self,
        args: &[String],
        _timeout: f64,
    ) -> Result<(i32, String, String), local_callers::LocalCallerIoError> {
        let output = if args.iter().any(|arg| arg == "-sTCP:LISTEN") {
            self.listen.clone()
        } else {
            self.established.clone()
        };
        Ok((self.returncode, output, self.stderr.clone()))
    }
    // local_callers.py: def sample(...)
    fn executable(&mut self, _pid: i64) -> Option<String> {
        Some("/model/server".to_string())
    }
}

// local_callers.py: def sample(...) Rust side of parity harness
fn sampler_rust(case: &Value) -> Value {
    let clock = Rc::new(Cell::new(0.0));
    let text = |key: &str| match case.get(key) {
        Some(Value::String(value)) => value.clone(),
        _ => panic!("{key}"),
    };
    let mut caller = local_callers::LocalCallers::with_io(Box::new(FakeIo {
        clock: clock.clone(),
        listen: text("listen"),
        established: text("established"),
        returncode: 0,
        stderr: String::new(),
    }));
    let steps = match case.get("steps") {
        Some(Value::Array(steps)) => steps,
        _ => panic!("steps"),
    };
    let results = steps
        .iter()
        .map(|step| {
            let get_float = |key: &str| match step.get(key) {
                Some(Value::Float(value)) => *value,
                _ => panic!("{key}"),
            };
            let get_bool = |key: &str| matches!(step.get(key), Some(Value::Bool(true)));
            let port = match step.get("port") {
                Some(Value::Integer(value)) => value.parse::<i64>().ok(),
                _ => None,
            };
            let listener = match step.get("listener") {
                Some(Value::Array(parts)) => {
                    let pid = match &parts[0] {
                        Value::Integer(value) => value.parse::<i64>().expect("pid"),
                        _ => panic!("pid"),
                    };
                    let name = match &parts[1] {
                        Value::String(value) => value.clone(),
                        _ => panic!("name"),
                    };
                    Some((pid, name))
                }
                _ => None,
            };
            let models = match step.get("models") {
                Some(Value::Array(models)) => models.as_slice(),
                _ => panic!("models"),
            };
            clock.set(get_float("now"));
            let (callers, source) = caller.sample(models, port, listener, get_bool("known"));
            Value::Array(vec![callers.map_or(Value::Null, Value::Array), source])
        })
        .collect();
    Value::Array(results)
}

// local_callers.py: def parse(output: str, server_pids: set[int], port: int, *, wildcard=False) -> list[dict[str, Any]] | None
#[test]
fn parsing_matches_python() {
    python_version::require_python();
    let mut cases = Vec::new();
    for value in [
        "127.0.0.1:1",
        "[::1]:65535",
        "0.0.0.0:0",
        "[fe80::1%lo0]:80",
        "1.2.3.04:80",
        "[::1]x:80",
        "::1:9",
        "127.0.0.1:+1",
        "]127.0.0.1:80",
        "127.0.0.1[:80",
        "][::1][:80",
        "[fe80::1%lo0[:80",
    ] {
        cases.push(case_endpoint(value.to_string()));
    }
    let samples = [
        "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\n",
        "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\n",
        "p10\ncserver\nn*:5000\n",
        "p0\ncbad\n",
        "p20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\n",
        "p10\ncserver\nnbad\n",
        "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\np21\ncother\nn127.0.0.1:6001->127.0.0.1:5000\n",
    ];
    for output in samples {
        cases.push(case_parse(output.to_string(), false));
        cases.push(case_parse(output.to_string(), true));
        cases.push(case_listeners(output.to_string()));
    }
    let huge_port = format!("127.0.0.1:{}1", "0".repeat(4300));
    cases.push(case_endpoint(huge_port));
    for (pid, endpoint) in [
        ("9223372036854775808", "127.0.0.1:5000"),
        (
            "999999999999999999999999999999999999",
            "[::ffff:127.0.0.1]:5000",
        ),
        ("99", "[::ffff:0.0.0.0]:5000"),
        ("100", "[::1]:5000"),
    ] {
        cases.push(case_listeners(format!("p{pid}\ncproc\nn{endpoint}\n")));
    }
    // Valid paired socket records exercise aggregation, locality, scopes and ambiguity.
    for (servers, port, wildcard, output) in [
        (vec!["10".to_string()], 5000, false, "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\n".to_string()),
        (vec!["10".to_string()], 5000, false, "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\nn127.0.0.1:6001->127.0.0.1:5000\n".to_string()),
        (vec!["10".to_string()], 5000, false, "p10\ncserver\nn[fe80::1%en0]:5000->[fe80::2%en0]:6000\np20\nccurl\nn[fe80::2%en1]:6000->[fe80::1%en1]:5000\n".to_string()),
        (vec!["10".to_string()], 5000, true, "p10\ncserver\nn*:5000\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\n".to_string()),
        (vec!["10".to_string(), "11".to_string()], 5000, false, "p10\ncserver\nn127.0.0.1:5000->127.0.0.1:6000\np11\ncserver\nn127.0.0.1:5000->127.0.0.1:6001\np20\nccurl\nn127.0.0.1:6000->127.0.0.1:5000\np20\nccurl\nn127.0.0.1:6001->127.0.0.1:5000\n".to_string()),
        (vec!["10".to_string()], 4567, false, "p10\ncserver\nn127.0.0.1:4567->10.2.3.4:6000\np20\ncproc\nn10.2.3.4:6000->127.0.0.1:4567\n".to_string()),
        (vec!["10".to_string()], 4567, false, "p10\ncserver\nn127.0.0.1:4567->127.0.0.1:6000\nn127.0.0.1:4567->127.0.0.1:6001\np20\ncKurl\nn127.0.0.1:6000->127.0.0.1:4567\nn127.0.0.1:6001->127.0.0.1:4567\n".to_string()),
        (vec!["10".to_string()], 4567, false, format!("p10\nc{}\nn127.0.0.1:4567->127.0.0.1:6000\n", "x".repeat(65))),
    ] {
        cases.push(case_parse_for(output, wildcard, servers, port));
    }
    let seed = std::env::var("AGIW_FUZZ_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0x4c4f_4341_4c43_414c);
    let count = std::env::var("AGIW_FUZZ_CASES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(512);
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let output = (0..rng.below(12))
            .map(|_| {
                format!(
                    "{}{}\n",
                    rng.choice(&["p", "c", "n", "x"]),
                    soup(&mut rng, 8)
                )
            })
            .collect::<String>();
        cases.push(case_parse(output.clone(), rng.below(2) != 0));
        cases.push(case_listeners(output));
        cases.push(case_endpoint(soup(&mut rng, 12)));
        let client_port = 20_000 + rng.below(40_000) as u16;
        let paired = format!(
            "p10\ncsrv\nn127.0.0.1:5000->127.0.0.1:{client_port}\np{}\nc{}\nn127.0.0.1:{client_port}->127.0.0.1:5000\n",
            20 + rng.below(10_000),
            rng.choice(&["curl", "LM Studio", "python", "Kelvin", " ", ""])
        );
        cases.push(case_parse(paired, false));
    }
    let expected = oracle(&cases);
    assert_eq!(cases.len(), expected.len());
    for (case, expected) in cases.iter().zip(expected) {
        let kind = case.get("kind").expect("kind");
        let actual = match kind {
            Value::String(kind) if kind == "endpoint" => endpoint_value(
                case.get("value")
                    .and_then(|v| {
                        if let Value::String(s) = v {
                            Some(s)
                        } else {
                            None
                        }
                    })
                    .expect("endpoint value"),
            ),
            Value::String(kind) if kind == "listeners" => {
                let output = case
                    .get("output")
                    .and_then(|v| {
                        if let Value::String(s) = v {
                            Some(s)
                        } else {
                            None
                        }
                    })
                    .expect("output");
                Value::Array(
                    local_callers::listeners(output, 5000)
                        .into_iter()
                        .map(Value::Integer)
                        .collect(),
                )
            }
            Value::String(_) => {
                let output = case
                    .get("output")
                    .and_then(|v| {
                        if let Value::String(s) = v {
                            Some(s)
                        } else {
                            None
                        }
                    })
                    .expect("output");
                let wildcard = matches!(case.get("wildcard"), Some(Value::Bool(true)));
                let port = match case.get("port") {
                    Some(Value::Integer(text)) => text.parse::<u16>().expect("port"),
                    _ => panic!("port"),
                };
                let servers = match case.get("servers") {
                    Some(Value::Array(values)) => values
                        .iter()
                        .map(|value| match value {
                            Value::String(text) => text.clone(),
                            _ => panic!("server pid"),
                        })
                        .collect(),
                    _ => panic!("servers"),
                };
                match local_callers::parse(output, &servers, port, wildcard) {
                    Some(rows) => Value::Array(rows),
                    None => Value::Null,
                }
            }
            _ => panic!("unknown case"),
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
            "case {}",
            json::dumps(case, json::DUMPS_COMPACT)
        );
    }
}

// local_callers.py: def sample(self, models: list[dict[str, Any]], *, port: int | None = None, listener: tuple[int, str] | None = None, activity_known: bool = False)
#[test]
fn sampler_matches_python() {
    python_version::require_python();
    let case = sampler_case(vec![
        sampler_step(1.0, true, Some(5000), false),
        sampler_step(1.5, true, Some(5000), false),
        sampler_step(3.1, true, Some(5000), false),
        sampler_step(4.0, false, None, false),
        sampler_step(5.0, false, Some(5000), true),
    ]);
    let expected = oracle(std::slice::from_ref(&case)).remove(0);
    let actual = sampler_rust(&case);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
        "sampler parity"
    );
}

// local_callers.py: def _pids(self, state: str, port: int, deadline: float)
#[test]
fn pids_envelope_matches_python() {
    python_version::require_python();
    let outputs = [
        ("", 0, "", "LISTEN"),
        ("p77\ncserver\nn127.0.0.1:5000\n", 0, "", "LISTEN"),
        ("p77\n", 0, "", "LISTEN"),
        ("cserver\n", 0, "", "LISTEN"),
        ("xdiagnostic\n", 0, "", "LISTEN"),
        ("p77\ncserver\nbad\n", 0, "", "LISTEN"),
        ("p2147483648\ncserver\n", 0, "", "LISTEN"),
        ("", 2, "", "LISTEN"),
        ("", 0, "diagnostic\n", "LISTEN"),
        ("p77\ncserver\nn127.0.0.1:5000", 0, "", "LISTEN"),
    ];
    let cases: Vec<_> = outputs
        .iter()
        .map(|(output, rc, stderr, state)| {
            Value::object(vec![
                ("kind", Value::string("pids")),
                ("state", Value::string(state)),
                ("port", Value::integer(5000)),
                ("now", Value::Float(10.0)),
                ("output", Value::string(output)),
                ("rc", Value::integer(*rc)),
                ("stderr", Value::string(stderr)),
            ])
        })
        .collect();
    let expected = oracle(&cases);
    for (case, expected) in cases.iter().zip(expected) {
        let output = match case.get("output") {
            Some(Value::String(value)) => value.clone(),
            _ => panic!("output"),
        };
        let rc = match case.get("rc") {
            Some(Value::Integer(value)) => value.parse::<i32>().expect("rc"),
            _ => panic!("rc"),
        };
        let stderr = match case.get("stderr") {
            Some(Value::String(value)) => value.clone(),
            _ => panic!("stderr"),
        };
        let mut caller = local_callers::LocalCallers::with_io(Box::new(FakeIo {
            clock: Rc::new(Cell::new(10.0)),
            listen: output,
            established: String::new(),
            returncode: rc,
            stderr,
        }));
        let result = caller.pids("LISTEN", 5000, 10.5).map_or_else(
            |error| Value::object(vec![("error", Value::string(error))]),
            |value| Value::object(vec![("ok", Value::string(&value))]),
        );
        assert_eq!(
            json::dumps(&result, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED)
        );
    }
}

// local_callers.py: def _endpoint(value: str) -> tuple[str, int] | None
fn endpoint_value(value: &str) -> Value {
    match local_callers::endpoint(value) {
        None => Value::Null,
        Some(endpoint) => {
            let address = match endpoint.address {
                local_callers::IpAddressKey::V4(value) => {
                    std::net::Ipv4Addr::from(value).to_string()
                }
                local_callers::IpAddressKey::V6(value) => {
                    std::net::Ipv6Addr::from(value).to_string()
                }
            };
            let address = endpoint
                .scope
                .map_or(address.clone(), |scope| format!("{address}%{scope}"));
            Value::Array(vec![
                Value::string(&address),
                Value::integer(endpoint.port.into()),
            ])
        }
    }
}
