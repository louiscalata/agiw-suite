mod fixture_dir;
pub mod suite_oracle;

use agiw_orchestrator_mcp::free_pool_lane_live::{check_content, FreePoolLane};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::process::{self, Outcome};
use agiw_orchestrator_mcp::python_str::fsdecode;
use fixture_dir::FixtureDir;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io, soup};

const SOURCE: &str = include_str!("free_pool_lane_program.pyfragment");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const PROGRAM: &str = env!("CARGO_BIN_EXE_free-pool-lane");

// free_pool_lane.py: def main(argv=None)
fn read_json(path: &Path) -> Value {
    match json::loads(&fs::read_to_string(path).unwrap(), json::LOADS) {
        Parsed::Value(v) => v,
        _ => panic!("invalid fixture result"),
    }
}

// free_pool_lane.py: def main(argv=None)
fn compare(cases: Vec<Value>) {
    let temp = FixtureDir::new("pool-lane-");
    let home = temp.0.canonicalize().unwrap();
    let python = oracle_io::python();
    symlink(&python, home.join("python3")).unwrap();
    let env: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), home.clone().into()),
        ("TMPDIR".into(), home.clone().into()),
        ("PATH".into(), home.clone().into()),
        ("COLUMNS".into(), "80".into()),
        ("UNRELATED".into(), "omit".into()),
        ("CODEX_API_FREE_POOL_ENV".into(), "fallback".into()),
        ("AGIW_FREE_POOL_CALL".into(), "answer.PY".into()),
    ];
    fs::write(home.join("query"), "Review this.\r\n").unwrap();
    fs::write(home.join("part"), "fixture 🦀\ré").unwrap();
    fs::write(home.join("blank"), "\u{1c} \t").unwrap();
    fs::write(home.join("logs"), "WARNING text\n".repeat(5)).unwrap();
    fs::write(home.join("bad"), [0xff]).unwrap();
    fs::write(
        home.join("cr"),
        [vec![b'a'; 400_000], vec![b'\r', 0xff]].concat(),
    )
    .unwrap();
    fs::write(home.join("large"), "é".repeat(400_001)).unwrap();
    fs::write(home.join("full"), "🦀".repeat(400_000)).unwrap();
    fs::write(home.join("target.log"), "").unwrap();
    fs::create_dir(home.join("folder")).unwrap();
    symlink("target.log", home.join("alias")).unwrap();
    symlink("part", home.join("safe")).unwrap();
    symlink("loop", home.join("loop")).unwrap();
    let batch = Value::Array(cases);
    fs::write(home.join("cases"), json::dumps(&batch, json::DUMPS_COMPACT)).unwrap();
    let mut oracle = oracle_io::child::Process::spawn(
        Command::new(python)
            .args(["-I", "-B", "-c", SOURCE, ROOT])
            .env_clear()
            .envs(env.clone())
            .current_dir(&home),
    );
    let start = Instant::now();
    while oracle.child.0.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(90), "oracle timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
    oracle.check();
    if matches!(&batch, Value::Array(rows) if rows.iter().any(|row| row.get("mode").and_then(Value::as_str)==Some("shadow")))
    {
        use std::os::unix::fs::PermissionsExt;
        let shadow = home.join("python3");
        fs::remove_file(&shadow).unwrap();
        fs::write(&shadow, "#!/bin/sh\nexit 10\n").unwrap();
        fs::set_permissions(&shadow, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let expected = read_json(&home.join("expected"));
    let (Value::Array(cases), Value::Array(answers)) = (&batch, &expected) else {
        panic!("invalid fixture batch");
    };
    assert_eq!(cases.len(), answers.len());
    for (i, (case, expected)) in cases.iter().zip(answers).enumerate() {
        let mode = case.get("mode").and_then(Value::as_str).unwrap_or("good");
        fs::write(home.join("scenario"), mode).unwrap();
        let result = if let Some(Value::Array(args)) = case.get("args") {
            let mut argv = vec![OsString::from(PROGRAM)];
            argv.extend(args.iter().map(|v| OsString::from(v.as_str().unwrap())));
            let Outcome::Exited {
                code: Some(code),
                stdout,
                stderr,
            } = process::run_os(&argv, Some(&home), &env, Duration::from_secs(20))
            else {
                panic!("lane process failed at case {i}")
            };
            if code == 1 {
                assert!(stdout.is_empty());
                Value::Array(vec![Value::integer(1), Value::string(stderr)])
            } else {
                assert!(stderr.is_empty(), "unexpected stderr at case {i}");
                Value::Array(vec![Value::integer(code.into()), Value::string(stdout)])
            }
        } else if let Some(request) = case.get("content") {
            Value::string(check_content(request).map_or_else(|e| e.0, |()| "OK"))
        } else {
            let runner = FreePoolLane::new(
                case.get("timeout").unwrap().clone(),
                None,
                Some(fsdecode(home.join("answer.PY").as_os_str())),
                Some(&env),
            );
            runner.run(case.get("request").unwrap(), case.get("prompt").unwrap())
        };
        let called = home.join("called");
        let trace = if called.exists() {
            let value = read_json(&called);
            fs::remove_file(called).unwrap();
            value
        } else {
            Value::Null
        };
        assert!(
            &Value::Array(vec![result, trace]) == expected,
            "parity case {i} ({mode})"
        );
        assert!(!fs::read_dir(&home).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"agiw-pool-")));
    }
}

