mod fixture_dir;
mod fuzz_support;
mod oracle_batch;
mod outside_checkout;
mod program_file;
mod python_version;

use agiw_orchestrator_mcp::json;
use fixture_dir::FixtureDir;
use fuzz_support::{soup, XorShift64Star};
use std::ffi::OsStr;
use std::fs::FileTimes;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

// agiw/orchestrator_mcp.py: def main(argv=None)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
fn scratch(name: &str) -> PathBuf {
    agiw_orchestrator_mcp::urandom::mkdtemp(&format!("agiw-stdio-{name}-")).expect("mkdtemp")
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn copy_input(root: &Path, path: &Path, input: &str) -> std::io::Result<()> {
    let name = path.strip_prefix(root).unwrap_or(path);
    let Some(leaf) = name.file_name().filter(|leaf| *leaf == name.as_os_str()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "AGIW_FUZZ_INPUT_COPY must name a new file directly inside the test directory",
        ));
    };
    std::fs::File::create_new(root.join(leaf))?.write_all(input.as_bytes())
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn fuzz_copy_refuses_escape_and_existing_files() {
    let base = scratch("copy");
    let root = base.join("private");
    std::fs::create_dir(&root).expect("private root");
    let outside = base.join("outside");
    std::fs::write(&outside, "unchanged").expect("fixture");
    std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
    std::os::unix::fs::symlink(&base, root.join("directory")).expect("symlink directory");
    std::fs::hard_link(&outside, root.join("hard")).expect("hard link");
    for refused in [
        outside.as_path(),
        Path::new("../outside"),
        &root.join("../outside"),
        Path::new("link"),
        Path::new("hard"),
        Path::new("directory/new"),
    ] {
        assert!(
            copy_input(&root, refused, "overwrite").is_err(),
            "{refused:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "unchanged");
    assert!(!base.join("new").exists());
    for path in [Path::new("stream"), &root.join("absolute")] {
        copy_input(&root, path, "stream").expect("new private copy");
        assert!(copy_input(&root, path, "overwrite").is_err());
        assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), "stream");
    }
    std::fs::remove_dir_all(base).expect("cleanup");
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn run(command: Command, root: &Path, input: &str) -> Vec<String> {
    run_with_temp(command, root, input, root)
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn run_with_temp(mut command: Command, root: &Path, input: &str, tmpdir: &Path) -> Vec<String> {
    if !command.get_args().any(|arg| arg == "--free-pool-call") {
        command.arg("--free-pool-call").arg(root.join("absent.py"));
    }
    command
        .args([
            "--stdio",
            "--no-auth",
            "--root",
            root.to_str().expect("UTF-8"),
            "--repo",
            "o/r",
        ])
        .arg("--gh")
        .arg(root.join("absent-gh"))
        .env_clear()
        .env("PATH", oracle_batch::python().parent().unwrap())
        .env("HOME", root)
        .env("TMPDIR", tmpdir);
    if tmpdir != root {
        command.env("TEMP", root);
    }
    oracle_batch::run(&mut command, input)
        .lines()
        .map(str::to_string)
        .collect()
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn python_server() -> Command {
    let mut command = Command::new(oracle_batch::python());
    let bootstrap = include_str!("orchestrator_main.pyfragment");
    command.args([
        "-I",
        "-B",
        "-c",
        bootstrap,
        repository_root().to_str().expect("UTF-8"),
    ]);
    command
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_server() -> Command {
    Command::new(env!("CARGO_BIN_EXE_agiw-orchestrator"))
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn scalar(rng: &mut XorShift64Star) -> String {
    let mut text = String::new();
    json::encode_basestring_ascii(&soup(rng, 3), &mut text);
    match rng.below(9) {
        0 => "null".to_string(),
        1 => "true".to_string(),
        2 => format!("{}", rng.below(1000)),
        3 => "1.5e300".to_string(),
        4 => "[]".to_string(),
        5 => "{\"a\":[1,2]}".to_string(),
        6 => "-0".to_string(),
        _ => text,
    }
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn arguments(rng: &mut XorShift64Star, tool: &str) -> String {
    let text = |rng: &mut XorShift64Star, pieces: usize| {
        let mut out = String::new();
        json::encode_basestring_ascii(&soup(rng, pieces), &mut out);
        out
    };
    let mut fields: Vec<String> = Vec::new();
    match tool {
        "status" => fields.push(format!(
            "\"include_github\":{}",
            ["false", "0", "[]", "\"\"", "null", "true"][rng.below(6)]
        )),
        "plan" => {
            fields.push(format!(
                "\"request\":{}",
                if rng.below(6) == 0 {
                    scalar(rng)
                } else {
                    text(rng, 30)
                }
            ));
            fields.push(format!(
                "\"project\":{}",
                ["\"nisi\"", "\"none\"", "\"agiw-suite\"", "[]", "null"][rng.below(5)]
            ));
            if rng.below(2) == 0 {
                fields.push(format!(
                    "\"model\":{}",
                    [
                        "\"terra\"",
                        "\"luna\"",
                        "\"mini\"",
                        "\"x\"",
                        "null",
                        "{}",
                        "[1]",
                        "3"
                    ][rng.below(8)]
                ));
            }
        }
        "queue_task" => {
            fields.push(format!(
                "\"title\":{}",
                ["\"\"", "null", "7", &format!("\"{}\"", "t".repeat(121))][rng.below(4)]
            ));
            fields.push(format!("\"brief\":{}", scalar(rng)));
            fields.push(format!(
                "\"project\":{}",
                ["\"nisi\"", "\"none\"", "[]", "{}", "\"other\""][rng.below(5)]
            ));
            if rng.below(2) == 0 {
                fields.push(format!("\"lane_hint\":{}", scalar(rng)));
            }
        }
        _ => {
            if rng.below(3) > 0 {
                fields.push(format!(
                    "\"id\":{}",
                    [
                        "null",
                        "\"20261214T115211Z-a-0a1b2c\"",
                        "\"../etc\"",
                        "5",
                        &text(rng, 4)
                    ][rng.below(5)]
                ));
            }
        }
    }
    if rng.below(10) == 0 {
        fields.push("\"extra\":1".to_string());
    }
    format!("{{{}}}", fields.join(","))
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn request(rng: &mut XorShift64Star) -> String {
    let id = scalar(rng);
    let tools = ["status", "plan", "queue_task", "task_result", "nope"];
    match rng.below(12) {
        0 => soup(rng, 6).replace(['\n', '\r'], " "),
        1 => format!("[{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}]"),
        2 => format!("{{\"jsonrpc\":\"1.0\",\"id\":{id},\"method\":\"ping\"}}"),
        3 => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":{}}}",
            [
                "\"ping\"",
                "\"tools/list\"",
                "\"other\"",
                "7",
                "\"notifications/x\""
            ][rng.below(5)]
        ),
        4 => format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"{}\"}}",
            ["ping", "notifications/initialized", "nope", "tools/list"][rng.below(4)]
        ),
        5 => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"initialize\",\"params\":{}}}",
            [
                "{\"protocolVersion\":\"2024-11-05\"}",
                "{\"protocolVersion\":\"1999\"}",
                "{}",
                "null",
                "{\"protocolVersion\":5}"
            ][rng.below(5)]
        ),
        6 => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{}}}",
            ["{}", "[]", "{\"name\":7}", "null"][rng.below(4)]
        ),
        _ => {
            let tool = tools[rng.below(tools.len())];
            let args = if rng.below(12) == 0 {
                "[]".to_string()
            } else {
                arguments(rng, tool)
            };
            let notify = rng.below(15) == 0;
            let id_field = if notify {
                String::new()
            } else {
                format!("\"id\":{id},")
            };
            format!("{{\"jsonrpc\":\"2.0\",{id_field}\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool}\",\"arguments\":{args}}}}}")
        }
    }
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_stdio_matches_python_stdio() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xA61F_0001, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(1500, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut lines: Vec<String> = (0..count).map(|_| request(&mut rng)).collect();
    lines.push(
        r#"{"jsonrpc":"2.0","id":{"\ud800":"\udfff","\ud801":"\ud83d\ude00"},"method":"ping"}"#
            .into(),
    );
    lines.extend([
        r#"{"jsonrpc":"2.0","id":11,"method":"ping\ud800"}"#.into(),
        r#"{"jsonrpc":"2.0","method":"notifications/\udcff"}"#.into(),
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"plan\udfff"}}"#.into(),
        r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"\ud800","arguments":[]}}"#.into(),
    ]);
    let input = lines.join("\n") + "\n";
    let _copy = std::env::var_os("AGIW_FUZZ_INPUT_COPY").map(|path| {
        let copy = FixtureDir::new("agiw-stdio-copy-");
        copy_input(&copy.0, Path::new(&path), &input)
            .expect("refused unsafe or unwritable AGIW_FUZZ_INPUT_COPY");
        copy
    });
    let python_root = scratch("python");
    let rust_root = scratch("rust");
    let python = run(python_server(), &python_root, &input);
    let rust = run(rust_server(), &rust_root, &input);
    let mut differences = Vec::new();
    for (index, (p, r)) in python.iter().zip(&rust).enumerate() {
        if p != r {
            differences.push(format!("#{index}\n  python {p}\n  rust   {r}"));
        }
    }
    assert_eq!(python.len(), rust.len(), "response counts differ");
    let errors = python
        .iter()
        .filter(|line| line.contains("\"isError\":true"))
        .count();
    let successes = python
        .iter()
        .filter(|line| line.contains("\"isError\":false"))
        .count();
    assert!(
        errors > 0 && successes > 0,
        "corpus must reach tool errors and tool successes"
    );
    assert!(
        differences.is_empty(),
        "{} of {} responses differ (seed {seed}):\n{}",
        differences.len(),
        python.len(),
        differences
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    std::fs::remove_dir_all(python_root).expect("cleanup");
    std::fs::remove_dir_all(rust_root).expect("cleanup");
}

