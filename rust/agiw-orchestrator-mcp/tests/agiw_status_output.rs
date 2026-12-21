pub mod suite_oracle;

use agiw_orchestrator_mcp::agiw_status_program;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use std::process::ExitCode;
use suite_oracle::{corpus, Oracle};
use Value::{Array, Bool, Null};

// agiw_status.py: def main(argv=None)
fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--fixture") {
        let raw = std::io::read_to_string(std::io::stdin()).unwrap();
        let Parsed::Value(data) = json::loads(&raw, json::LOADS) else {
            panic!("invalid fixture")
        };
        let args = std::env::args()
            .skip(2)
            .map(json::PyStr::from)
            .collect::<Vec<_>>();
        return agiw_status_program::run(&args, |_| data);
    }
    let mut oracle = Oracle::new(include_str!("agiw_status_output.pyfragment"));
    let child = std::env::current_exe().unwrap();
    let mut failures = Vec::new();
    let mut check = |args: &[&str], out: &str, err: &str, data: Value| {
        let argv = args.iter().copied().map(Value::string).collect::<Vec<_>>();
        let binary = if data == Null {
            env!("CARGO_BIN_EXE_agiw-status")
        } else {
            child.to_str().unwrap()
        };
        let size = json::dumps(&data, json::DUMPS_COMPACT).len();
        let result = oracle.ask(&Array(vec![
            Value::string(binary),
            Array(argv),
            Value::string(out),
            Value::string(err),
            data,
        ]));
        if matches!(&result, Array(pair) if pair.first() == Some(&Bool(true))) {
            return;
        }
        let args = if args.first().is_some_and(|s| s.len() > 100) {
            &["large error"][..]
        } else {
            args
        };
        failures.push(format!(
            "{args:?} {size} {out}/{err} {}",
            json::dumps(&result, json::DUMPS_COMPACT)
        ));
    };
    for args in [
        &[][..],
        &["--json"],
        &["--endpoint", "missing"],
        &["--json", "--endpoint=missing"],
        &["--j", "--end", "missing"],
        &["--help"],
        &["-h"],
        &["--h"],
        &["--endpoint"],
        &["--bad"],
        &["--json=x"],
    ] {
        check(args, "ok", "ok", Null);
        for mode in ["closed", "pipe", "readonly", "limit", "null", "read_null"] {
            check(args, mode, "ok", Null);
            check(args, "ok", mode, Null);
        }
    }
    for mode in ["closed", "pipe", "readonly", "limit"] {
        check(&["--help"], "pipe", mode, Null);
        check(&["--help"], "closed", mode, Null);
        check(&["--bad"], mode, "closed", Null);
        check(&[], "pipe", mode, Null);
        check(&[&"x".repeat(65536)], "ok", mode, Null);
    }
    let (mut rng, count) = corpus(8);
    let mut sizes = vec![
        4095, 4096, 4097, 8191, 8192, 8193, 16382, 16383, 16384, 16385, 65536,
    ];
    sizes.extend((0..count).map(|_| 8000 + rng.below(9000)));
    for size in sizes {
        let data = Value::object(vec![
            ("machines", Array(vec![])),
            (
                "fleetState",
                Value::object(vec![("summary", Value::string("x".repeat(size)))]),
            ),
        ]);
        for args in [&[][..], &["--json"]] {
            check(args, "pipe", "ok", data.clone());
            if matches!(size, 4095..=4097 | 8191..=8193 | 16383 | 16384 | 65536) {
                for mode in ["ok", "closed", "readonly", "limit"] {
                    check(args, mode, "ok", data.clone());
                }
            }
            if size == 65536 {
                for mode in ["closed", "pipe", "readonly", "limit"] {
                    check(args, "pipe", mode, data.clone());
                }
            }
        }
    }
    for (length, rows) in [(1024, 10), (1024, 24), (8192, 2), (65536, 1)] {
        let row = Value::object(vec![
            ("host", Value::string("mac")),
            ("state", Value::string("unknown")),
            ("reasonCode", Value::string("x".repeat(length))),
        ]);
        let data = Value::object(vec![
            ("machines", Array(vec![row; rows])),
            (
                "fleetState",
                Value::object(vec![("summary", Value::string("first"))]),
            ),
        ]);
        for mode in ["pipe", "readonly", "limit"] {
            check(&[], mode, "ok", data.clone());
        }
    }
    for point in [0xd800, 0xdcff] {
        let data = Value::object(vec![
            ("machines", Array(vec![])),
            (
                "fleetState",
                Value::object(vec![(
                    "summary",
                    Value::string(json::PyStr::from_iter([point])),
                )]),
            ),
        ]);
        check(&[], "ok", "ok", data.clone());
        check(&[], "closed", "ok", data.clone());
        check(&["--json"], "ok", "ok", data);
    }
    assert!(
        failures.is_empty(),
        "args stdout/stderr [match, Python, Rust]\n{}",
        failures.join("\n")
    );
    ExitCode::SUCCESS
}
