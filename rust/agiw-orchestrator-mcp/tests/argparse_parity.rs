mod fuzz_support;
mod oracle_batch;
mod python_version;

use agiw_orchestrator_mcp::argparse::ArgumentParser;
use agiw_orchestrator_mcp::argparse::{self, Parsed};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_cli;
use agiw_orchestrator_mcp::orchestrator::parser;
use fuzz_support::{soup, XorShift64Star};
use std::path::PathBuf;
use std::process::Command;

// agiw/orchestrator_mcp.py: def _parser()
fn home() -> String {
    std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .into_os_string()
        .into_string()
        .unwrap()
}

const ORACLE: &str = r#"
import contextlib, io, json, os, sys
sys.path.insert(0, sys.argv[1])
import importlib
_parser = getattr(importlib.import_module(sys.argv[2]), "_parser")
for line in sys.stdin:
    case = json.loads(line)
    if case["columns"] is None:
        os.environ.pop("COLUMNS", None)
    else:
        os.environ["COLUMNS"] = case["columns"]
    out, err = io.StringIO(), io.StringIO()
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            ns = vars(_parser().parse_args(case["argv"]))
        ns = {k: str(v) if type(v) is int else v for k, v in ns.items()}
        result = {"ns": ns}
    except SystemExit as exc:
        result = {"exit": exc.code, "stdout": out.getvalue(), "stderr": err.getvalue()}
    print(json.dumps(result, separators=(",", ":"), sort_keys=True))
"#;

const OPTIONS: [&str; 30] = [
    "-h",
    "--help",
    "--stdio",
    "--host",
    "--port",
    "--token-file",
    "--no-auth",
    "--allow-origin",
    "--root",
    "--free-pool-call",
    "--fleet-config",
    "--gh",
    "--repo",
    "--r",
    "--ro",
    "--re",
    "--h",
    "--he",
    "--ho",
    "--p",
    "--s",
    "--n",
    "--f",
    "--fl",
    "--fr",
    "--g",
    "--t",
    "--a",
    "--",
    "-",
];

const VALUES: [&str; 44] = [
    "8080",
    "-1",
    "70000",
    "1_8795",
    "\u{661}\u{668}\u{667}\u{669}\u{665}",
    " 7 ",
    "\u{1c}18795",
    "-a b",
    "a b",
    "x",
    "",
    "-1.5",
    "-.5",
    "-1\n",
    "-\u{663}",
    "1e3",
    "+5",
    "0x10",
    "\u{e9}",
    "'",
    "\"",
    "'\"",
    "\t",
    "\u{85}",
    "\u{7f}",
    "\u{1F600}",
    "\u{200b}",
    "h",
    "hh",
    "hx",
    "=",
    "=x",
    "-x",
    "-h",
    "--x",
    "-1_0",
    "00",
    "-0",
    "1__2",
    "_1",
    "\u{ff19}",
    "\u{a0}9",
    "--stdio",
    "\\",
];

const MEM_GUARD_COMMANDS: [&str; 10] = [
    "status",
    "admit",
    "register",
    "unregister",
    "resume-all",
    "resume-overdue",
    "watch",
    "hook",
    "stat",
    "Status",
];

const MEM_GUARD_OPTIONS: [&str; 26] = [
    "-h",
    "--help",
    "--json",
    "--need-gb",
    "--kind",
    "--wait",
    "--label",
    "--pid",
    "--interval",
    "--ticks",
    "--n",
    "--ne",
    "--w",
    "--wa",
    "--i",
    "--t",
    "--l",
    "--j",
    "--k",
    "--p",
    "--",
    "-",
    "status",
    "admit",
    "-j",
    "--h",
];

const MEM_GUARD_VALUES: [&str; 25] = [
    "1_",
    "_1",
    "1__0",
    "1.5",
    "nan",
    "-inf",
    "+Infinity",
    "infinit",
    "1_0",
    "1_.5",
    "1e400",
    "1e-400",
    " 2 ",
    "\u{661}.\u{662}",
    ".",
    "5.",
    ".e1",
    "light",
    "heavy",
    "mid",
    "4096",
    "86400.5",
    "-0",
    "0x1",
    "\u{3000}3\u{3000}",
];

const COLUMNS: [Option<&str>; 14] = [
    None,
    Some("80"),
    Some("30"),
    Some("10"),
    Some("1"),
    Some("0"),
    Some("-5"),
    Some("abc"),
    Some(" 50 "),
    Some("100000000000000000000000"),
    Some("\u{663}\u{660}"),
    Some("3_0"),
    Some("200"),
    Some("47"),
];

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/random.py: def choice(self, seq)
fn token(rng: &mut XorShift64Star, options: &[&str], values: &[&str]) -> String {
    match rng.below(7) {
        0 | 1 => rng.choice(options).to_string(),
        2 | 3 => rng.choice(values).to_string(),
        4 => format!("{}={}", rng.choice(options), rng.choice(values)),
        5 => format!("{}{}", rng.choice(options), rng.choice(values)),
        _ => soup(rng, 3),
    }
}

// CPython 3.13, Lib/json/encoder.py: def _iterencode(o, _current_indent_level) over vars(Namespace)
fn value_json(value: &argparse::Value) -> Value {
    match value {
        argparse::Value::None => Value::Null,
        argparse::Value::Bool(flag) => Value::Bool(*flag),
        argparse::Value::Str(text) => Value::string(text),
        argparse::Value::Int(number) => Value::string(number.lexeme()),
        argparse::Value::Float(number) => Value::Float(*number),
        argparse::Value::List(items) => Value::Array(items.iter().map(value_json).collect()),
    }
}

// CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
fn rust_result(parser: &ArgumentParser, argv: &[String], columns: Option<&str>) -> String {
    let value = match parser.parse_args(argv, columns) {
        Parsed::Namespace(namespace) => Value::object(vec![(
            "ns",
            Value::Object(
                namespace
                    .iter()
                    .map(|(key, value)| (key.into(), value_json(value)))
                    .collect(),
            ),
        )]),
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => Value::object(vec![
            ("exit", Value::integer(i128::from(code))),
            ("stdout", Value::string(stdout)),
            ("stderr", Value::string(stderr)),
        ]),
    };
    json::dumps(&value, DUMPS_COMPACT_SORTED)
}

// CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None) against Python
fn check_parity(
    module: &str,
    parser: &ArgumentParser,
    mut corpus: Vec<(Vec<String>, Option<&str>)>,
    commands: &[&str],
    options: &[&str],
    values: &[&str],
) {
    python_version::require_python();
    let cases: usize =
        std::env::var("AGIW_FUZZ_CASES").map_or(20000, |text| text.parse().expect("cases"));
    let seed: u64 =
        std::env::var("AGIW_FUZZ_SEED").map_or(0xA26_9A25, |text| text.parse().expect("seed"));
    let mut rng = XorShift64Star::new(seed);
    for columns in COLUMNS {
        corpus.push((vec!["-h".to_string()], columns));
        corpus.push((vec!["--bogus".to_string()], columns));
    }
    for _ in 0..cases {
        let count = rng.below(6);
        let mut argv: Vec<String> = (0..count)
            .map(|_| token(&mut rng, options, values))
            .collect();
        if !commands.is_empty() && rng.below(4) != 0 {
            argv.insert(
                rng.below(2).min(argv.len()),
                rng.choice(commands).to_string(),
            );
        }
        let columns = *rng.choice(&COLUMNS);
        corpus.push((argv, columns));
    }
    let input: String = corpus
        .iter()
        .map(|(argv, columns)| {
            let case = Value::object(vec![
                (
                    "argv",
                    Value::Array(argv.iter().map(Value::string).collect()),
                ),
                ("columns", columns.map_or(Value::Null, Value::string)),
            ]);
            json::dumps(&case, DUMPS_COMPACT_SORTED) + "\n"
        })
        .collect();
    let expected: Vec<String> = oracle_batch::run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                ORACLE,
                repository_root().to_str().expect("UTF-8"),
                module,
            ])
            .env_clear()
            .env("HOME", home())
            .env("PYTHONIOENCODING", "utf-8"),
        &input,
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(expected.len(), corpus.len());
    let mut exits = [0usize; 3];
    for ((argv, columns), python) in corpus.iter().zip(&expected) {
        let rust = rust_result(parser, argv, *columns);
        assert_eq!(&rust, python, "argv {argv:?} COLUMNS {columns:?}");
        if python.starts_with("{\"exit\":0") {
            exits[0] += 1;
        } else if python.starts_with("{\"exit\":2") {
            exits[1] += 1;
        } else {
            exits[2] += 1;
        }
    }
    eprintln!("help {} errors {} parsed {}", exits[0], exits[1], exits[2]);
    assert!(exits.iter().all(|count| *count > 100), "{exits:?}");
}

#[test]
fn rust_argparse_matches_python_argparse() {
    let corpus = vec![
        (vec![], None),
        (vec!["--help".to_string()], None),
        (vec!["foo".to_string(), "bar".to_string()], None),
        (vec!["--stdio=false".to_string()], None),
        (vec!["--port".to_string(), "\u{1c}18795".to_string()], None),
        (vec!["--root".to_string(), "-a b".to_string()], None),
    ];
    check_parity(
        "agiw.orchestrator_mcp",
        &parser(home()),
        corpus,
        &[],
        &OPTIONS,
        &VALUES,
    );
}

#[test]
fn rust_mem_guard_parser_matches_python() {
    let mut corpus: Vec<(Vec<String>, Option<&str>)> = vec![(vec![], None)];
    for command in MEM_GUARD_COMMANDS {
        for columns in COLUMNS {
            corpus.push((vec![command.to_string(), "-h".to_string()], columns));
            corpus.push((vec![command.to_string(), "--bogus".to_string()], columns));
        }
    }
    let values: Vec<&str> = VALUES.iter().chain(&MEM_GUARD_VALUES).copied().collect();
    check_parity(
        "mem_guard",
        &mem_guard_cli::parser(),
        corpus,
        &MEM_GUARD_COMMANDS,
        &MEM_GUARD_OPTIONS,
        &values,
    );
}

#[test]
// agiw/orchestrator_mcp.py: def _parser()
fn append_keeps_codepoints() {
    python_version::require_python();
    let mut item = json::PyStr::from("a");
    item.push_codepoint(0xdcff);
    let argv = [json::PyStr::from("--fleet-config"), item];
    let input = Value::object(vec![
        (
            "argv",
            Value::Array(argv.iter().map(Value::string).collect()),
        ),
        ("columns", Value::Null),
    ]);
    let output = oracle_batch::run(
        Command::new(oracle_batch::python())
            .args(["-IB", "-c", ORACLE])
            .arg(repository_root())
            .arg("agiw.orchestrator_mcp")
            .env_clear()
            .env("HOME", home()),
        &(json::dumps(&input, DUMPS_COMPACT_SORTED) + "\n"),
    );
    let expected = json::loads_with_message(&output).unwrap();
    let Parsed::Namespace(ns) = parser(home()).parse_py_args(&argv, None) else {
        panic!("parse")
    };
    let values = ns["fleet_config"].as_strings().unwrap();
    assert_eq!(
        expected.get("ns").unwrap().get("fleet_config"),
        Some(&Value::Array(
            values.into_iter().map(Value::string).collect()
        ))
    );
}
