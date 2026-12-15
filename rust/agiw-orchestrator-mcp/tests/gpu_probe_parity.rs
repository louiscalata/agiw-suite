mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::gpu_probe as gpu;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::process::Outcome;
use fuzz_support::{soup, XorShift64Star};
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, subprocess, sys
sys.path.insert(0, sys.argv[1])
import gpu_probe as gpu

def run(kind, args):
    if kind == "limits":
        stats, key = args
        return [gpu._percent(stats, key), gpu._bytes(stats, key)]
    if kind == "parse":
        try:
            return gpu.parse(*args)
        except ValueError as exc:
            return {"raised": type(exc).__name__, "message": str(exc)}
    if kind == "ceiling":
        return gpu.working_set_ceiling()
    if kind == "snapshot":
        raw, status, output, padding = args
        env = {} if raw is None else {"AGIW_GPU_WORKING_SET_BYTES": raw}
        calls = []
        def runner(argv, *, capture_output, text, timeout, check):
            assert capture_output is True and text is True and check is False
            calls.append([argv, timeout])
            if status == "timeout":
                raise subprocess.TimeoutExpired(argv, timeout)
            if status == "missing":
                raise FileNotFoundError(argv[0])
            if status == "decode":
                raise UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte")
            return subprocess.CompletedProcess(argv, int(status), stdout=output + "é" * padding)
        return [gpu.working_set_ceiling(env), gpu.mac_gpu(runner, env), calls]
    raise AssertionError(kind)

