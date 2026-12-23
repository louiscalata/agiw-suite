#[path = "agiw_status_output/codecs.rs"]
mod codecs;
pub mod suite_oracle;

use agiw_orchestrator_mcp::agiw_status_program;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use std::process::ExitCode;
use suite_oracle::{corpus, Oracle};
use Value::{Array, Bool, Null};

// CPython 3.13, codecs.py: def namereplace_errors(exc)
fn namereplace_bytes(failures: &mut Vec<String>) {
    let mut oracle = Oracle::new(include_str!("agiw_status_namereplace.pyfragment"));
    let binary = std::env::current_exe().unwrap();
    for encoding in ["ascii", "latin-1"] {
        for start in (0..0x110000).step_by(0x8000) {
            let result = oracle.ask(&Array(vec![
                Value::string(binary.to_str().unwrap()),
                Value::string(encoding),
                Value::integer(start),
                Value::integer(start + 0x8000),
            ]));
            if !matches!(&result, Array(rows) if rows.is_empty()) {
                failures.push(format!(
                    "{encoding} [point, Python hex, Rust hex] {}",
                    json::dumps(&result, json::DUMPS_COMPACT)
                ));
            }
        }
    }
}

// agiw_status.py: def main(argv=None)
fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--fixture") {
        let raw = std::fs::read_to_string("summary.json").unwrap();
        let Parsed::Value(data) = json::loads(&raw, json::LOADS) else {
            panic!("invalid fixture")
        };
        if data == Null {
            std::fs::write("main-pthread", agiw_posix_sys::pthread_self().to_string()).unwrap();
        }
        let args = std::env::args()
            .skip(2)
            .map(json::PyStr::from)
            .collect::<Vec<_>>();
        if let Some(Value::Integer(repeats)) = data.get("help_repetitions") {
            for _ in 0..repeats.parse::<usize>().unwrap() {
                let code = agiw_status_program::run(&args, |_| Ok(Null));
                if code != ExitCode::SUCCESS {
                    return code;
                }
            }
            return ExitCode::SUCCESS;
        }
        return agiw_status_program::run(&args, |_| Ok(data));
    }
    codecs::check();
    let mut oracle = Oracle::new(include_str!("agiw_status_output.pyfragment"));
    let child = std::env::current_exe().unwrap();
    let mut failures = Vec::new();
    let comparisons = std::cell::Cell::new(0);
    let mut compare = |args: &[&str], out: &str, err: &str, data: Value, close_stdin: bool| {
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
            Bool(close_stdin),
        ]));
        comparisons.set(comparisons.get() + 1);
        if matches!(&result, Array(pair) if pair.first() == Some(&Bool(true))) {
            return;
        }
        let args = if args.first().is_some_and(|s| s.len() > 100) {
            &["large error"][..]
        } else {
            args
        };
        failures.push(format!(
            "{args:?} {size} {close_stdin} {out}/{err} {}",
            json::dumps(&result, json::DUMPS_COMPACT)
        ));
    };
    let modes = ["ok", "rw_null", "read_null", "null", "closed"];
    let large = Value::object(vec![
        ("machines", Array(vec![])),
        (
            "fleetState",
            Value::object(vec![("summary", Value::string("x".repeat(65536)))]),
        ),
    ]);
    let repeated_help = Value::object(vec![("help_repetitions", Value::integer(64))]);
    let invalid = "x".repeat(65536);
    for out in modes {
        for err in modes {
            for close_stdin in [false, true] {
                if close_stdin && out != "closed" && err != "closed" {
                    continue;
                }
                for args in [&[][..], &["--json"]] {
                    compare(args, out, err, Null, close_stdin);
                    compare(args, out, err, large.clone(), close_stdin);
                }
                compare(&["--help"], out, err, Null, close_stdin);
                compare(&["--help"], out, err, repeated_help.clone(), close_stdin);
                for args in [&["--bad"], &[invalid.as_str()]] {
                    compare(args, out, err, Null, close_stdin);
                }
            }
        }
    }
    assert_eq!(comparisons.get(), 272);
    let mut check = |args: &[&str], out: &str, err: &str, data: Value| {
        compare(args, out, err, data, false);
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
    for encoding in [
        "utf-8",
        "utf-16-le",
        "utf-16",
        "utf-8-sig",
        "utf-32",
        "utf-32-be",
        "ascii",
        "ascii:ignore",
        "ascii:replace",
        "latin-1:backslashreplace",
        "latin-1:xmlcharrefreplace",
    ] {
        let data = Value::object(vec![
            ("machines", Array(vec![])),
            (
                "fleetState",
                Value::object(vec![("summary", Value::string("café ☁🚀"))]),
            ),
        ]);
        for args in [&[][..], &["--json"]] {
            check(args, &format!("encoding={encoding}"), "ok", data.clone());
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
    let mut encoded = |setting: &str, summary: json::PyStr| {
        let data = Value::object(vec![
            ("machines", Array(vec![])),
            (
                "fleetState",
                Value::object(vec![("summary", Value::string(summary))]),
            ),
        ]);
        check(&[], &format!("encoding={setting}"), "ok", data);
    };
    for setting in [
        "ascii:namereplace",
        "latin-1:namereplace",
        "cp367:namereplace",
    ] {
        encoded(setting, "café ☁🚀中가\u{80}\u{e000}\u{10ffff}".into());
        for point in [0xf0197, 0xf021c, 0xf0228] {
            encoded(setting, json::PyStr::from_iter([point]));
        }
    }
    for setting in [
        "utf-8:surrogatepass",
        "utf-8-sig:surrogatepass",
        "utf-16:surrogatepass",
        "utf-16-le:surrogatepass",
        "utf-16-be:surrogatepass",
        "utf-32:surrogatepass",
        "utf-32-le:surrogatepass",
        "utf-32-be:surrogatepass",
        "ascii:surrogatepass",
        "latin-1:surrogatepass",
        "ascii:namereplace",
        "utf-8:namereplace",
        "utf-8-sig:namereplace",
        "utf-16:namereplace",
        "utf-32-be:namereplace",
    ] {
        encoded(
            setting,
            json::PyStr::from_iter([0xdc80, 0xd800, 0x78, 0xdfff]),
        );
    }
    for setting in [
        "utf-8-sig:surrogateescape",
        "utf-8:",
        ":strict",
        ":",
        "",
        ":surrogatepass",
        "utf-8:strict:ignore",
        "utf-8:ignore:strict",
        "utf-8::",
        "ascii:strict:replace",
    ] {
        encoded(setting, json::PyStr::from_iter([0xdc80]));
    }
    for _ in 0..count {
        let setting = rng.choice(&["ascii:namereplace", "latin-1:namereplace"]);
        encoded(
            setting,
            json::PyStr::from_iter((0..32).map(|_| rng.below(0x110000) as u32)),
        );
    }
    namereplace_bytes(&mut failures);
    assert!(
        failures.is_empty(),
        "args size stdin_closed stdout/stderr [match, Python, Rust, byte differences in hex]\n{}",
        failures.join("\n")
    );
    ExitCode::SUCCESS
}
