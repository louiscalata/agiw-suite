#[path = "eci_tuning/cli.rs"]
mod cli_tests;
#[path = "eci_tuning/dataset.rs"]
mod dataset;
mod fuzz_support;
#[path = "eci_tuning/ingest.rs"]
mod ingest;
#[path = "eci_tuning/normalize.rs"]
mod normalize;
#[path = "eci_tuning/policy.rs"]
mod policy;
#[path = "eci_tuning/ranking.rs"]
mod ranking;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, at, num, pairs, s, text, without};
use agiw_orchestrator_mcp::eci_tuning as e;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use fuzz_support::{soup, XorShift64Star};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn cases() -> usize {
    std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().expect("cases"))
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn rng(stream: u64) -> XorShift64Star {
    let seed =
        std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse::<u64>().expect("seed"));
    XorShift64Star::new(seed ^ stream.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

const SEEDS: [&str; 3] = ["0", "1", "12345"];

// eci_tuning.py: def main(argv=None)
fn python(home: &Path, seed: &str) -> Command {
    let mut interpreter =
        std::env::var_os("AGIW_PYTHON").map_or_else(|| PathBuf::from("python3"), PathBuf::from);
    if interpreter.is_relative() && interpreter.components().count() > 1 {
        interpreter = std::env::current_dir().unwrap().join(interpreter);
    }
    let mut command = Command::new(interpreter);
    command
        .args(["-B", "-s", "-P"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PYTHONHASHSEED", seed)
        .env("PYTHONUTF8", "1")
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("AGIW_ECI_TUNING_CONFIG", home.join("policy.json"))
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

struct Interpreter {
    child: ChildGuard,
    output: BufReader<ChildStdout>,
}

impl Interpreter {
    // eci_tuning.py: def main(argv=None)
    fn new(home: &Path, seed: &str) -> Self {
        let mut child = ChildGuard(
            python(home, seed)
                .args([
                    "-c",
                    concat!(
                        include_str!("eci_tuning/dataset.pyfragment"),
                        "\n",
                        include_str!("eci_tuning/oracle.pyfragment")
                    ),
                    ROOT,
                ])
                .spawn()
                .expect("set AGIW_PYTHON to CPython 3.13.18 or put python3 on PATH"),
        );
        let output = BufReader::new(child.0.stdout.take().unwrap());
        let mut interpreter = Self { child, output };
        assert_eq!(interpreter.read(), seed);
        interpreter
    }

    // eci_tuning.py: def main(argv=None)
    fn read(&mut self) -> String {
        let mut response = String::new();
        if self.output.read_line(&mut response).unwrap() == 0 {
            panic!(
                "ECI oracle requires CPython 3.13.18 (AGIW_PYTHON or python3 on PATH): {}",
                std::io::read_to_string(self.child.0.stderr.take().unwrap()).unwrap()
            );
        }
        assert_eq!(response.pop(), Some('\n'));
        response
    }

    // eci_tuning.py: def main(argv=None)
    fn finish(&mut self) {
        drop(self.child.0.stdin.take());
        assert_eq!(self.child.0.wait().unwrap().code(), Some(0));
        assert_eq!(
            std::io::read_to_string(self.child.0.stderr.take().unwrap()).unwrap(),
            ""
        );
        assert_eq!(std::io::read_to_string(&mut self.output).unwrap(), "");
    }
}

struct Oracle {
    home: PathBuf,
    interpreters: Vec<Interpreter>,
    counts: BTreeMap<&'static str, usize>,
}

impl Drop for Oracle {
    // eci_tuning.py: def main(argv=None)
    fn drop(&mut self) {
        self.interpreters.clear();
        drop(fs::remove_dir_all(&self.home));
    }
}

impl Oracle {
    // eci_tuning.py: def main(argv=None)
    fn new() -> Self {
        let mut oracle = Self {
            home: mkdtemp("eci-tuning-"),
            interpreters: Vec::new(),
            counts: BTreeMap::new(),
        };
        for name in ["eci_tuning_catalog.json", "eci_tuning_routes.json"] {
            oracle.copy(name);
        }
        for seed in SEEDS {
            oracle
                .interpreters
                .push(Interpreter::new(&oracle.home, seed));
        }
        oracle
    }

    // eci_tuning.py: def load(path)
    fn copy(&self, name: &str) -> PathBuf {
        let target = self.home.join(name);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(Path::new(ROOT).join(name), &target).unwrap();
        target
    }

    // eci_tuning.py: def main(argv=None)
    fn request(&mut self, name: &str, args: &[Value]) -> [String; 3] {
        let line = json::dumps(
            &Value::Array(vec![s(name), Value::Array(args.to_vec())]),
            json::DUMPS_COMPACT,
        );
        let target =
            (name == "apply_policy" && args[2].truthy()).then(|| Path::new(text(&args[1])));
        let before = target.and_then(|p| fs::read(p).ok());
        std::array::from_fn(|i| {
            if let Some(path) = target.filter(|p| i > 0 && fs::read(p).ok() != before) {
                if let Some(bytes) = &before {
                    fs::write(path, bytes).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
            let interpreter = &mut self.interpreters[i];
            writeln!(interpreter.child.0.stdin.as_mut().unwrap(), "{line}").unwrap();
            interpreter.read()
        })
    }

    // eci_tuning.py: def main(argv=None)
    fn fixture(&mut self, name: &'static str) -> Value {
        let replies = self.request("fixture", &[s(name)]);
        assert!(replies.iter().all(|r| r == &replies[0]));
        let response = parse(&replies[0]);
        assert_eq!(array(&response)[0], s("ok"), "{response:?}");
        assert_eq!(&array(&response)[2..], &[s(""), s("")]);
        array(&response)[1].clone()
    }

    // eci_tuning.py: def main(argv=None)
    fn check(&mut self, name: &'static str, args: Vec<Value>, actual: e::Result<Value>) {
        self.compare(name, args, actual, String::new(), String::new());
    }

    // eci_tuning.py: def main(argv=None)
    fn compare(
        &mut self,
        name: &'static str,
        args: Vec<Value>,
        actual: e::Result<Value>,
        out: String,
        err: String,
    ) {
        let mut result = match actual {
            Ok(v) => vec![s("ok"), v],
            Err(e) => vec![s(e.class), s(&e.code()), s(&e.message)],
        };
        result.extend([Value::String(out), Value::String(err)]);
        let got = json::dumps(&Value::Array(result), json::DUMPS_COMPACT);
        let replies = self.request(name, &args);
        let count = self.counts.entry(name).or_default();
        *count += 1;
        let case = *count;
        let same = replies.iter().all(|r| r == &replies[0]);
        if same && got == replies[0] {
            return;
        }
        if !same
            && (matches!(name, "rank" | "rank_normalized")
                || (name == "normalize_run"
                    && replies
                        .iter()
                        .all(|r| r.starts_with("[\"ValidationError\","))))
        {
            assert!(
                replies.contains(&got),
                "{name} case {case} matched no complete Python reply"
            );
        } else if replies.iter().all(|r| r.starts_with("[\"ok\","))
            && (matches!(name, "normalize_run" | "ingest" | "_read_dataset")
                || (!same && matches!(name, "status" | "_configured_view" | "main")))
        {
            for expected in self.request("component_reply", &[]) {
                exact(name, case, &got, &expected);
            }
        } else {
            for expected in replies {
                exact(name, case, &got, &expected);
            }
        }
    }

    // eci_tuning.py: def main(argv=None)
    fn finish(mut self, expected: &[(&str, usize)]) {
        for interpreter in &mut self.interpreters {
            interpreter.finish();
        }
        assert_eq!(self.counts, expected.iter().copied().collect());
    }
}

// eci_tuning.py: def main(argv=None)
fn exact(name: &str, case: usize, got: &str, want: &str) {
    if got != want {
        let offset = got
            .bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let window = |s: &str| s[offset.saturating_sub(100)..s.len().min(offset + 200)].to_owned();
        panic!(
            "{name} case {case} byte {offset}: Rust {:?}, Python {:?}",
            window(got),
            window(want)
        );
    }
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn frozen() -> Value {
    s("2026-12-16T12:00:00.123456Z")
}

// eci_tuning.py: def load(path)
fn path_value(path: &Path) -> Value {
    s(path.to_str().unwrap())
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn save(path: &Path, value: &Value) {
    fs::write(path, json::dumps(value, json::DUMPS_COMPACT)).unwrap();
}

// eci_tuning.py: def ingest(paths, hint=None, require_normalized=False, _documents=None)
fn check_ingest(oracle: &mut Oracle, paths: &[PathBuf], hint: Option<&str>, normalized: bool) {
    let args = vec![
        Value::Array(paths.iter().map(|p| path_value(p)).collect()),
        hint.map_or(Value::Null, s),
        Value::Bool(normalized),
    ];
    oracle.check(
        "ingest",
        args,
        e::ingest_with_clock(paths, hint, normalized, frozen),
    );
}

// eci_tuning.py: def main(argv=None)
fn cli(oracle: &mut Oracle, argv: &[&str], width: usize) {
    let columns = width.to_string();
    let args = argv.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let policy = oracle.home.join("policy.json");
    let (code, out, err) =
        e::try_main_with(&args, Some(&columns), frozen, Some(&policy), &oracle.home).unwrap();
    let output = argv
        .windows(2)
        .find(|a| a[0] == "--output")
        .map(|a| PathBuf::from(a[1]));
    let written = output.as_ref().and_then(|p| fs::read(p).ok());
    if let Some(p) = output.as_ref().filter(|_| written.is_some()) {
        fs::remove_file(p).unwrap();
    }
    oracle.compare(
        "main",
        vec![
            Value::Array(argv.iter().map(|arg| s(arg)).collect()),
            s(&columns),
        ],
        Ok(Value::Array(vec![
            num(code as usize),
            written.map_or(Value::Null, |bytes| {
                Value::String(String::from_utf8(bytes).unwrap())
            }),
        ])),
        out,
        err,
    );
}

// eci_tuning.py: def main(argv=None)
fn golden(oracle: &mut Oracle, paths: &[PathBuf]) {
    check_ingest(oracle, paths, None, false);
    let data = e::ingest_with_clock(paths, None, false, frozen).unwrap();
    let ranking = e::rank(&data);
    oracle.check("rank", vec![data], ranking);
    for command in ["ingest", "validate", "rank", "recommend", "apply", "status"] {
        let mut argv = vec![command];
        argv.extend(paths.iter().map(|path| path.to_str().unwrap()));
        cli(oracle, &argv, 80);
    }
}

#[test]
// eci_tuning.py: def main(argv=None)
fn golden_fixtures() {
    let mut oracle = Oracle::new();
    let results = oracle.copy("test_support/eci_tuning/results.json");
    let manifest = oracle.copy("test_support/eci_tuning/run_manifest.json");
    let items = oracle.copy("test_support/eci_tuning/items.jsonl");
    let paths = [
        results.clone(),
        manifest.clone(),
        items.clone(),
        oracle.copy("test_support/eci_tuning/extra_scores.json"),
        oracle.home.join("eci_tuning_catalog.json"),
        oracle.copy("eci_tuning_data/dataset.json"),
    ];
    for path in &paths {
        assert!(
            path.canonicalize()
                .unwrap()
                .starts_with(oracle.home.canonicalize().unwrap()),
            "golden read outside temp home: {path:?}"
        );
        oracle.check("load", vec![path_value(path)], e::load(path));
        golden(&mut oracle, std::slice::from_ref(path));
    }
    golden(&mut oracle, &paths[..2]);
    golden(&mut oracle, &paths[..4]);
    let runs = oracle.home.join("runs.csv");
    fs::write(
        &runs,
        concat!(
            "run_id,model,machine,status,benchmark,configuration_label,scorer_id,n,",
            "aggregate_score,eci,eci_p05,eci_p95,eci_associations,partial\n",
            "analysis-run,fixture-model,PC,OK,fixture-choice,baseline,strict_choice,",
            "2,0.5,105,94,115,[],False\n"
        ),
    )
    .unwrap();
    let Value::Array(mut records) = e::load(&items).unwrap() else {
        unreachable!()
    };
    for row in &mut records {
        row.set("run_id", s("analysis-run"));
        row.set("correct", num(usize::from(at(row, "correct").truthy())));
    }
    let analysis = oracle.home.join("analysis.json");
    save(&analysis, &Value::Array(records));
    golden(&mut oracle, &[runs, analysis]);
    let fast = oracle.fixture("fast");
    let mut doc = Value::object(vec![
        ("schema_version", num(1)),
        ("runs", Value::Array(vec![])),
        ("items", Value::Array(vec![])),
        ("fast_checks", fast.clone()),
    ]);
    let dataset = oracle.home.join("dataset.json");
    save(&dataset, &doc);
    golden(&mut oracle, std::slice::from_ref(&dataset));
    let data = e::ingest(std::slice::from_ref(&dataset), None, false).unwrap();
    assert_eq!(array(at(&data, "fast_checks")).len(), 4);
    assert_eq!(array(at(&data, "rejected_fast_checks")).len(), 4);
    save(&dataset, &data);
    check_ingest(&mut oracle, std::slice::from_ref(&dataset), None, true);
    doc.set(
        "fast_checks",
        Value::Array(vec![array(&fast)[0].clone(); 2]),
    );
    save(&dataset, &doc);
    check_ingest(&mut oracle, &[dataset], None, true);
    let output = oracle.home.join("normalized.json");
    for command in ["ingest", "validate"] {
        cli(
            &mut oracle,
            &[
                command,
                results.to_str().unwrap(),
                "--manifest",
                manifest.to_str().unwrap(),
            ],
            80,
        );
    }
    cli(
        &mut oracle,
        &[
            "ingest",
            results.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ],
        80,
    );
    oracle.finish(&[("load", 6), ("ingest", 12), ("main", 63), ("rank", 10)]);
}

// eci_tuning.py: def load(path)
fn parse(raw: &str) -> Value {
    let json::Parsed::Value(value) = json::loads(raw, json::LOADS) else {
        panic!("invalid fixture")
    };
    value
}

#[test]
// eci_tuning.py: def main(argv=None)
fn oracle_interpreter() {
    let mut oracle = Oracle::new();
    oracle.check("interpreter", vec![], Ok(s("cpython 3.13.18")));
    oracle.finish(&[("interpreter", 1)]);
}