const FAKE_FREE_POOL: &str = r#"import json, sys
prompt = open(sys.argv[1], encoding="utf-8").read()
if "--budget-only" in sys.argv:
    print(json.dumps({"precheck": "budget-only", "budget": {"utc_day": "2026-01-01", "developer_billed": 7, "ceiling": 100, "extra": 1}}))
    raise SystemExit(0)
mode = prompt.rsplit("MODE:", 1)[-1].split()[0] if "MODE:" in prompt else "ok"
brief = {"title": "t", "goal": "g", "steps": ["a"], "acceptance": [], "risks": [], "lane_hint": "human"}
answer = {"output_text": json.dumps(brief), "model": "gpt-5.6-terra", "response_id": "resp_1", "usage": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3}, "payer": "openai"}
if mode == "exit7":
    raise SystemExit(7)
if mode == "exit3":
    raise SystemExit(3)
if mode == "garbage":
    print("not json")
    raise SystemExit(0)
if mode == "badbrief":
    answer["output_text"] = json.dumps({"title": "t"})
if mode == "dupbrief":
    answer["output_text"] = '{"title":"t","title":"u"}'
if mode == "secret":
    answer["output_text"] = "token=abcdefghijklmnopq"
if mode == "noisy":
    print("starting")
if mode == "payer":
    answer["payer"] = "developer"
