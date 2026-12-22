use super::suite_oracle::{corpus, Oracle};
use agiw_orchestrator_mcp::json::{self, Value};
use Value::Array;

const SCRIPT: &str = include_str!("../agiw_status_codecs.pyfragment");
const MISSING: &[&str] = &["--endpoint", "missing"];

// agiw_status.py: def main(argv=None)
fn compare(oracle: &mut Oracle, setting: &[u8], args: &[&str], failures: &mut Vec<String>) {
    let result = oracle.ask(&Array(vec![
        Value::string(env!("CARGO_BIN_EXE_agiw-status")),
        Array(args.iter().copied().map(Value::string).collect()),
        Array(setting.iter().map(|&b| Value::integer(b.into())).collect()),
        Value::string(std::env::current_exe().unwrap().to_str().unwrap()),
    ]));
    let Array(pair) = &result else { unreachable!() };
    if pair[0] != pair[1] {
        failures.push(format!(
            "{setting:?} {} {args:?} {}",
            String::from_utf8_lossy(setting),
            json::dumps(&result, json::DUMPS_COMPACT)
        ));
    }
}

// agiw_status.py: def main(argv=None)
pub(super) fn check() {
    non_utf8_setting();
    supported_aliases_and_modules();
    separators_and_empty_names();
    parser_diagnostics();
}

// agiw_status.py: def main(argv=None)
fn non_utf8_setting() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut failures = Vec::new();
    let (mut rng, count) = corpus(4);
    for setting in [
        b"\xff".as_slice(),
        b"utf-8\x80:ignore",
        b"ascii:\xff",
        b":\xff",
        b"ascii:ab\xff\xff",
        b"---:\xff",
    ] {
        compare(&mut oracle, setting, MISSING, &mut failures);
    }
    for _ in 0..count {
        compare(
            &mut oracle,
            &[128 + rng.below(128) as u8],
            MISSING,
            &mut failures,
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// encodings/__init__.py: def search_function(encoding)
fn supported_aliases_and_modules() {
    let mut oracle = Oracle::new(SCRIPT);
    let aliases = oracle.ask(&Value::string("aliases"));
    let Array(names) = &aliases else {
        unreachable!()
    };
    let mut failures = Vec::new();
    for name in names {
        let setting = name.as_str().unwrap().as_bytes();
        compare(&mut oracle, setting, MISSING, &mut failures);
        compare(&mut oracle, setting, &["--é🚀"], &mut failures);
    }
    compare(&mut oracle, b"L1", MISSING, &mut failures);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// encodings/__init__.py: def normalize_encoding(encoding)
fn separators_and_empty_names() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut failures = Vec::new();
    let (mut rng, count) = corpus(8);
    for name in [
        "---",
        "u-t-f-8",
        "utf8sig",
        "utf16le",
        "usascii",
        "iso88591",
        "utf.8",
        "utf.8.sig",
        "utf.16be",
        "utf8.ucs4",
        "iso_646.irv_1991",
        "iso_646_irv_1991",
        "us.ascii",
        "utf..8",
        "utf  !!8",
        "UTF@8_SIG",
        "é",
        "utfé8",
        "uétf8",
        "utf-8:",
        ":",
        ":strict",
        "",
        "utf-8:bad:handler",
    ] {
        compare(&mut oracle, name.as_bytes(), MISSING, &mut failures);
    }
    for _ in 0..count {
        let parts = rng.choice(&[
            ("utf", "8"),
            ("utf8", "ucs4"),
            ("u", "tf8"),
            ("iso", "8859_1"),
        ]);
        let sep = rng.choice(&["!", ".", "-_-", " ", "?", "é"]);
        let name = format!(" {}{sep}{}-", parts.0, parts.1);
        compare(&mut oracle, name.as_bytes(), MISSING, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// argparse.py: def _print_message(self, message, file=None)
fn parser_diagnostics() {
    let mut oracle = Oracle::new(SCRIPT);
    let mut failures = Vec::new();
    for setting in [
        "ascii:strict",
        "latin-1:strict",
        "ascii:unknown",
        "utf-8:surrogatepass",
    ] {
        for args in [&["--help"], &["--endpoint"], &["--é🚀"]] {
            compare(&mut oracle, setting.as_bytes(), args, &mut failures);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
