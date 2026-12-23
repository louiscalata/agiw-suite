pub mod suite_oracle;
mod tool_checkout;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::server::{
    handler::{Handler, Options},
    SnapshotStore,
};
use agiw_orchestrator_mcp::suite_monitor;
use std::fs;
use std::process::Command;
use std::sync::Arc;
use suite_oracle::Oracle;
use Value::{Array, Null};

const SOURCE: &str = include_str!("suite_depth.pyfragment");
const URLS: &str = r#"{"linux-5080":"","mbp-muse":"","mini-ollama":"","macpro-router":""}"#;

// suite_monitor.py: def collect_suite(now=None, config=None)
fn config(shape: &str, depth: usize, leaf: &str) -> String {
    let mut open = String::new();
    let mut close = String::new();
    for i in 0..depth {
        if i == 0 || shape == "list" || (shape == "mixed" && i % 2 == 0) {
            open.push('[');
            close.push(']');
        } else {
            open.push_str(r#"{"x":"#);
            close.push('}');
        }
    }
    let close: String = close.chars().rev().collect();
    format!(
        r#"{{"local_urls":{URLS},"path":"","ledgers":{{"astra":"ledger"}},"routes_ledger":"ledger","pipeline":{{"tier_labels":{open}{leaf}{close}}}}}"#
    )
}

// suite_monitor.py: def main(argv=None)
fn cli(args: &[&str], cases: &[(&str, usize, &str)]) {
    let mut oracle = Oracle::new(SOURCE);
    let program = tool_checkout::program(env!("CARGO_BIN_EXE_suite-monitor"), &[]);
    let path = oracle.home.join("config");
    let query = Array(vec![
        s("labels"),
        s("cli"),
        Array(args.iter().map(s).collect()),
    ]);
    for &(shape, depth, leaf) in cases {
        fs::write(&path, config(shape, depth, leaf)).unwrap();
        let expected = oracle.ask(&query);
        let output = Command::new(&program.path)
            .args(args)
            .env_clear()
            .env("HOME", &oracle.home)
            .env("AGIW_SUITE_CONFIG", &path)
            .current_dir(&oracle.home)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let case = format!("{args:?} {shape} {depth} {leaf}");
        let code = output
            .status
            .code()
            .unwrap_or_else(|| panic!("{case}: {} {stderr}", output.status));
        let Array(expected) = &expected else {
            panic!("oracle output")
        };
        assert_eq!(Value::integer(code.into()), expected[0], "{case}: {stderr}");
        assert_eq!(s(stderr), expected[2], "{case}");
        let mut stdout = String::from_utf8(output.stdout).unwrap();
        if code == 0 && args.contains(&"--json") {
            let data = json::loads_with_message(&stdout).unwrap();
            let stamp = data.get("generated_at").unwrap().as_str().unwrap();
            stdout = stdout.replace(stamp, "");
        }
        assert_eq!(s(stdout), expected[1], "{case}");
        let ledger = oracle.home.join("ledger");
        assert_eq!(Value::Bool(ledger.exists()), expected[3], "{case}");
        if ledger.exists() {
            fs::remove_file(ledger).unwrap();
        }
    }
}

// suite_monitor.py: def _redact(value)
fn boundaries(limit: usize) -> Vec<(&'static str, usize, &'static str)> {
    let mut cases = vec![];
    for shape in ["list", "object", "mixed"] {
        for depth in limit - 1..=limit + 1 {
            cases.push((shape, depth, "0"));
        }
    }
    cases
}

#[test]
// suite_monitor.py: def main(argv=None)
fn tier_labels_json() {
    let mut cases = boundaries(995);
    for depth in 993..=995 {
        cases.push(("mixed", depth, r#""1.2.3.4""#));
        cases.push(("list", depth + 2, ""));
    }
    cli(&["--json"], &cases);
}

#[test]
// suite_monitor.py: def main(argv=None)
fn tier_labels_table() {
    cli(&[], &boundaries(995));
}

#[test]
// suite_monitor.py: def main(argv=None)
fn tier_labels_cli_does_not_abort() {
    cli(&["--json"], &boundaries(9997));
}

#[test]
// suite_monitor.py: def main(argv=None)
fn tier_labels_record() {
    cli(&["record", "--lane", "astra"], &boundaries(9997));
}

#[test]
// suite_monitor.py: def main(argv=None)
fn tier_labels_route() {
    cli(
        &["route", "--lane", "nisi", "--task", "test"],
        &boundaries(9997),
    );
}

#[test]
// server.py: def do_GET(self)
fn tier_labels_handler() {
    let path = "suite-labels.json";
    if std::env::var("AGIW_SUITE_CONFIG").as_deref() != Ok(path) {
        let dir = tool_checkout::FixtureDir::new("suite-labels-");
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tier_labels_handler"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &dir.0)
            .env("TMPDIR", &dir.0)
            .env("AGIW_SUITE_CONFIG", path)
            .current_dir(&dir.0)
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        return;
    }
    let mut oracle = Oracle::new(SOURCE);
    fs::File::create_new(path).unwrap();
    let headers = [("Host".into(), "127.0.0.1:18950".into())];
    let query = Array(vec![s("labels"), s("GET"), Null]);
    for (i, (shape, depth, leaf)) in boundaries(492)
        .into_iter()
        .chain(boundaries(985))
        .enumerate()
    {
        let raw = config(shape, depth, leaf);
        fs::write(oracle.home.join("config"), &raw).unwrap();
        let expected = oracle.ask(&query);
        let root = oracle.home.join(i.to_string());
        let mut options = Options::new(&root);
        options.suite = Arc::new(move |router| {
            suite_monitor::cached_suite_in(&root, router)
                .inspect_err(|e| {
                    assert_eq!(e.class, "RecursionError");
                    assert_eq!(e.message, "maximum recursion depth exceeded");
                })
                .map(Some)
        });
        let handler = Handler::new(18950, Arc::new(SnapshotStore::new()), options);
        let request = || {
            handler
                .dispatch("GET", "/api/suite", &headers, |_| None)
                .map_or_else(
                    || s("RECURSIONERROR"),
                    |response| num(response.status.into()),
                )
        };
        fs::write(path, raw).unwrap();
        let first = request();
        fs::write(path, config("list", 1, "0")).unwrap();
        assert_eq!(Array(vec![first, request()]), expected, "{shape} {depth}");
    }
}