if mode == "stderr":
    sys.stderr.buffer.write(b"\xff")
    sys.stderr.flush()
if mode == "stdout":
    sys.stdout.buffer.write(b"\xff")
    sys.stdout.flush()
print(json.dumps(answer))
"#;

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn unwritable_tmpdir_stdio_status_then_ping() {
    python_version::require_python();
    let root = &FixtureDir::new("agiw-stdio-temp-").0;
    let blocked = root.join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let script = root.join("free_pool_call.py");
    std::fs::write(&script, FAKE_FREE_POOL).unwrap();
    let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status","arguments":{"include_github":false}}}
{"jsonrpc":"2.0","id":2,"method":"ping"}
"#;
    let replies = [python_server(), rust_server()].map(|mut server| {
        server.arg("--free-pool-call").arg(&script);
        run_with_temp(server, root, input, &blocked)
    });
    assert_eq!(replies[0], replies[1]);
    assert_eq!(replies[1].len(), 2);
    assert!(replies[1][0].contains(r#""developer_billed":7"#));
    assert!(replies[1][0].contains(r#""isError":false"#));
}

// agiw/orchestrator_mcp.py: def plan(self, arguments)
fn compare_prompt_failure(request: &str) {
    let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plan","arguments":{"request":"REQUEST","project":"nisi"}}}
"#.replace("REQUEST", request);
    let [python, rust] = [python_server(), rust_server()].map(|mut server| {
        let root = FixtureDir::new("agiw-prompt-");
        std::fs::create_dir_all(root.0.join("receipts/orchestrator-lane.jsonl")).unwrap();
        let script = root.0.join("stub.py");
        std::fs::write(&script, "raise SystemExit(1)").unwrap();
        server.arg("--free-pool-call").arg(script);
        let reply = run(server, &root.0, &input);
        let prompts: Vec<_> = std::fs::read_dir(&root.0)
            .unwrap()
            .map(|entry| entry.unwrap().path().join("prompt.txt"))
            .filter(|path| path.is_file())
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        (reply, prompts)
    });
    assert_eq!(python.1.len(), 1);
    assert_eq!(rust, python);
}

#[test]
// agiw/orchestrator_mcp.py: def plan(self, arguments)
fn prompt_after_receipt_failure() {
    compare_prompt_failure("test");
}

#[test]
// agiw/free_pool_lane.py: def _write_prompt(workdir, text)
fn prompt_after_encoding_failure() {
    compare_prompt_failure(r"test\ud800");
}

#[test]
// agiw/orchestrator_mcp.py: def plan(self, arguments)
fn rust_plan_and_status_match_python_with_fake_free_pool() {
    python_version::require_python();
    let modes = [
        "ok", "noisy", "badbrief", "dupbrief", "secret", "garbage", "exit3", "ok", "stderr",
        "stdout", "ok", "exit7", "ok", "stderr", "stdout", "ok",
    ];
    let mut lines = vec![r#"{"jsonrpc":"2.0","id":"\udfff","method":"tools/call","params":{"name":"plan","arguments":{"request":"\ud800","project":"nisi"}}}"#.to_string()];
    for (index, mode) in modes.iter().enumerate() {
        lines.push(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{index},\"method\":\"tools/call\",\"params\":{{\"name\":\"plan\",\"arguments\":{{\"request\":\"Fix it MODE:{mode}\",\"project\":\"nisi\",\"model\":\"luna\"}}}}}}"
        ));
    }
    lines.push("{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}".to_string());
    let input = lines.join("\n") + "\n";
    let tools = scratch("tools");
    let script = tools.join("free_pool_call.py");
    std::fs::write(&script, FAKE_FREE_POOL).expect("fake script");
    let mut answers = Vec::new();
    for (name, server) in [("python", python_server()), ("rust", rust_server())] {
        let root = scratch(&format!("plan-{name}"));
        let mut command = server;
        command.args(["--free-pool-call", script.to_str().expect("UTF-8")]);
        let mut output = run(command, &root, &input);
        assert!(output[0].contains("UNICODEENCODEERROR"));
        let status = output.pop().expect("status reply");
        let receipts = std::fs::read_to_string(root.join("receipts/orchestrator-lane.jsonl"))
            .expect("receipts");
        let codes: Vec<String> = receipts
            .lines()
            .map(|row| {
                row.split("\"code\":")
                    .nth(1)
                    .expect("code")
                    .split(',')
                    .next()
                    .expect("value")
                    .to_string()
            })
            .collect();
        let paused = root.join("receipts/PAUSED").exists();
        let pool_today = status
            .split("\"pool_today\":")
            .nth(1)
            .expect("pool_today")
            .split('}')
            .next()
            .expect("object")
            .to_string();
        answers.push((output, codes, paused, pool_today));
        std::fs::remove_dir_all(root).expect("cleanup");
    }
    std::fs::remove_dir_all(tools).expect("cleanup");
    let (python, rust) = (&answers[0], &answers[1]);
    assert!(
        python
            .0
            .iter()
            .any(|line| line.contains("\"brief\":{\"title\":\"t\"")),
        "{:?}",
        python.0
    );
    assert!(python.2, "exit 7 pauses planning");
    assert_eq!(
        python
            .1
            .iter()
            .filter(|code| code.as_str() == "\"UNICODEDECODEERROR\"")
            .count(),
        2,
        "{:?}",
        python.1
    );
    for (index, (p, r)) in python.0.iter().zip(&rust.0).enumerate() {
        assert_eq!(p, r, "reply {index}");
    }
    assert_eq!(python.1, rust.1, "receipt codes");
    assert_eq!(python.2, rust.2, "PAUSED marker");
    assert_eq!(python.3, rust.3, "pool_today");
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_stdio_splits_lines_on_newline_only_like_python() {
    python_version::require_python();
    let ping = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
    let input = format!("{ping}\r{ping}\r\n{ping}\r\r{ping}\n\r\n\r{ping}\r");
    let python_root = scratch("universal-python");
    let rust_root = scratch("universal-rust");
    let python = run(python_server(), &python_root, &input);
    let rust = run(rust_server(), &rust_root, &input);
    assert_eq!(python, rust);
    assert_eq!(python.len(), 4);
    std::fs::remove_dir_all(python_root).expect("cleanup");
    std::fs::remove_dir_all(rust_root).expect("cleanup");
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_status_token_totals_match_python_exact_integers() {
    python_version::require_python();
    let today = agiw_orchestrator_mcp::civil_time::now().day_text();
    let huge = "9".repeat(4300);
    let rows_sets: Vec<Vec<String>> = vec![
        vec![
            "1000000000000000000000000000000000000000".to_string(),
            "1e39".to_string(),
            "\"-170141183460469231731687303715884105728\"".to_string(),
            "\" 7_0 \"".to_string(),
            "true".to_string(),
            "2.9".to_string(),
            "-3.5".to_string(),
        ],
        vec![huge.clone(), huge],
        vec!["\"x\"".to_string()],
        vec!["[1]".to_string()],
    ];
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}\n";
    for (set, totals) in rows_sets.iter().enumerate() {
        let mut answers = Vec::new();
        for (name, server) in [("python", python_server()), ("rust", rust_server())] {
            let root = scratch(&format!("totals-{set}-{name}"));
            std::fs::create_dir_all(root.join("receipts")).expect("receipts");
            let rows: Vec<String> = totals
                .iter()
                .map(|total| {
                    format!("{{\"at\":\"{today}T00:00:00Z\",\"payer\":\"developer\",\"usage\":{{\"total_tokens\":{total}}}}}")
                })
                .collect();
            std::fs::write(
                root.join("receipts/orchestrator-lane.jsonl"),
                rows.join("\n") + "\n",
            )
            .expect("write receipts");
            let output = run(server, &root, request);
            answers.push(
                output
                    .join("\n")
                    .split("\"pool_today\"")
                    .next()
                    .expect("prefix")
                    .to_string(),
            );
            std::fs::remove_dir_all(root).expect("cleanup");
        }
        assert_eq!(answers[0], answers[1], "row set {set}");
        let expected = [
            "1829858816539530707977479067887294480454",
            "VALUEERROR",
            "VALUEERROR",
            "TYPEERROR",
        ][set];
        assert!(
            answers[0].contains(expected),
            "row set {set}: {}",
            answers[0]
        );
    }
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn rust_task_listing_orders_by_signed_mtime_like_python() {
    python_version::require_python();
    let files: [(&str, &str, i64, u32); 8] = [
        ("inbox", "before-epoch.json", -10, 0),
        ("inbox", "far-before.md", -2_000_000_000, 500_000_000),
        ("results", "epoch.json", 0, 0),
        ("results", "fraction.md", -1, 999_999_999),
        ("inbox", "tie-a.json", 1_700_000_000, 123_456_789),
        ("results", "tie-b.md", 1_700_000_000, 123_456_789),
        ("results", "before-epoch.md", 5, 0),
        ("inbox", "ignored.txt", -5, 0),
    ];
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"task_result\",\"arguments\":{}}}\n";
    let mut answers = Vec::new();
    for (name, server) in [("python", python_server()), ("rust", rust_server())] {
        let root = scratch(&format!("mtime-{name}"));
        for (directory, file, seconds, nanos) in files {
            std::fs::create_dir_all(root.join(directory)).expect("directory");
            let path = root.join(directory).join(file);
            std::fs::write(&path, "{}").expect("write");
            let offset = Duration::new(seconds.unsigned_abs(), 0);
            let whole = if seconds < 0 {
                UNIX_EPOCH - offset
            } else {
                UNIX_EPOCH + offset
            };
            let when = whole + Duration::new(0, nanos);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("open")
                .set_times(FileTimes::new().set_modified(when).set_accessed(when))
                .expect("set mtime");
        }
        answers.push(run(server, &root, request));
        std::fs::remove_dir_all(root).expect("cleanup");
    }
    assert_eq!(answers[0], answers[1]);
    assert!(answers[0][0].contains("before-epoch"), "{:?}", answers[0]);
}

#[test]
// agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any]
fn task_result_unsearchable_directories_match_python() {
    python_version::require_python();
    let root = FixtureDir::new("agiw-task-permissions-");
    let id = "20261214T115211Z-task-0a1b2c";
    let requests = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"task_result","arguments":{{"id":"{id}"}}}}}}
{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"task_result","arguments":{{}}}}}}
"#
    );
    let inbox = root.0.join("inbox");
    let results = root.0.join("results");
    std::fs::create_dir(&inbox).unwrap();
    std::fs::create_dir(&results).unwrap();
    std::fs::write(inbox.join(format!("{id}.json")), "{}").unwrap();
    let done = results.join(format!("{id}.json"));
    std::fs::write(&done, "done").unwrap();
    for directory in [&results, &inbox] {
        if directory == &inbox {
            std::fs::remove_file(&done).unwrap();
        }
        for mode in [0o000, 0o600, 0o400] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).unwrap();
            let expected = run(python_server(), &root.0, &requests);
            let actual = run(rust_server(), &root.0, &requests);
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(actual, expected, "{directory:?} mode {mode:o}");
        }
    }
}