// free_pool_lane.py: def main(argv=None)
fn cli(mode: &str, extra: &[&str]) -> Value {
    let args = [
        "--project",
        "nisi",
        "--tier",
        "mini",
        "--source",
        "spec",
        "--prompt-file",
        "query",
    ];
    Value::object(vec![
        ("mode", Value::string(mode)),
        (
            "args",
            Value::Array(
                args.iter()
                    .chain(extra)
                    .map(|s| Value::string(*s))
                    .collect(),
            ),
        ),
    ])
}

#[test]
// free_pool_lane.py: def main(argv=None)
fn cli_routes_files_and_receipts() {
    let mut cases = vec![
        Value::object(vec![("args", Value::Array(vec![]))]),
        cli("deep-array", &[]),
        cli("good", &["--help"]),
        cli("good", &["--unknown"]),
        cli("good", &["--source", "notion"]),
        cli("good", &["--kind", "bad"]),
        cli("good", &["--lane", "BAD", "--tier", "other"]),
        cli("good", &["--lane", "bad:tag", "--prompt-file", "missing"]),
        cli(
            "good",
            &["--project", "other", "--tier", "bad", "--part", "missing"],
        ),
        cli("good", &["--dry-run", "--free-pool-call", "missing"]),
        cli("good", &["--free-pool-call", "missing"]),
        cli("good", &["--free-pool-call", "query"]),
        cli("good", &["--free-pool-call", "no-shebang"]),
        cli("good", &["--free-pool-call", "direct", "--tier", "hard"]),
        cli(
            "good",
            &[
                "--free-pool-call=",
                "--lane",
                "custom.1",
                "--tier",
                "general",
            ],
        ),
        cli(
            "good",
            &[
                "--tier",
                "hard",
                "--kind",
                "review",
                "--part",
                "safe",
                "--part",
                "part",
                "--env-file",
                "explicit",
            ],
        ),
        cli("good", &["--part", "full", "--part", "missing"]),
        cli("good", &["--prompt-file", "full", "--dry-run"]),
        cli("good", &["--prompt-file", "blank", "--part", "part"]),
        cli(
            "good",
            &["--prompt-file", "blank", "--part", "logs", "--dry-run"],
        ),
        cli("good", &["--part", "logs"]),
        cli("good", &["--prompt-file", "logs", "--part", "missing"]),
        cli("good", &["--part", "alias"]),
    ];
    for name in [
        "missing",
        "folder",
        "loop",
        "large",
        "bad",
        ".env.example",
        "alias",
        "file.LOG. ",
        "a\tb",
        "blank",
        "logs",
    ] {
        cases.push(cli("good", &["--prompt-file", name, "--dry-run"]));
    }
    compare(cases);
}

#[test]
// free_pool_lane.py: def _invoke(self, script, body, request, model)
fn caller_responses_and_exits() {
    let mut cases = Vec::new();
    for mode in [
        "good",
        "deep-hook",
        "alternate",
        "first",
        "last",
        "replace",
        "malformed",
        "blank",
        "array",
        "duplicate",
        "nested",
        "constant",
        "bad-id",
        "usage",
        "detail",
        "surrogate",
        "secret",
        "echo",
        "part",
        "payer",
        "absent",
        "invalid-payer",
    ] {
        cases.push(cli(
            mode,
            &["--part", "part", "--free-pool-call", "answer.PY"],
        ));
    }
    for code in [1, 2, 4, 5, 6, 7, 8, 9, 10, 11] {
        cases.push(cli(&format!("exit{code}"), &[]));
    }
    compare(cases);
}

// free_pool_lane.py: def _checked_input(request, extra_parts=())
fn request(name: &str, text: Value) -> Value {
    let part = Value::object(vec![("name", Value::string(name)), ("text", text)]);
    Value::object(vec![
        ("project", Value::string("agiw-suite")),
        ("source", Value::string("code")),
        ("tier", Value::string("general")),
        ("parts", Value::Array(vec![part])),
    ])
}

// free_pool_lane.py: def run(self, request, prompt)
fn run_case(request: Value, prompt: Value, timeout: Value) -> Value {
    Value::object(vec![
        ("request", request),
        ("prompt", prompt),
        ("timeout", timeout),
    ])
}