for line in sys.stdin:
    print(json.dumps(run(*json.loads(line)), sort_keys=True, separators=(",",":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // gpu_probe.py: def parse(output: str) -> dict[str, Any]
    fn add(&mut self, kind: &str, args: Vec<Value>, answer: Value) {
        let case = Value::Array(vec![Value::string(kind), Value::Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // gpu_probe.py: def parse(output: str) -> dict[str, Any]
    fn compare(self) {
        let mut child = Command::new("python3")
            .args([
                "-I",
                "-B",
                "-c",
                ORACLE,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3 oracle");
        let mut stdin = child.stdin.take().expect("oracle stdin");
        let output = std::thread::scope(|scope| {
            let input = &self.input;
            scope.spawn(move || stdin.write_all(input.as_bytes()).expect("feed oracle"));
            child.wait_with_output().expect("oracle output")
        });
        assert!(output.status.success(), "oracle failed");
        let stdout = String::from_utf8(output.stdout).expect("UTF-8");
        assert_eq!(stdout.lines().count(), self.answers.len());
        for ((input, expected), actual) in self.input.lines().zip(stdout.lines()).zip(self.answers)
        {
            assert_eq!(actual, expected, "case {input}");
        }
    }

    // gpu_probe.py: def _percent(stats: dict[str, int], key: str) -> int | None
    fn limits(&mut self, value: i128, key: &str) {
        let stats = HashMap::from([("counter", value)]);
        self.add(
            "limits",
            vec![
                Value::object(vec![("counter", Value::integer(value))]),
                Value::string(key),
            ],
            Value::Array(vec![
                gpu::percent(&stats, key).map_or(Value::Null, Value::integer),
                gpu::bytes(&stats, key).map_or(Value::Null, Value::integer),
            ]),
        );
    }

    // gpu_probe.py: def parse(output: str) -> dict[str, Any]
    fn parse(&mut self, text: &str) {
        let answer = gpu::parse(text).unwrap_or_else(|message| {
            Value::object(vec![
                ("raised", Value::string("ValueError")),
                ("message", Value::string(message)),
            ])
        });
        self.add("parse", vec![Value::string(text)], answer);
    }

    // gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
    fn snapshot(&mut self, raw: Option<&str>, status: &str, text: &str, padding: usize) {
        let env = raw
            .map(|s| ("AGIW_GPU_WORKING_SET_BYTES".to_string(), s.to_string()))
            .into_iter()
            .collect();
        let mut calls = Vec::new();
        let (reading, source) = gpu::mac_gpu_with(
            |argv, timeout| {
                calls.push(Value::Array(vec![
                    Value::Array(argv.iter().cloned().map(Value::String).collect()),
                    Value::Float(timeout.as_secs_f64()),
                ]));
                match status {
                    "timeout" => Outcome::TimedOut,
                    "missing" => Outcome::NotStarted(ErrorKind::NotFound),
                    "decode" => Outcome::Undecodable,
                    "-9" => Outcome::Exited {
                        code: None,
                        stdout: text.to_string(),
                    },
                    code => Outcome::Exited {
                        code: Some(code.parse().expect("exit code")),
                        stdout: text.to_string() + &"é".repeat(padding),
                    },
                }
            },
            Some(&env),
        );
        self.add(
            "snapshot",
            vec![
                raw.map_or(Value::Null, Value::string),
                Value::string(status),
                Value::string(text),
                Value::integer(padding as i128),
            ],
            Value::Array(vec![
                ceiling(Some(&env)),
                Value::Array(vec![reading.unwrap_or(Value::Null), source]),
                Value::Array(calls),
            ]),
        );
    }
}

// gpu_probe.py: def working_set_ceiling(environ: Mapping[str, str] | None = None) -> tuple[int | None, str]
fn ceiling(env: Option<&HashMap<String, String>>) -> Value {
    let (number, source) = gpu::working_set_ceiling(env);
    Value::Array(vec![
        number.map_or(Value::Null, Value::integer),
        Value::string(source),
    ])
}

const IOREG: &str = r#""model" = "Apple M5 Pro"
"gpu-core-count" = 20
"PerformanceStatistics" = {"In use system memory (driver)"=0,"Alloc system memory"=40451211264,"Tiler Utilization %"=22,"Renderer Utilization %"=45,"Device Utilization %"=46,"In use system memory"=1758035968}"#;

#[test]
// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ: Mapping[str, str] | None = None) -> tuple[dict[str, Any] | None, dict[str, Any]]
fn gpu_boundaries_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for n in [
        i128::MIN,
        -1,
        0,
        1,
        99,
        100,
        101,
        (1 << 50) - 1,
        1 << 50,
        (1 << 50) + 1,
        i128::MAX,
    ] {
        cases.limits(n, "counter");
        cases.limits(n, "missing");
    }
    for text in [
        IOREG,
        "",
        "no stats",
        r#""PerformanceStatistics" = {"#,
        r#""PerformanceStatistics"={}"#,
        r#""PerformanceStatistics" = {} "PerformanceStatistics" = {"Device Utilization %"=1}"#,
        r#""PerformanceStatistics" = {"Device Utilization %"=10"Device Utilization %"=101,"Tiler Utilization %"=-1}"#,
        r#""PerformanceStatistics" = {"Device Utilization %"=000000000000000000017,"Renderer Utilization %"=９٩.2,"Tiler Utilization %"=²}"#,
        r#""PerformanceStatistics" = {"Alloc system memory"=1125899906842624,"In use system memory"=1125899906842625}"#,
        r#""PerformanceStatistics" = {"In use system memory"=99999999999999999999} "gpu-core-count" = 10249"#,
        r#""PerformanceStatistics" = {} "model" = "" "model" = "😀" "gpu-core-count" = 0 "gpu-core-count" = 12"#,
        r#""gpu-core-count" = -3 "gpu-core-count" = ٠２ "PerformanceStatistics" = {""Device Utilization %"=３}"#,
    ] {
        cases.parse(text);
        cases.snapshot(Some("51539607552"), "0", text, 0);
        cases.snapshot(None, "0", text, 0);
    }
    for len in [0, 1, 63, 64, 65] {
        let model = "😀".repeat(len);
        cases.parse(&format!(
            r#""model" = "{model}" "model" = "fallback" "PerformanceStatistics" = {{}} "#
        ));
    }
    cases.add("ceiling", vec![], ceiling(None));
    for raw in [
        None,
        Some("1073741824"),
        Some("1125899906842624"),
        Some("1073741823"),
        Some("1125899906842625"),
        Some(""),
        Some("0"),
        Some("051539607552"),
        Some(" 51539607552"),
        Some("51539607552\n"),
        Some("51539607552\0"),
        Some("５１５３９６０７５５２"),
        Some("1_073_741_824"),
        Some("+1073741824"),
        Some("10000000000000000"),
        Some("4e10"),
    ] {
        for status in ["0", "1", "-9", "timeout", "missing", "decode"] {
            cases.snapshot(raw, status, IOREG, 0);
        }
    }
    for size in [(1 << 20) - 1, 1 << 20, (1 << 20) + 1] {
        cases.snapshot(
            Some("51539607552"),
            "0",
            IOREG,
            size - IOREG.chars().count(),
        );
    }
    cases.compare();
}

// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn listing(rng: &mut XorShift64Star) -> String {
    let mut body = String::new();
    for _ in 0..rng.below(12) {
        let key = rng.choice(&[
            "Device Utilization %",
            "Renderer Utilization %",
            "Tiler Utilization %",
            "Alloc system memory",
            "In use system memory",
            "In use system memory (driver)",
            "",
        ]);
        let join = rng.choice(&["=", "=", "=", "= ", " = ", "=-", "=+", ""]);
        let value = match rng.below(5) {
            0 => soup(rng, 4),
            1 => rng.below(120).to_string(),
            2 => rng
                .choice(&[
                    "0",
                    "100",
                    "101",
                    "９３",
                    "٣0",
                    "99999999999999999999",
                    "000000000000000000012",
                ])
                .to_string(),
            3 => (rng.next_u64() >> 13).to_string(),
            _ => (0..rng.below(25))
                .map(|_| *rng.choice(&['9', '0', '𝟏', '٢', '３']))
                .collect(),
        };
        let separator = rng.choice(&[",", "", "\n", " ", "\"", "}"]);
        body.push_str(&format!(r#""{key}"{join}{value}{separator}"#));
    }
    let noise = soup(rng, 8);
    let model = soup(rng, 15);
    let cores = rng.choice(&["-5", "0", "12", "1024", "1025", "00001", "٢５", "²", "1.5"]);
    let info = format!(r#""model" = "{model}" "gpu-core-count" = {cores}"#);
    let stats = format!(r#""PerformanceStatistics" = {{{body}}}"#);
    match rng.below(6) {
        0 => format!("{noise}{info}{body}"),
        1 => format!("{stats}{noise}{info}{IOREG}"),
        2 => format!("{noise}{stats}{info}"),
        _ => format!("{info}{noise}{stats}"),
    }
}

#[test]
// gpu_probe.py: def parse(output: str) -> dict[str, Any]
fn fuzz_gpu_probe_matches_python() {
    python_version::require_python();
    let seed =
        std::env::var("AGIW_FUZZ_SEED").map_or(0x4750_5550_524f_4245, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(1000usize, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Cases::default();
    for _ in 0..count {
        let n = rng.below(150) as i128 - 10;
        cases.limits(n, "counter");
        cases.limits((1 << 50) + n - 60, "counter");
        let text = listing(&mut rng);
        cases.parse(&text);
        let raw = match rng.below(5) {
            0 => None,
            1 => Some(soup(&mut rng, 6)),
            2 => Some(format!("{}{}", rng.next_u64() >> 16, soup(&mut rng, 2))),
            _ => Some((rng.next_u64() >> 14).to_string()),
        };
        let status = rng.choice(&[
            "0", "0", "0", "0", "1", "-9", "timeout", "missing", "decode",
        ]);
        cases.snapshot(raw.as_deref(), status, &text, 0);
    }
    cases.compare();
}