#[test]
// agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any]
fn task_listing_path_errors_match_python() {
    python_version::require_python();
    let root = FixtureDir::new("agiw-task-paths-");
    let inbox = root.0.join("inbox");
    let results = root.0.join("results");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"task_result\",\"arguments\":{}}}\n";
    let check = || {
        assert_eq!(
            run(rust_server(), &root.0, request),
            run(python_server(), &root.0, request)
        );
    };
    std::fs::create_dir(&inbox).unwrap();
    std::fs::write(inbox.join("task.json"), "{}").unwrap();
    check();
    std::fs::write(&results, "").unwrap();
    check();
    std::fs::remove_file(&results).unwrap();
    std::os::unix::fs::symlink("results", &results).unwrap();
    check();
    std::fs::remove_file(&results).unwrap();
    std::fs::create_dir(&results).unwrap();
    std::fs::write(results.join("target"), "done").unwrap();
    std::os::unix::fs::symlink("target", results.join("task.json")).unwrap();
    check();
    std::fs::write(inbox.join(format!("{}.md", "a".repeat(252))), "").unwrap();
    check();
}

#[test]
// agiw/orchestrator_mcp.py: def task_result(self, arguments: dict[str, Any]) -> dict[str, Any]
fn task_result_survives_result_removal_like_python() {
    use std::sync::mpsc::{self, TryRecvError};

    const REQUESTS: usize = 2000;
    python_version::require_python();
    let root = FixtureDir::new("agiw-result-removal-");
    let id = "20261219T000000Z-t-abcdef";
    let request = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"task_result","arguments":{{"id":"{id}"}}}}}}