#[test]
// free_pool_lane.py: def run(self, request, prompt)
fn refusals_and_timeout() {
    let base = request("file", Value::string("fixture"));
    let prompt = Value::string("review");
    let mut slow = run_case(base.clone(), prompt.clone(), Value::Float(0.25));
    slow.set("mode", Value::string("timeout"));
    let mut cases = vec![
        slow,
        run_case(base.clone(), prompt.clone(), Value::Float(2.0)),
    ];
    for timeout in [
        Value::Bool(true),
        Value::Null,
        Value::integer(0),
        Value::integer(-1),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::string("1"),
    ] {
        cases.push(run_case(base.clone(), prompt.clone(), timeout));
    }
    for (field, value) in [
        ("project", Value::Bool(false)),
        ("source", Value::string("linear")),
        ("source", Value::string("notion")),
        ("source", Value::string("granola")),
        ("source", Value::Null),
        ("tier", Value::string("other")),
        ("kind", Value::integer(1)),
        ("lane", Value::string("x".repeat(65))),
        ("lane", Value::string("_tag")),
        ("parts", Value::Null),
        ("parts", Value::Array(vec![Value::Null])),
        ("unexpected", Value::Null),
    ] {
        let mut req = base.clone();
        req.set(field, value);
        cases.push(run_case(req, prompt.clone(), Value::integer(0)));
    }
    for invalid in [
        Value::Null,
        Value::string(" \n"),
        Value::string("DEBUG x\n".repeat(5)),
        Value::string("x".repeat(400_000)),
        Value::string(["xap", "p-"].concat()),
    ] {
        cases.push(run_case(base.clone(), invalid, Value::integer(0)));
    }
    compare(cases);
}

#[test]
// free_pool_lane.py: def check_content(request)
fn content_filters_and_seeded_requests() {
    let content = |req| Value::object(vec![("content", req)]);
    let mut surrogate = json::PyStr::new();
    surrogate.push_codepoint(0xd800);
    let mut unexpected = request("fixture", Value::string("text"));
    unexpected.set(
        "parts",
        Value::Array(vec![Value::object(vec![
            ("name", Value::string("file.log")),
            ("text", Value::string("ok")),
            ("other", Value::Null),
        ])]),
    );
    let mut cases = vec![
        content(Value::Null),
        content(unexpected),
        content(request("file", Value::string(surrogate))),
        content(request("file.log", Value::Null)),
        content(request("file.log", Value::string("x".repeat(400_001)))),
        content(request("file", Value::Null)),
        content(request("file", Value::string(" \t"))),
        content(request(
            "file",
            Value::string(
                "Traceback (most recent call last):\n".to_owned()
                    + &"  File \"fixture\"\n".repeat(3),
            ),
        )),
        content(request("file", Value::string("{\"ts\":0}\n".repeat(5)))),
        content(request("file", Value::string("INFO a\n".repeat(4)))),
        content(request(
            "file",
            Value::string("INFO a\n".repeat(5) + &["xap", "p-"].concat()),
        )),
    ];
    for name in [
        "",
        " \t",
        "dir/...",
        "dir\\",
        "line\nbreak",
        ".env",
        ".ENV.sample",
        "dir\\test.PEM. ",
        "test.key",
        "test.p12",
        "test.pfx",
        "id_rsa.pub",
        "id_ed25519",
        "a.token",
        "Credentials.json",
        "secrets.txt",
        "a.keychain-db",
        ".netrc",
        ".npmrc",
        ".pypirc",
        "output.log",
        "folder/log.log.txt",
        "auth.json",
        "safe.log.gz",
        "secrets.log",
        &["xap", "p-.txt"].concat(),
    ] {
        cases.push(content(request(name, Value::string("fixture"))));
    }
    let (mut rng, count) = corpus(128);
    for _ in 0..count {
        let mut req = request("fixture", Value::string(soup(&mut rng, 16)));
        match rng.below(6) {
            0 => req.set(
                "project",
                Value::string(*rng.choice(&["nisi", "jaryo", "opos", "invalid"])),
            ),
            1 => req.set("lane", Value::string(soup(&mut rng, 5))),
            2 => req.set(
                "kind",
                Value::string(*rng.choice(&[
                    "large_change",
                    "long_context",
                    "bad",
                    "extraction",
                    "docs_text",
                    "small_patch",
                ])),
            ),
            3 => req = request(&soup(&mut rng, 8), Value::string("review")),
            4 => req.set("source", Value::string(soup(&mut rng, 3))),
            _ => {}
        }
        cases.push(content(req));
    }
    compare(cases);
}

#[test]
// free_pool_lane.py: def _command(script)
fn caller_interpreter() {
    compare(vec![cli("shadow", &["--free-pool-call", "answer.PY"])]);
}

#[test]
// free_pool_lane.py: def _cleanup(workdir)
fn cleanup_nested_directories() {
    compare(vec![cli("deep-tree", &[])]);
}

#[test]
// free_pool_lane.py: def _load_part(filename, limit=MAX_CHARS)
fn trailing_carriage_return() {
    compare(vec![cli("good", &["--prompt-file", "cr", "--dry-run"])]);
}
