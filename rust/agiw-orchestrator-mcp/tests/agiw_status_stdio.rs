pub mod suite_oracle;

use agiw_orchestrator_mcp::json::Value;
use suite_oracle::{corpus, Oracle};

const SCRIPT: &str = include_str!("agiw_status_stdio.pyfragment");

// agiw_status.py: def main(argv=None)
fn compare(oracle: &mut Oracle, args: &[&str], environment: &[(&str, &str)], output: &str) {
    let request = Value::Array(vec![
        Value::string(env!("CARGO_BIN_EXE_agiw-status")),
        Value::Array(args.iter().copied().map(Value::string).collect()),
        Value::object(
            environment
                .iter()
                .map(|&(name, value)| (name, Value::string(value)))
                .collect(),
        ),
        Value::string(output),
    ]);
    let result = oracle.ask(&request);
    let Value::Array(pair) = &result else {
        unreachable!()
    };
    assert_eq!(pair[0], pair[1], "Python vs Rust: {request:?}");
}

#[test]
// agiw_status.py: def main(argv=None)
fn broken_pipe() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(4);
    let random = (0..count).map(|_| rng.below(100).to_string());
    for flag in ["0", "1", "", "yes", "00"]
        .map(String::from)
        .into_iter()
        .chain(random)
    {
        for args in [&["--endpoint", "missing"][..], &["--json"], &["--help"]] {
            compare(&mut oracle, args, &[("PYTHONUNBUFFERED", &flag)], "pipe");
        }
    }
}

#[test]
// agiw_status.py: def main(argv=None)
fn stream_encoding() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(5);
    let codecs = [
        "utf-8",
        "utf-16-le",
        "utf-16-be",
        "utf-16",
        "utf-32",
        "utf-32le",
        "utf-32-be",
        "utf-8-sig",
        "UTF_16_LE:strict",
        "ascii",
        "latin1",
    ];
    for codec in codecs {
        let settings = [("PYTHONIOENCODING", codec)];
        for args in [&["--endpoint", "missing"][..], &["--help"], &["--é🚀"]] {
            compare(&mut oracle, args, &settings, "capture");
        }
    }
    for _ in 0..count {
        let codec = rng.choice(&codecs);
        let flag = rng.choice(&["0", "1"]);
        compare(
            &mut oracle,
            &["--endpoint", "missing"],
            &[("PYTHONIOENCODING", codec), ("PYTHONUNBUFFERED", flag)],
            "capture",
        );
    }
}

#[test]
// agiw_status.py: def main(argv=None)
fn terminal_help() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(8);
    let widths = [80, 40, 0, 120]
        .into_iter()
        .chain((0..count).map(|_| 32 + rng.below(100)));
    for width in widths {
        compare(&mut oracle, &["--help"], &[], &width.to_string());
    }
    for columns in ["", "0", "-1", "invalid", "80"] {
        compare(&mut oracle, &["--help"], &[("COLUMNS", columns)], "40");
    }
}
