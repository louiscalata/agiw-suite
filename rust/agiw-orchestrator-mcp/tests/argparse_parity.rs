mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::argparse::{parse_args, Parsed};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const HOME: &str = "/home/fuzz";

const ORACLE: &str = r#"
import contextlib, io, json, os, sys
sys.path.insert(0, sys.argv[1])
os.environ["HOME"] = "/home/fuzz"
from agiw.orchestrator_mcp import _parser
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
        ns["port"] = str(ns["port"])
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
fn token(rng: &mut XorShift64Star) -> String {
    match rng.below(7) {
        0 | 1 => rng.choice(&OPTIONS).to_string(),
        2 | 3 => rng.choice(&VALUES).to_string(),
        4 => format!("{}={}", rng.choice(&OPTIONS), rng.choice(&VALUES)),
        5 => format!("{}{}", rng.choice(&OPTIONS), rng.choice(&VALUES)),
        _ => soup(rng, 3),
    }
}

// CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
fn rust_result(argv: &[String], columns: Option<&str>) -> String {
    let strings = |items: &[String]| Value::Array(items.iter().map(|s| Value::string(s)).collect());
    let optional = |items: &Option<Vec<String>>| items.as_deref().map_or(Value::Null, strings);
    let value = match parse_args(argv, HOME, columns) {
        Parsed::Namespace(arguments) => Value::object(vec![(
            "ns",
            Value::object(vec![
                ("stdio", Value::Bool(arguments.stdio)),
                ("host", Value::string(&arguments.host)),
                ("port", Value::String(arguments.port.lexeme())),
                ("token_file", Value::string(&arguments.token_file)),
                ("no_auth", Value::Bool(arguments.no_auth)),
                ("allow_origins", optional(&arguments.allow_origins)),
                ("root", Value::string(&arguments.root)),
                (
                    "free_pool_call",
                    arguments
                        .free_pool_call
                        .as_deref()
                        .map_or(Value::Null, Value::string),
                ),
                ("fleet_config", strings(&arguments.fleet_config)),
                ("gh", Value::string(&arguments.gh)),
                ("repos", optional(&arguments.repos)),
            ]),
        )]),
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => Value::object(vec![
            ("exit", Value::integer(i128::from(code))),
            ("stdout", Value::String(stdout)),
            ("stderr", Value::String(stderr)),
        ]),
    };
    json::dumps(&value, DUMPS_COMPACT_SORTED)
}

#[test]
fn rust_argparse_matches_python_argparse() {
    python_version::require_python();
    let cases: usize =
        std::env::var("AGIW_FUZZ_CASES").map_or(20000, |text| text.parse().expect("cases"));
    let seed: u64 =
        std::env::var("AGIW_FUZZ_SEED").map_or(0xA26_9A25, |text| text.parse().expect("seed"));
    let mut rng = XorShift64Star::new(seed);
    let mut corpus: Vec<(Vec<String>, Option<&str>)> = vec![
        (vec![], None),
        (vec!["--help".to_string()], None),
        (vec!["foo".to_string(), "bar".to_string()], None),
        (vec!["--stdio=false".to_string()], None),
        (vec!["--port".to_string(), "\u{1c}18795".to_string()], None),
        (vec!["--root".to_string(), "-a b".to_string()], None),
    ];
    for columns in COLUMNS {
        corpus.push((vec!["-h".to_string()], columns));
        corpus.push((vec!["--bogus".to_string()], columns));
    }
    for _ in 0..cases {
        let count = rng.below(6);
        let argv: Vec<String> = (0..count).map(|_| token(&mut rng)).collect();
        let columns = *rng.choice(&COLUMNS);
        corpus.push((argv, columns));
    }
    let input: String = corpus
        .iter()
        .map(|(argv, columns)| {
            let case = Value::object(vec![
                (
                    "argv",
                    Value::Array(argv.iter().map(|s| Value::string(s)).collect()),
                ),
                ("columns", columns.map_or(Value::Null, Value::string)),
            ]);
            json::dumps(&case, DUMPS_COMPACT_SORTED) + "\n"
        })
        .collect();
    let mut child = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            ORACLE,
            repository_root().to_str().expect("UTF-8"),
        ])
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).expect("feed"));
    let output = child.wait_with_output().expect("python output");
    drop(writer);
    assert!(output.status.success(), "oracle failed");
    let expected: Vec<String> = String::from_utf8(output.stdout)
        .expect("UTF-8")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(expected.len(), corpus.len());
    let mut exits = [0usize; 3];
    for ((argv, columns), python) in corpus.iter().zip(&expected) {
        let rust = rust_result(argv, *columns);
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
