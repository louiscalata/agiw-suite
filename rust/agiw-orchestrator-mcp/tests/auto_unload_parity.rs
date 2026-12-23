#[path = "auto_unload_parity/drive.rs"]
mod drive;
mod fuzz_support;
#[path = "auto_unload_parity/gate_cases.rs"]
mod gate_cases;
#[path = "oracle_io/python.rs"]
mod interpreter;
#[path = "auto_unload_parity/regressions.rs"]
mod regressions;
#[path = "auto_unload_parity/safety.rs"]
mod safety;
#[path = "auto_unload_parity/scenarios.rs"]
mod scenarios;

use agiw_orchestrator_mcp::auto_unload::{self as au, AutoUnloader, Error, Options};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::{mem_guard_common, process, urandom};
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Temp(PathBuf);

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
fn json(text: &str) -> Value {
    let Parsed::Value(value) = json::loads(text, json::LOADS) else {
        panic!("invalid fixture {text:?}");
    };
    value
}

// auto_unload.py: def tick(self, snapshot)
fn text(value: &Value) -> &str {
    let Value::String(s) = value else {
        panic!("expected a string: {value:?}")
    };
    s.as_str().unwrap()
}

// auto_unload.py: def tick(self, snapshot)
fn array(value: &Value) -> &[Value] {
    let Value::Array(items) = value else {
        panic!("expected an array: {value:?}")
    };
    items
}

// auto_unload.py: def _clip(value, limit=MESSAGE_MAX)
fn int(value: &Value) -> usize {
    let Value::Integer(n) = value else {
        panic!("expected integer")
    };
    n.parse().expect("unsigned integer")
}

// auto_unload.py: def tick(self, snapshot)
fn response(result: Result<Value, Error>) -> Value {
    Value::Array(match result {
        Ok(value) => vec![Value::string("ok"), value],
        Err(error) => vec![Value::string(error.code), Value::string(error.message)],
    })
}

// auto_unload.py: def tick(self, snapshot)
fn oracle(root: &Path, cases: &[Value]) -> Vec<String> {
    let mut requests = fs::File::create(root.join("requests")).expect("requests");
    for case in cases {
        writeln!(requests, "{}", json::dumps(case, json::DUMPS_COMPACT)).expect("request");
    }
    drop(requests);
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo");
    let path = root.to_str().unwrap().to_owned();
    let result = process::run(
        &[
            interpreter::python().to_str().expect("python3 path").into(),
            "-I".into(),
            "-B".into(),
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/auto_unload_parity/oracle.pyfragment"
            )
            .into(),
            repo.to_str().unwrap().into(),
        ],
        Some(root),
        &[
            ("PATH".into(), std::env::var("PATH").unwrap()),
            ("HOME".into(), path.clone()),
            ("TMPDIR".into(), path),
        ],
        Duration::from_secs(90),
    );
    assert_eq!(
        result,
        process::Outcome::Exited {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new()
        }
    );
    let answers = fs::read_to_string(root.join("answers"))
        .unwrap_or_else(|e| panic!("read answers: {e}; oracle: {result:?}"));
    let rows: Vec<_> = answers.lines().map(str::to_owned).collect();
    assert_eq!(rows.len(), cases.len());
    rows
}

