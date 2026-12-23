use super::fuzz_support::{soup, XorShift64Star};
use super::{oracle, Temp};
use agiw_orchestrator_mcp::argparse::{Parsed, Value as Arg};
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::{PyStr, Value};
use agiw_orchestrator_mcp::server::cli::{parse_args, parse_port, read_native_capability};
use std::io::Cursor;
use Value::{Array, Bool, Null};

// server.py: def parse_port(value)
fn port_case(input: &str) -> (Value, Value) {
    let result = match parse_port(input) {
        Ok(port) => Array(vec![s("ok"), num(usize::from(port))]),
        Err(error) => Array(vec![s(error.code()), s(&error.message)]),
    };
    (Array(vec![s("port"), s(input)]), result)
}

// server.py: def read_native_capability(parent_pid, stream=None)
fn pipe_case(parent: i32, fill: &str, size: usize, suffix: &str) -> (Value, Value) {
    let text = fill.repeat(size);
    let input = format!("{text}{suffix}");
    let mut stream = Cursor::new(input.as_bytes());
    let pid = if parent == 1 {
        agiw_posix_sys::getppid()
    } else {
        parent
    };
    let answer = read_native_capability(pid, &mut stream);
    let used = input[..stream.position() as usize].chars().count();
    (
        Array(vec![
            s("pipe"),
            Value::integer(i128::from(parent)),
            s(fill),
            num(size),
            s(suffix),
        ]),
        Array(vec![
            Bool(answer.is_some()),
            Bool(answer.as_deref() == Some(&text)),
            num(used),
        ]),
    )
}

// server.py: def main()
fn args_case(columns: &str, args: &[String]) -> (Value, Value) {
    let outcome = parse_args(args, Some(columns));
    parsed_case(columns, Array(args.iter().map(s).collect()), outcome)
}

// server.py: def main()
fn parsed_case(columns: &str, args: Value, parsed: Parsed) -> (Value, Value) {
    let outcome = match parsed {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => Array(vec![num(usize::from(code)), s(&stdout), s(&stderr), Null]),
        Parsed::Namespace(ns) => {
            let entries = ns
                .into_iter()
                .map(|(key, value)| {
                    let value = match value {
                        Arg::Bool(v) => Bool(v),
                        Arg::Int(n) => Value::Integer(n.lexeme()),
                        Arg::None => Null,
                        Arg::Str(t) => Value::String(t),
                        _ => panic!("unexpected argument"),
                    };
                    (key.into(), value)
                })
                .collect();
            Array(vec![num(0), s(""), s(""), Value::Object(entries)])
        }
    };
    (Array(vec![s("args"), s(columns), args]), outcome)
}

#[test]
// server.py: def main()
fn arguments_port_and_native_pipe_match_python() {
    let root = Temp::new();
    let path = root.0.to_str().unwrap();
    let config = format!("{path}//./present.json");
    std::fs::write(&config, b"{}").unwrap();
    let missing = format!("{path}/absent.json");
    let present_flag = format!("--config={config}");
    let missing_flag = format!("--co={missing}");
    let jobs = format!("--check-jobs-config={path}/./jobs.json");
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_BEEF, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse::<usize>().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    for text in [
        "",
        "1",
        "0",
        "-0",
        "-1",
        "65535",
        "65536",
        "6553.5",
        "1_2",
        "0__1",
        "٣٤",
        "\u{a0}+４２\u{a0}",
        "+",
        "0xff",
        "00_000",
        "0\n9",
        "\u{1c}1",
        "-99999999999999999999999999999999999999999",
        &"9".repeat(4301),
        &"x".repeat(250),
    ] {
        cases.push(port_case(text));
    }
    for parent in [-1, 0, 1] {
        for (fill, size, suffix) in [
            ("0", 64, "\n"),
            ("a", 64, "\nrest"),
            ("f", 64, ""),
            ("b", 64, "\r\n"),
            ("e", 63, "\n"),
            ("a", 65, "\n"),
            ("1", 73, "\n"),
            ("A", 64, "\n"),
            ("g", 64, "\n"),
            ("é", 69, "\n"),
            ("", 0, "\n"),
            ("0123456789abcdef", 4, "\n"),
        ] {
            cases.push(pipe_case(parent, fill, size, suffix));
        }
    }
    let columns = ["22", "24", "60", "80", "145"];
    for column in columns {
        for args in [
            vec![],
            vec!["--help"],
            vec!["-h"],
            vec!["--port", "65535"],
            vec!["--port", "-1"],
            vec!["--port", "65536"],
            vec!["--port", "bad"],
            vec!["--po=０_１"],
            vec!["--p"],
            vec!["--peer", "--publish", "--l2", "--durable"],
            vec!["--parent-pid", "bad"],
            vec!["--parent-pid", "0"],
            vec!["--port", "-1", "--help"],
            vec!["--help", "--po=65536"],
            vec!["--port", "1", "--port=2"],
            vec!["--check"],
            vec!["--config", &config],
            vec![&missing_flag],
            vec![&present_flag, &jobs],
            vec!["--unknown", "--"],
        ] {
            cases.push(args_case(
                column,
                &args.into_iter().map(str::to_string).collect::<Vec<_>>(),
            ));
        }
    }
    let words = [
        "-h",
        "--help",
        "--p",
        "--port",
        "--po",
        "--po=1_2",
        "-1",
        "0",
        "1",
        "65536",
        "--",
        "--durable",
        "--l",
        "--l2-open",
        "--publish-status",
        "--publish-status=x",
        "--pe",
        "--parent-pid",
        "--parent-pid=987654321098765432109876543210",
        &present_flag,
        &missing_flag,
        &jobs,
        "--c",
        "bad",
        "--unsupported",
    ];
    for _ in 0..count {
        let text = if rng.below(2) == 0 {
            soup(&mut rng, 6)
        } else {
            format!("{}", rng.below(70000) as isize - 1000)
        };
        cases.push(port_case(&text));
        cases.push(pipe_case(
            *rng.choice(&[1, 1, 0, -1]),
            rng.choice(&["a", "b", "7", "X", "🌿"]),
            62 + rng.below(7),
            rng.choice(&["", "\n", "\nextra", "\r\n"]),
        ));
        let mut args = (0..rng.below(9))
            .map(|_| rng.choice(&words).to_string())
            .collect::<Vec<_>>();
        if rng.below(2) == 0 {
            args.insert(0, format!("--port={text}"));
        }
        let width = rng.below(160).to_string();
        cases.push(args_case(&width, &args));
    }
    let (input, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let actual = oracle(include_str!("../server_cli.pyfragment"), &root.0, &input);
    for (index, (left, right)) in actual.iter().zip(&expected).enumerate() {
        assert_eq!(left, right, "case {index}: {:?}", input[index]);
    }
}

#[test]
// server.py: def main()
fn surrogate_config_paths() {
    let root = Temp::new();
    let (mut rng, count) = super::corpus();
    let mut cases = Vec::new();
    for i in 0..count + 2 {
        let mut path =
            agiw_orchestrator_mcp::python_str::fsdecode(root.0.as_os_str()) + "//./config-";
        path.push_codepoint(match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        for key in ["--config", "--check-jobs-config"] {
            let args = [PyStr::from(key), path.clone()];
            let parsed = agiw_orchestrator_mcp::server::cli::parse_py_args(&args, Some("80"));
            cases.push(parsed_case(
                "80",
                Array(args.iter().map(s).collect()),
                parsed,
            ));
        }
    }
    let (input, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    assert_eq!(
        oracle(include_str!("../server_cli.pyfragment"), &root.0, &input),
        expected
    );
}