"#
    );
    let ping = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
    let results = root.0.join("results");
    std::fs::create_dir(&results).unwrap();
    let file = results.join(format!("{id}.json"));
    std::fs::write(&file, "").unwrap();
    let mut oracle = Command::new(oracle_batch::python());
    let bootstrap = include_str!("task_result_removal.pyfragment");
    oracle
        .args(["-I", "-B", "-c", bootstrap])
        .arg(repository_root());
    let expected = run(oracle, &root.0, &(request.repeat(3) + ping));
    assert!(expected[0].contains("\"status\":\"done\""));
    assert!(expected[1].contains("RESULT_UNREADABLE"));
    assert!(expected[2].contains("\"status\":\"unknown\""));
    let input = request.repeat(REQUESTS) + ping;
    let replies = std::thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            while let Err(TryRecvError::Empty) = stopped.try_recv() {
                std::fs::write(&file, "").unwrap();
                std::fs::remove_file(&file).unwrap();
            }
        });
        let replies = run(rust_server(), &root.0, &input);
        drop(stop);
        replies
    });
    assert_eq!(replies.len(), REQUESTS + 1);
    assert_eq!(replies.last(), expected.last());
    for reply in &replies[..REQUESTS] {
        assert!(expected[..3].contains(reply), "{reply}");
    }
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn outside_checkout_matches_python() {
    check_lazy_commands(outside_checkout::Location::Detached);
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn original_binary_lazy_commands_match_python() {
    check_lazy_commands(outside_checkout::Location::Original);
}

// agiw/orchestrator_mcp.py: def main(argv=None)
fn check_lazy_commands(location: outside_checkout::Location) {
    outside_checkout::compare(
        location,
        env!("CARGO_BIN_EXE_agiw-orchestrator"),
        python_server,
        &[
            &["--help"],
            &["--port", "invalid"],
            &["--no-auth"],
            &["--stdio", "--no-auth", "--free-pool-call", "absent.py"],
            &["--stdio", "--fleet-config", "unused.json", "--free-pool-call", "absent.py"],
        ],
        br#"{"jsonrpc":"2.0","id":1,"method":"ping"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{"include_github":false}}}
"#,
    );
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn unresolved_user_paths_match_python() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-expanduser-").0;
    let input = home.join("input");
    std::fs::write(
        &input,
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
    )
    .unwrap();
    let missing = "~nosuchuser_zz/x";
    let cases: &[(&[&str], i32)] = &[
        (&["--stdio", "--no-auth", "--root", missing], 1),
        (&["--token-file", missing], 1),
        (&["--stdio", "--token-file", missing], 1),
        (&["--stdio", "--root", "./~nosuchuser_zz/x"], 1),
        (&["--root", missing, "--token-file", "absent"], 2),
        (&["--stdio", "--root", "~/x", "--token-file", "absent"], 0),
    ];
    for &(args, expected) in cases {
        let [python, rust] = [python_server(), rust_server()].map(|mut server| {
            let output = server
                .args(args)
                .env_clear()
                .env("HOME", home)
                .current_dir(home)
                .stdin(std::fs::File::open(&input).unwrap())
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            (
                output.status.code(),
                output.stdout,
                stderr.lines().last().map(str::to_owned),
            )
        });
        assert_eq!(python.0, Some(expected), "{args:?}");
        assert_eq!(python.1.is_empty(), expected != 0, "{args:?}");
        assert_eq!(python, rust, "{args:?}");
    }
}

#[test]
// agiw/orchestrator_mcp.py: def main(argv=None)
fn byte_home_and_argv_match_python() {
    python_version::require_python();
    let root = scratch("bytes");
    let path = root.join(OsStr::from_bytes(b"missing-\xff"));
    for i in 0..3 {
        let mut replies = Vec::new();
        for mut server in [python_server(), rust_server()] {
            server
                .env_clear()
                .env("HOME", if i == 0 { &path } else { &root })
                .env("TMPDIR", &root)
                .env("PATH", &root)
                .arg("--free-pool-call")
                .arg(root.join("absent.py"));
            if i != 0 {
                server.arg("--fleet-config").arg(&path);
            }
            if i == 2 {
                server.args(["--stdio", "--no-auth", "--root"]).arg(&path);
            } else {
                server.arg("--help");
            }
            let input = if i == 2 {
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}\n"
            } else {
                ""
            };
            replies.push(oracle_batch::run(&mut server, input));
        }
        assert_eq!(replies[0], replies[1]);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
// agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
fn deleted_cwd_relative_caller() {
    python_version::require_python();
    let root = FixtureDir::new("agiw-stdio-cwd-");
    let gone = root.0.join("gone");
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let status = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{"include_github":false}}}"#;
    let plan = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"plan","arguments":{"request":"test","project":"nisi"}}}"#;
    let replies = [python_server(), rust_server()].map(|mut server| {
        std::fs::create_dir(&gone).unwrap();
        let mut child = oracle_batch::child::Process::spawn(
            server
                .env_clear()
                .current_dir(&gone)
                .args(["--stdio", "--no-auth", "--free-pool-call", "relative.py"])
                .arg("--root")
                .arg(&root.0),
        );
        let mut input = child.child.0.stdin.take().unwrap();
        let mut lines = BufReader::new(child.child.0.stdout.take().unwrap()).lines();
        writeln!(input, "{ping}").unwrap();
        let pong = lines.next().unwrap().unwrap();
        std::fs::remove_dir(&gone).unwrap();
        writeln!(input, "{status}\n{plan}\n{ping}").unwrap();
        drop(input);
        let result = lines.collect::<std::io::Result<Vec<_>>>().unwrap();
        child.check();
        assert_eq!(result.len(), 3);
        assert_eq!(result[2], pong);
        result
    });
    assert!(replies[0][0].contains("FILENOTFOUNDERROR"));
    assert!(replies[0][1].contains("FILENOTFOUNDERROR"));
    assert_eq!(replies[0], replies[1]);
}