// auto_unload.py: def validate_config(value)
fn pure(case: &Value) -> Result<Value, Error> {
    let [name, arg, rest @ ..] = array(case) else {
        panic!("case")
    };
    let wall = || mem_guard_common::number(rest.first()).unwrap();
    let optional = |value: Option<&str>| value.map_or(Value::Null, Value::string);
    Ok(match text(name) {
        "_clip" => au::clip(
            arg,
            mem_guard_common::int_in(rest.first(), isize::MIN as i128, isize::MAX as i128).unwrap()
                as isize,
        )
        .map_or(Value::Null, Value::String),
        "_strict_json" => {
            let raw = match arg {
                Value::String(s) => s.as_str().unwrap().as_bytes().to_vec(),
                _ => array(arg)
                    .iter()
                    .map(|v| u8::try_from(int(v)).unwrap())
                    .collect(),
            };
            au::strict_json(&raw)?
        }
        "validate_config" => au::validate_config(arg)?.value(),
        "read_config" => {
            let (config, error) = au::read_config(Path::new(text(arg)))?;
            Value::Array(vec![config.value(), optional(error.as_deref())])
        }
        "_config_signature" => match au::config_signature(Path::new(text(arg)))? {
            au::Signature::Missing => Value::Null,
            au::Signature::Error => json(r#"["error"]"#),
            au::Signature::File(ino, mtime, size, mode, uid) => Value::Array(
                [ino.into(), mtime, size.into(), mode.into(), uid.into()]
                    .into_iter()
                    .map(Value::integer)
                    .collect(),
            ),
        },
        "_private_dir" => optional(au::private_dir(Path::new(text(arg)))?.as_deref()),
        "_valid_journal_row" => Value::Bool(au::valid_journal_row(arg)?),
        "_names_embedding" => Value::Bool(au::names_embedding(arg)),
        "_source_live" => Value::Bool(au::source_live(arg, text(&rest[0]))?),
        "_memory_level" => Value::string(au::memory_level(arg, wall())?),
        "feed_problem" => optional(au::feed_problem(arg, wall())),
        "router_problem" => au::router_problem(arg, &rest[0])?.map_or(Value::Null, Value::String),
        "route_problem" => au::route_problem(arg)?.map_or(Value::Null, Value::String),
        "resident_route_pair" => au::resident_route_pair(arg)
            .map_or(Value::Null, |(author, reviewer)| {
                Value::Array(vec![Value::string(author), Value::string(reviewer)])
            }),
        "_accepted" => au::accepted(arg),
        name => panic!("unknown function {name}"),
    })
}

// auto_unload.py: def validate_config(value)
fn compare_pure(root: &Path, cases: &[Value]) {
    let answers = oracle(root, cases);
    if root.join("newdir").exists() {
        fs::remove_dir(root.join("newdir")).unwrap();
    }
    for (i, (case, answer)) in cases.iter().zip(answers).enumerate() {
        let rust = json::dumps(&response(pure(case)), json::DUMPS_COMPACT_SORTED);
        assert_eq!(rust, answer, "case {i}: {case:?}");
    }
}

// auto_unload.py: def validate_config(value)
fn case(name: &str, value: Value) -> Value {
    Value::Array(vec![Value::string(name), value])
}

// auto_unload.py: def validate_config(value)
fn config_cases(cases: &mut Vec<Value>) {
    for raw in [
        "null",
        "false",
        "42",
        "[]",
        "{}",
        r#"{"enabled":1}"#,
        r#"{"enabled":true}"#,
        r#"{"idleMinutes":4}"#,
        r#"{"idleMinutes":241}"#,
        r#"{"idleMinutes":20.0}"#,
        r#"{"idleMinutes":true}"#,
        r#"{"tightIdleMinutes":0}"#,
        r#"{"tightIdleMinutes":61}"#,
        r#"{"maxPerHour":0}"#,
        r#"{"maxPerHour":61}"#,
        r#"{"idleMinutes":5,"tightIdleMinutes":1,"maxPerHour":1}"#,
        r#"{"idleMinutes":240,"tightIdleMinutes":60,"maxPerHour":60}"#,
        r#"{"protect":null}"#,
        r#"{"protect":[false]}"#,
        r#"{"protect":["foo\n"]}"#,
        r#"{"protect":["a_+/.-:2","a_+/.-:2","A_+/.-:2"]}"#,
        r#"{"é":2,"z":0,"a'b":0}"#,
    ] {
        cases.push(case("validate_config", json(raw)));
    }
    for (n, size) in [(32, 160), (33, 1), (1, 161)] {
        cases.push(case(
            "validate_config",
            Value::object(vec![(
                "protect",
                Value::Array(vec![Value::string("x".repeat(size)); n]),
            )]),
        ));
    }
}

// auto_unload.py: def _strict_json(raw)
fn raw_cases(cases: &mut Vec<Value>) {
    for raw in [
        "",
        "null",
        "[]",
        "{}",
        "1e400",
        "[1,]",
        "0 1",
        "{",
        "{\n  \"x\":}",
        "\u{feff}{}",
        r#"{"a":1,"\u0061":2}"#,
        r#"[{"x":1,"x":2}]"#,
        r#"{"x":NaN}"#,
        "Infinity",
        "-Infinity",
        "NaNextra",
        r#""NaN""#,
    ] {
        cases.push(case("_strict_json", Value::string(raw)));
    }
    for bytes in ["[255,254]", "[195]", "[225,128,65]"] {
        cases.push(case("_strict_json", json(bytes)));
    }
    cases.push(case("_strict_json", Value::string("1".repeat(4301))));
}

#[test]
// auto_unload.py: def route_problem(snapshot)
fn gates_config_and_outcomes_match_python() {
    let home = Temp(urandom::mkdtemp("auto-pure-").expect("mkdtemp"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128usize, |s| s.parse().unwrap());
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xA070_101D, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = gate_cases::cases(&mut rng, count);
    config_cases(&mut cases);
    raw_cases(&mut cases);
    for value in [
        Value::Null,
        json("[]"),
        Value::string(""),
        Value::string("  \u{1c}    "),
        Value::string("  a\tB\n\u{2000}😀 x "),
    ] {
        for limit in [-500, -1, 0, 1, 3, 300] {
            cases.push(Value::Array(vec![
                Value::string("_clip"),
                value.clone(),
                Value::integer(limit),
            ]));
        }
        cases.push(case("_accepted", value));
    }
    for n in [0, 1, 64, 65] {
        cases.push(case(
            "_accepted",
            Value::object(vec![
                ("status", Value::string("failed")),
                ("message", Value::string("😀".repeat(301))),
                ("operationId", Value::string("😀".repeat(n))),
            ]),
        ));
    }
    for _ in 0..count {
        let s = soup(&mut rng, 24);
        cases.push(Value::Array(vec![
            Value::string("_clip"),
            Value::string(&s),
            Value::integer(rng.below(64) as i128),
        ]));
        let key = *rng.choice(&[
            "enabled",
            "protect",
            "maxPerHour",
            "idleMinutes",
            "tightIdleMinutes",
            &s,
        ]);
        let item = match rng.below(5) {
            0 => Value::Bool(rng.below(2) == 0),
            1 => Value::integer(rng.below(260) as i128 - 1),
            2 => Value::Array(vec![Value::string(&s)]),
            3 => Value::Float(rng.below(60) as f64),
            _ => Value::string(&s),
        };
        let config = Value::object(vec![(key, item.clone())]);
        let raw = if rng.below(2) == 0 {
            s.clone()
        } else {
            json::dumps(&config, json::DUMPS_COMPACT)
        };
        cases.push(case("_strict_json", Value::string(raw)));
        cases.push(case("validate_config", config));
        cases.push(case(
            "_accepted",
            Value::object(vec![
                (
                    "status",
                    Value::string(rng.choice(&["failed", "succeeded", "running", &s])),
                ),
                ("message", item),
                ("operationId", Value::string(s)),
            ]),
        ));
    }
    compare_pure(&home.0, &cases);
}

#[test]
// auto_unload.py: def read_config(path)
fn files_match_python() {
    let home = Temp(urandom::mkdtemp("auto-files-").expect("mkdtemp"));
    let root = &home.0;
    let mut cases = Vec::new();
    for (index, raw) in [
        "{}",
        r#"{"enabled":true}"#,
        r#"{"protect":["ok","ok"]}"#,
        r#"{"idleMinutes":null}"#,
        r#"{"x":2,"x":3}"#,
        r#"{"enabled":NaN}"#,
        &format!("{{}}{}", " ".repeat(4094)),
        &" ".repeat(4097),
    ]
    .iter()
    .enumerate()
    {
        let path = root.join(index.to_string());
        fs::write(&path, raw).unwrap();
        cases.push(case("read_config", Value::string(path.to_str().unwrap())));
    }
    fs::write(root.join("invalid"), [0xff]).unwrap();
    fs::write(root.join("shared"), "{}").unwrap();
    fs::set_permissions(root.join("shared"), fs::Permissions::from_mode(0o622)).unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    symlink("folder", root.join("symlink")).unwrap();
    for name in [
        "missing",
        "invalid",
        "shared",
        "folder",
        "symlink",
        "invalid/x",
    ] {
        let path = Value::string(root.join(name).to_str().unwrap());
        cases.push(case("_config_signature", path.clone()));
        cases.push(case("read_config", path));
    }
    for name in ["newdir", "invalid", "folder", "symlink", "invalid/x"] {
        cases.push(case(
            "_private_dir",
            Value::string(root.join(name).to_str().unwrap()),
        ));
    }
    compare_pure(root, &cases);
}

#[test]
// auto_unload.py: def tick(self, snapshot)
fn ticks_match_python() {
    let mut cases = scenarios::scenarios();
    cases.extend(drive::failures());
    compare_ticks(&cases);
}

// auto_unload.py: def tick(self, snapshot)
fn compare_ticks(cases: &[Value]) {
    let home = Temp(urandom::mkdtemp("auto-ticks-").expect("mkdtemp"));
    for (index, (case, answer)) in cases.iter().zip(oracle(&home.0, cases)).enumerate() {
        let root = home.0.join(index.to_string()).join("rust");
        let rust = drive::run(&root, case);
        let expected = json(&answer);
        let expected = array(&expected);
        assert_eq!(rust.len(), expected.len(), "scenario {index}");
        for (step, (actual, expected)) in rust.iter().zip(expected).enumerate() {
            assert_eq!(
                json::dumps(actual, json::DUMPS_COMPACT_SORTED),
                json::dumps(expected, json::DUMPS_COMPACT_SORTED),
                "scenario {index}, step {step}"
            );
        }
    }
}
