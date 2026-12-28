mod program_file;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    argparse::Parsed,
    fleet_local_pilot::{self as pilot, Pilot, PilotError},
    json::{self, PyStr, Value as V},
    once_common::{self, Once, Program},
    process::{run_os, Outcome},
    tool_programs,
};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, soup, Oracle};

const NS: i128 = 1_700_000_000_125_000_000;
const PROGRAMS: [(Program, &str); 3] = [
    (Program::Live, "tiny-live-once.py"),
    (Program::Arithmetic, "tiny-arithmetic-once.py"),
    (Program::Extraction, "tiny-extraction-once.py"),
];
const TRACE: &str = r#"printf '%s\n' "$0" "$@" "$PWD" "$HOME" "$TMPDIR" "$PATH" "$PYTHONDONTWRITEBYTECODE" "$AGIW_NODE" "$AGIW_LLAMA_SERVER" "$AGIW_PILOT_MODEL_PATH" "$UNRELATED""#;

// once_common.py: def start_server(exe, model, port, tag)
fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

struct Suite {
    oracle: Oracle,
    home: PathBuf,
    root: PathBuf,
    listener: TcpListener,
}

impl Suite {
    // once_common.py: def start_server(exe, model, port, tag)
    fn new() -> Self {
        let oracle = Oracle::new(include_str!("preview_pilot_once.pyfragment"));
        let home = oracle.home.canonicalize().unwrap();
        let root = home.join("preview-pilot");
        fs::create_dir_all(root.join("empty-home")).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../preview-pilot");
        for name in PROGRAMS
            .iter()
            .map(|(_, s)| *s)
            .chain(pilot::PROGRAMS)
            .chain(["once_common.py", "fleet-workers.json"])
        {
            fs::copy(source.join(name), root.join(name)).unwrap();
        }
        executable(
            &home.join("llama-server"),
            &format!(
                r#"{TRACE}
printf 'stderr\n' >&2
if [ -e early ]; then exit 19; fi
: > ready
exec /bin/sleep 20"#
            ),
        );
        executable(
            &home.join("node"),
            &format!(
                r#"if [ "$1" = "--version" ]; then printf 'v25.1.0\n'; exit 0; fi
{TRACE} > node.trace
IFS= read -r cfg || :
printf '%s' "$cfg" >> node.trace
printf '%s' '{{"runId":"demo","outcome":"COMPLETED"}}' > report-store/run.json
IFS= read -r answer < answer || :
printf '%s' "$answer""#
            ),
        );
        executable(
            &home.join("git"),
            &format!(
                r#"case "$3" in
rev-parse) printf '%s\n' '{}' ;;
status) exit 0 ;;
*) exit 1 ;;
esac"#,
                pilot::PIN
            ),
        );
        fs::write(home.join("model é.gguf"), b"fixture\0model").unwrap();
        fs::write(home.join("SmolLM2-135M.gguf"), vec![42u8; (1 << 20) + 57]).unwrap();
        fs::write(home.join("not-executable"), b"").unwrap();
        fs::write(home.join("bad-format"), b"exit 29\n").unwrap();
        fs::set_permissions(home.join("bad-format"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(
            home.join("not-executable"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        Self {
            oracle,
            home,
            root,
            listener: TcpListener::bind(("127.0.0.1", 0)).unwrap(),
        }
    }

    // once_common.py: def parse_args(program, description)
    fn env(&self, scenario: &str) -> V {
        let mut env = V::object(vec![
            ("HOME", V::string(self.home.to_str().unwrap())),
            (
                "AGIW_NODE",
                V::string(self.home.join("node").to_str().unwrap()),
            ),
            (
                "AGIW_GIT",
                V::string(self.home.join("git").to_str().unwrap()),
            ),
            ("COLUMNS", V::string("80")),
            ("UNRELATED", V::string("must not leak")),
        ]);
        if !matches!(scenario, "cli" | "required") {
            env.set("AGIW_PILOT_MODEL_PATH", V::string("~/model é.gguf"));
            env.set("AGIW_LLAMA_SERVER", V::string("~/llama-server"));
        }
        env
    }

    // once_common.py: def write_result(tag, record)
    fn snapshot(&self) -> BTreeMap<PathBuf, (u32, String)> {
        let mut captured = BTreeMap::new();
        for name in [
            "evidence",
            "report-store",
            "pilot.lock",
            "node.trace",
            "ready",
        ] {
            let entry = self.root.join(name);
            if !entry.exists() {
                continue;
            }
            let mut paths = vec![entry.clone()];
            if entry.is_dir() {
                paths.extend(fs::read_dir(&entry).unwrap().map(|p| p.unwrap().path()));
            }
            for path in paths {
                let mode = path.metadata().unwrap().permissions().mode() & 0o777;
                let content = if path.is_dir() {
                    String::new()
                } else {
                    fs::read_to_string(&path).unwrap()
                };
                let content = if name == "evidence" && path.extension().is_some_and(|s| s == "json")
                {
                    normalize_pid(&content)
                } else {
                    content
                };
                captured.insert(
                    path.strip_prefix(&self.root).unwrap().to_owned(),
                    (mode, content),
                );
            }
            if entry.is_dir() {
                fs::remove_dir_all(entry).unwrap();
            } else {
                fs::remove_file(entry).unwrap();
            }
        }
        captured
    }

    // tiny-live-once.py: def main()
    fn check(&mut self, (program, script): (Program, &str), scenario: &str, args: &[&str]) {
        let env = self.env(scenario);
        let port = self.listener.local_addr().unwrap().port();
        let replies = responses(scenario);
        let argv: Vec<PyStr> = args.iter().map(|s| PyStr::from(*s)).collect();
        let request = V::Array(vec![
            V::string(script),
            V::Array(argv.iter().map(V::string).collect()),
            env.clone(),
            V::integer(port.into()),
            V::string(scenario),
            V::Array(
                replies
                    .iter()
                    .map(|(status, body)| {
                        V::Array(vec![V::integer((*status).into()), V::string(body)])
                    })
                    .collect(),
            ),
        ]);
        let answer = if scenario == "blocked" {
            V::object(vec![])
        } else {
            V::object(vec![
                (
                    "report",
                    V::object(vec![
                        ("runId", V::string("demo")),
                        ("outcome", V::string("COMPLETED")),
                        ("reportStored", V::Bool(true)),
                    ]),
                ),
                (
                    "reportStorePath",
                    V::string(self.root.join("report-store/run.json").to_str().unwrap()),
                ),
            ])
        };
        fs::write(
            self.root.join("answer"),
            json::dumps(&answer, json::DUMPS_COMPACT),
        )
        .unwrap();
        let early = self.root.join("early");
        if scenario == "early" {
            fs::write(&early, []).unwrap();
        }
        let prepare = || {
            if matches!(scenario, "existing-log" | "existing-marker") {
                let tag = script.strip_suffix("-once.py").unwrap();
                let name = if scenario == "existing-log" {
                    format!("{tag}-server-{NS}.log")
                } else {
                    format!("{tag}-{NS}.marker")
                };
                let dir = self.root.join("evidence");
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join(name), "preserve").unwrap();
            }
        };
        prepare();
        let mut expected = self.oracle.ask(&request);
        if scenario == "required" {
            let model = once_common::model_metadata(None, &env, false).unwrap_err();
            let server = once_common::resolve_server(None, &env).unwrap_err();
            assert_eq!(
                V::Array(vec![V::string(model.message), V::string(server.message)]),
                expected
            );
            return;
        }
        let V::Array(items) = &mut expected else {
            panic!("missing oracle output")
        };
        items[1] = V::string(normalize_pid(items[1].as_str().unwrap()));
        let files = self.snapshot();
        prepare();
        let mut trace = Vec::new();
        let mut samples = Vec::new();
        let ticks = Cell::new(0);
        let mut get = |url: &str| {
            let (status, body) = &replies[trace.len()];
            trace.push(V::string(url));
            pilot::get(url, |_, timeout, limit| {
                assert_eq!((timeout, limit), (2, 65537));
                Ok((*status, body.bytes().take(limit).collect()))
            })
        };
        let pilot = Pilot {
            checkout: &self.home,
            root: &self.root,
            env: &env,
            windows: false,
            run: &mut tool_programs::run_pilot,
            getter: &mut get,
            clock: &|| 1_700_000_000.125,
            time_ns: &|| NS,
            node_versions: Default::default(),
        };
        let mut once = Once::new(pilot);
        once.port = Box::new(|| {
            if scenario == "port" {
                Err(io::Error::other("no port"))
            } else {
                Ok(port)
            }
        });
        once.rss = Box::new(|pid| {
            assert!(pid > 0);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.root.join("ready").exists() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            samples.push(V::string("rss"));
            if scenario == "probe" {
                return Err(PilotError {
                    code: "OSERROR",
                    message: "probe failed".into(),
                });
            }
            Ok(if samples.len() == 1 { 1024 } else { 512 })
        });
        once.startup_limit = Duration::from_millis(400);
        once.monotonic = Box::new(|| Duration::from_millis(ticks.get() * 200));
        once.sleep = Box::new(|d| {
            assert_eq!(d, Duration::from_millis(200));
            ticks.set(ticks.get() + 1);
            assert!(ticks.get() <= 2);
        });
        if scenario == "early" {
            once.wait = |child, timeout| {
                assert!(timeout.is_zero());
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(status) = child.try_wait()? {
                        return Ok(Some(status));
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
        }
        if scenario == "wait-timeout" {
            once.wait = |child, timeout| {
                if timeout.is_zero() {
                    return child.try_wait();
                }
                assert_eq!(timeout, Duration::from_secs(5));
                Ok(None)
            };
        }
        if matches!(scenario, "reap" | "both") {
            once.terminate = |_| Err(io::Error::other("reap failed"));
        }
        if matches!(scenario, "close" | "both") {
            once.close = |log| {
                drop(log);
                Err(io::Error::other("close failed"))
            };
        }
        let Parsed::Exit {
            code,
            stdout,
            stderr,
        } = once.run(program, &argv, Some("80"))
        else {
            panic!("missing exit")
        };
        drop(once);
        if scenario == "early" {
            fs::remove_file(early).unwrap();
        }
        let actual = V::Array(vec![
            V::integer(code.into()),
            V::string(normalize_pid(&stdout)),
            V::string(stderr),
            V::Array(trace),
            V::Array(samples),
            V::integer(ticks.get().into()),
        ]);
        assert_eq!(actual, expected, "{script} {scenario} {args:?}");
        if matches!(scenario, "success" | "retry" | "boundary") {
            assert_eq!(code, 0, "{script} {scenario}");
        }
        if matches!(scenario, "reap" | "close" | "both" | "wait-timeout") {
            assert_eq!(code, 1);
            assert!(stdout.contains("\"outcome\": \"COMPLETED\""));
        }
        assert_eq!(self.snapshot(), files, "{script} {scenario} {args:?}");
    }
}

// once_common.py: def write_result(tag, record)
fn normalize_pid(text: &str) -> String {
    let Some((start, tail)) = text.split_once("\n  \"pid\": ") else {
        return text.into();
    };
    let (pid, end) = tail.split_once(',').unwrap();
    assert!(pid.parse::<u32>().unwrap() > 0);
    format!("{start}\n  \"pid\": 0,{end}")
}

// once_common.py: def get_health(port)
fn responses(scenario: &str) -> Vec<(u16, String)> {
    let health = r#"{"status":"ok"}"#;
    let models = r#"{"data":[{"id":"agiw-owner-smoke"}]}"#;
    let slots = if scenario == "busy" {
        r#"[{"is_processing":true}]"#
    } else {
        r#"[{"is_processing":false}]"#
    };
    let mut replies: Vec<_> = [health, health, models, slots, health, models, slots]
        .into_iter()
        .map(|s| (200, s.to_owned()))
        .collect();
    match scenario {
        "timeout" => {
            replies[0].1 = "[]".into();
            replies[1].1 = r#"{"status":"loading"}"#.into();
        }
        "retry" => replies.insert(0, (200, "{".into())),
        "bad-json" => replies[1].1 = "{".into(),
        "oversize" => replies[2].1 = " ".repeat(65537),
        "status" => replies[3].0 = 503,
        _ => {}
    }
    replies
}

#[test]
// once_common.py: def parse_args(program, description)
fn preflight_and_help() {
    let mut suite = Suite::new();
    for program in PROGRAMS {
        suite.check(program, "required", &[]);
        for args in [
            &[][..],
            &["--help"],
            &["--model-path", "~/model é.gguf"],
            &["--llama-server"],
            &["--unknown"],
            &["--rss-cap-mb", "3.4"],
            &["--allow-tiny-model=no"],
            &[
                "--model-path",
                "~/missing",
                "--llama-server",
                "~/llama-server",
            ],
            &[
                "--model-path",
                "~/SmolLM2-135M.gguf",
                "--llama-server",
                "~/llama-server",
            ],
            &[
                "--model-path",
                "~/model é.gguf",
                "--llama-server",
                "~/preview-pilot",
            ],
            &[
                "--model-path",
                "~/SmolLM2-135M.gguf",
                "--allow-tiny-model",
                "--llama-server",
                "~/llama-server",
                "--program",
                "ignored",
            ],
        ] {
            suite.check(program, "cli", args);
        }
    }
}

#[test]
// once_common.py: def finish_run(tag, proc, log, record)
fn owned_server_and_evidence() {
    let mut suite = Suite::new();
    for program in PROGRAMS {
        for scenario in [
            "success",
            "retry",
            "busy",
            "blocked",
            "port",
            "early",
            "timeout",
            "bad-json",
            "oversize",
            "status",
            "probe",
            "reap",
            "close",
            "both",
            "wait-timeout",
        ] {
            suite.check(program, scenario, &[]);
        }
        suite.check(program, "launch", &["--llama-server", "~/not-executable"]);
        suite.check(program, "launch", &["--llama-server", "~/bad-format"]);
        suite.check(program, "existing-log", &[]);
        suite.check(program, "existing-marker", &[]);
        suite.check(program, "cap", &["--rss-cap-mb", "0"]);
        suite.check(
            program,
            "boundary",
            &["--rss-cap-mb=1", "--model-path=", "--llama-server="],
        );
    }
}

#[test]
// once_common.py: def start_server(exe, model, port, tag)
fn launch_failure_matches_python_report_and_stderr() {
    let mut suite = Suite::new();
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in ["pyproject.toml", "bundle_nisi.py"] {
        fs::copy(checkout.join(name), suite.home.join(name)).unwrap();
    }
    let binary = suite.home.join("tiny-live-once");
    program_file::copy_program(env!("CARGO_BIN_EXE_tiny-live-once"), &binary).unwrap();
    let args = [
        "--model-path",
        "~/model é.gguf",
        "--llama-server",
        "~/not-executable",
    ];
    let expected = suite.oracle.ask(&V::Array(vec![
        V::string("tiny-live-once.py"),
        V::Array(args.iter().map(|arg| V::string(*arg)).collect()),
        suite.env("cli"),
        V::integer(suite.listener.local_addr().unwrap().port().into()),
        V::string("launch"),
        V::Array(vec![]),
    ]));
    let V::Array(items) = &expected else {
        panic!("missing oracle result")
    };
    let mut reference = json::loads_with_message(items[1].as_str().unwrap()).unwrap();
    suite.snapshot();
    let mut argv = vec![binary.into_os_string()];
    argv.extend(args.iter().map(std::ffi::OsString::from));
    let outcome = run_os(
        &argv,
        Some(&suite.home),
        &[
            ("HOME".into(), suite.home.clone().into_os_string()),
            ("TMPDIR".into(), suite.home.clone().into_os_string()),
            ("PATH".into(), suite.home.clone().into_os_string()),
        ],
        Duration::from_secs(10),
    );
    let Outcome::Exited {
        code,
        stdout,
        stderr,
    } = outcome
    else {
        panic!("launch did not exit")
    };
    assert_eq!(code, Some(1));
    assert_eq!(stderr, items[2].as_str().unwrap());
    let record = json::loads_with_message(&stdout).unwrap();
    for key in ["startedUTC", "finishedUTC"] {
        reference.set(key, record.get(key).unwrap().clone());
    }
    assert_eq!(record, reference);
}

#[test]
// once_common.py: def parse_args(program, description)
fn seeded_arguments() {
    let mut suite = Suite::new();
    let (mut rng, count) = corpus(32);
    for _ in 0..count {
        let program = *rng.choice(&PROGRAMS);
        let value = soup(&mut rng, 6);
        let cap = format!("--rss-cap-mb={value}");
        let option = format!("--program={value}");
        match rng.below(3) {
            0 => suite.check(program, "cli", &[&cap]),
            1 => suite.check(program, "cli", &[&option, "--help"]),
            _ => suite.check(
                program,
                "seed",
                &[&option, &format!("--rss-cap-mb={}", rng.below(4))],
            ),
        }
    }
}

#[test]
// once_common.py: def model_metadata(value, allow_tiny=False)
fn preflight_stat_errors() {
    let mut oracle = Oracle::new(include_str!("preview_pilot_once.pyfragment"));
    for name in ["z".repeat(300), "missing".into()] {
        let path = oracle.home.join(name).to_str().unwrap().to_owned();
        let expected = oracle.ask(&V::string(&path));
        let err = once_common::model_metadata(Some(&path.into()), &V::Null, false).unwrap_err();
        assert_eq!(
            V::Array(vec![V::string(err.code), V::string(err.message)]),
            expected
        );
    }
}