#[test]
// agiw/free_pool_lane.py: def resolve_free_pool_call(configured=None, env=None)
fn supplied_missing_byte_path_does_not_fall_back() {
    python_version::require_python();
    let root = scratch("pool-override");
    let script = root.join("free_pool_call.py");
    std::fs::write(&script, include_str!("stdio_pool_environment.pyfragment")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut replies = Vec::new();
    for mut server in [python_server(), rust_server()] {
        server
            .env_clear()
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .env("PATH", &root)
            .env(
                "AGIW_FREE_POOL_CALL",
                root.join(OsStr::from_bytes(b"missing-\xff")),
            )
            .args(["--stdio", "--no-auth", "--root"])
            .arg(&root);
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{\"include_github\":false}}}\n";
        replies.push(oracle_batch::run(&mut server, input));
    }
    assert!(replies[0].contains("FREE_POOL_UNAVAILABLE"));
    assert_eq!(replies[0], replies[1]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
// agiw/free_pool_lane.py: def _child_env(workdir=None, env_file=None, environ=None)
fn plan_child_environment_matches_python() {
    python_version::require_python();
    let tools = scratch("pool-env");
    for i in 0..3 {
        let script = tools.join("caller.py");
        std::fs::write(&script, include_str!("stdio_pool_environment.pyfragment")).unwrap();
        let script = if i == 2 {
            tools.join(OsStr::from_bytes(b"dir-\xfe/../caller.py"))
        } else {
            script
        };
        let mut replies = Vec::new();
        for mut server in [python_server(), rust_server()] {
            let root = scratch("pool-plan");
            server
                .env_clear()
                .env("HOME", &root)
                .env("TMPDIR", &root)
                .env("PATH", oracle_batch::python().parent().unwrap())
                .env("OPENAI_API_KEY", "paid-sentinel")
                .env("OPENAI_FREE_POOL_API_KEY", "fixture-only")
                .env("CODEX_API_FREE_POOL_ENV", root.join("fixture"))
                .env("AGIW_FREE_POOL_CALL", &script)
                .args(["--stdio", "--no-auth", "--root"])
                .arg(&root);
            if i == 1 {
                server.env("X", OsStr::from_bytes(b"\xff"));
            }
            let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"plan\",\"arguments\":{\"project\":\"nisi\",\"request\":\"fixture\"}}}\n";
            replies.push(oracle_batch::run(&mut server, input));
            std::fs::remove_dir_all(root).unwrap();
        }
        assert!(replies[0].contains("brief"));
        assert_eq!(replies[0], replies[1]);
    }
    std::fs::remove_dir_all(tools).unwrap();
}

#[test]
// agiw/orchestrator_mcp.py: def queue_task(self, arguments)
fn queue_stat_error() {
    let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_task","arguments":{"title":"T","project":"none","brief":"b"}}}
"#;
    let [python, rust] = [python_server(), rust_server()].map(|server| {
        let root = FixtureDir::new("agiw-inbox-");
        let inbox = root.0.join("inbox");
        std::fs::create_dir(&inbox).unwrap();
        std::os::unix::fs::symlink("z".repeat(300), inbox.join("x")).unwrap();
        (
            run(server, &root.0, input),
            std::fs::read_dir(inbox).unwrap().count(),
        )
    });
    assert!(python.0[0].contains("INBOX_FULL"));
    assert_eq!(rust, python);
}

#[test]
// agiw/orchestrator_mcp.py: def queue_task(self, arguments)
fn queue_task_brief_depth_matches_python() {
    python_version::require_python();
    for (depth, leaf) in [
        (990, ""),
        (991, ""),
        (1100, ""),
        (3000, ""),
        (989, r#"{"x":[]}"#),
        (989, "[0,[]]"),
        (990, "1.5"),
    ] {
        let value = "[".repeat(depth) + leaf + &"]".repeat(depth);
        let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_task","arguments":{"title":"T","project":"none","brief":{"k":VALUE}}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_result","arguments":{}}}
"#.replace("VALUE", &value);
        let root = FixtureDir::new("agiw-brief-depth-");
        let [python, rust] = [python_server(), rust_server()].map(|server| {
            let lines = run(server, &root.0, &input);
            assert_eq!(lines.len(), 2);
            let mut files = std::fs::read_dir(root.0.join("inbox")).unwrap();
            if lines[0].contains("RECURSIONERROR") {
                assert!(files.next().is_none(), "partial record at depth {depth}");
                return (lines.join("\n"), String::new());
            }
            let path = files.next().unwrap().unwrap().path();
            assert!(files.next().is_none());
            assert_eq!(path.extension().unwrap(), "json");
            let id = path.file_stem().unwrap().to_str().unwrap();
            let record = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let created = record
                .split_once(r#""created_at":""#)
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap();
            (
                lines.join("\n").replace(id, "<id>"),
                record.replace(id, "<id>").replace(created, "<time>"),
            )
        });
        assert_eq!(rust.0, python.0, "reply at depth {depth} with {leaf}");
        assert_eq!(rust.1, python.1, "inbox at depth {depth} with {leaf}");
    }
}

#[test]
// agiw/orchestrator_mcp.py: def queue_task(self, arguments)
fn queue_and_plan_with_byte_root() {
    use agiw_orchestrator_mcp::{orchestrator::is_task_id, python_str::fsdecode};
    python_version::require_python();
    let root = scratch("byte-root");
    let script = root.join("free_pool_call.py");
    std::fs::write(&script, FAKE_FREE_POOL).unwrap();
    let blocked = root.join("blocked");
    std::fs::write(&blocked, []).unwrap();
    for parent in [&blocked, &root] {
        let directory = parent.join(OsStr::from_bytes(b"state-\xff"));
        let mut replies = Vec::new();
        for mut server in [python_server(), rust_server()] {
            server
                .env_clear()
                .env("HOME", &root)
                .env("TMPDIR", &root)
                .env("PATH", oracle_batch::python().parent().unwrap())
                .arg("--free-pool-call")
                .arg(&script)
                .args(["--stdio", "--no-auth", "--root"])
                .arg(&directory);
            let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_task","arguments":{"title":"test","brief":"body","project":"none"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plan","arguments":{"request":"MODE:payer","project":"nisi"}}}
"#;
            let mut output = oracle_batch::run(&mut server, input);
            let json::Parsed::Value(reply) =
                json::loads(output.lines().next().unwrap(), json::LOADS)
            else {
                panic!("queue reply");
            };
            let item = reply
                .get("result")
                .unwrap()
                .get("structuredContent")
                .unwrap();
            if let Some(id) = item.get("id").and_then(json::Value::as_str) {
                assert!(is_task_id(id));
                let path = directory.join("inbox").join(format!("{id}.json"));
                assert_eq!(
                    item.get("path"),
                    Some(&json::Value::string(fsdecode(path.as_os_str())))
                );
                assert!(path.is_file());
                output = output.replace(id, "generated-id");
            }
            if directory.exists() {
                std::fs::remove_dir_all(&directory).unwrap();
            }
            replies.push(output);
        }
        assert_eq!(replies[0], replies[1]);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
// agiw/orchestrator_mcp.py: def _github(self)
fn unstartable_gh_returns_codes() {
    python_version::require_python();
    let long = "d".repeat(300);
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n"
    )
    .to_string();
    for (target, code) in [
        ("absent-gh", "OSERROR"),
        ("file/gh", "NOTADIRECTORYERROR"),
        (long.as_str(), "OSERROR"),
    ] {
        let answers =
            [("gh-python", python_server()), ("gh-rust", rust_server())].map(|(name, server)| {
                let root = scratch(name);
                std::fs::write(root.join("file"), "x").expect("file");
                std::os::unix::fs::symlink(target, root.join("absent-gh")).expect("link gh");
                let lines = run(server, &root, &input);
                assert_eq!(lines.len(), 2, "{lines:?}");
                let github = lines[0]
                    .rsplit_once("\"github\":")
                    .expect("github")
                    .1
                    .split_once("}}")
                    .expect("end")
                    .0
                    .to_string();
                std::fs::remove_dir_all(&root).expect("cleanup");
                (github, lines[1].clone())
            });
        assert!(answers[0].0.contains(&format!("\"{code}\"")), "{answers:?}");
        assert_eq!(answers[0], answers[1], "{code}");
    }
}

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn run_with_locale(
    mut command: Command,
    root: &Path,
    input: &[u8],
    extra: Option<(&str, &str)>,
) -> (Option<i32>, Vec<u8>) {
    if !command.get_args().any(|arg| arg == "--free-pool-call") {
        command.arg("--free-pool-call").arg(root.join("absent.py"));
    }
    command
        .args([
            "--stdio",
            "--no-auth",
            "--root",
            root.to_str().expect("UTF-8"),
            "--repo",
            "o/r",
        ])
        .arg("--gh")
        .arg(root.join("absent-gh"))
        .env_clear()
        .env("PATH", oracle_batch::python().parent().unwrap())
        .env("HOME", root)
        .env("TMPDIR", root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some((key, value)) = extra {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(input);
    }
    let output = child.wait_with_output().expect("wait");
    (output.status.code(), output.stdout)
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn fatal_stdio_lines_preserve_earlier_replies_and_exit_one() {
    python_version::require_python();
    let home = &FixtureDir::new("agiw-fatal-stdio-").0;
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let lines = [
        "[".repeat(200_000) + &"]".repeat(200_000),
        r#"{"a":"#.repeat(200_000) + "1" + &"}".repeat(200_000),
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":[]}}"#.into(),
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":{}}}"#.into(),
        r#"{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":[]}}"#.into(),
    ];
    let mut codes = Vec::new();
    for line in lines {
        let input = format!("{ping}\nnull\n{line}\n{ping}\n");
        let [python, rust] = [python_server(), rust_server()]
            .map(|server| run_with_locale(server, home, input.as_bytes(), None));
        assert_eq!(python.0, Some(1));
        assert_eq!(python.1.iter().filter(|&&b| b == b'\n').count(), 2);
        assert_eq!(python.1, rust.1);
        codes.push(rust.0);
    }
    assert_eq!(codes, [Some(1); 5]);
}

#[test]
// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn undecodable_stdin_bytes_match_python() {
    python_version::require_python();
    let mut input = Vec::new();
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":""#);
    input.push(0xff);
    input.extend_from_slice(br#"","method":"ping"}"#);
    input.push(b'\n');
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":""#);
    input.extend_from_slice(&[0xe2, 0x82]);
    input.extend_from_slice(br#"","method":"ping"}"#);
    input.push(b'\n');
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
    input.push(b'\n');
    let cases: [Option<(&str, &str)>; 5] = [
        None,
        Some(("LC_ALL", "C")),
        Some(("LC_ALL", "POSIX")),
        Some(("LC_CTYPE", "UTF-8")),
        Some(("LANG", "C.UTF-8")),
    ];
    for extra in cases {
        let python_root = scratch("undec-py");
        let rust_root = scratch("undec-rs");
        let python = run_with_locale(python_server(), &python_root, &input, extra);
        let rust = run_with_locale(rust_server(), &rust_root, &input, extra);
        assert_eq!(python, rust);
        assert_eq!(python.0, Some(0));
        assert_eq!(
            python
                .1
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
                .count(),
            3
        );
        std::fs::remove_dir_all(python_root).expect("cleanup");
        std::fs::remove_dir_all(rust_root).expect("cleanup");
    }
    let strict: [Option<(&str, &str)>; 2] = [
        Some(("LANG", "en_US.UTF-8")),
        Some(("LC_ALL", "en_US.UTF-8")),
    ];
    for extra in strict {
        let python_root = scratch("strict-py");
        let rust_root = scratch("strict-rs");
        let python = run_with_locale(python_server(), &python_root, &input, extra);
        let rust = run_with_locale(rust_server(), &rust_root, &input, extra);
        assert_eq!(python.0, Some(1));
        assert_eq!(rust.0, python.0);
        assert_eq!(python.1, rust.1);
        std::fs::remove_dir_all(python_root).expect("cleanup");
        std::fs::remove_dir_all(rust_root).expect("cleanup");
    }
}
