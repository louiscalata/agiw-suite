pub mod cli_fixture;
pub mod cli_support;
#[path = "cli_support/isolated.rs"]
mod isolated;
#[path = "cli_fixture/main_cases.rs"]
mod main_cases;

use agiw_orchestrator_mcp::__main__;
use agiw_orchestrator_mcp::argparse::{Parsed, Value as Arg};
use agiw_orchestrator_mcp::cli::{self, Args, Context, Output};
use agiw_orchestrator_mcp::json::{self, Value as V};
use agiw_orchestrator_mcp::py_int::PyInt;
use agiw_orchestrator_mcp::state_lock::StateLock;
use cli_fixture::{context, strings, Fixture};
use cli_support::{fuzz, Oracle};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::Path;

// agiw/cli.py: def build_parser()
fn words(args: &str) -> Vec<String> {
    args.split_whitespace().map(String::from).collect()
}

// agiw/cli.py: def purge_plan(state_dir)
fn setup(home: &Path, scenario: &str) {
    let state = home.join("state");
    let lock = home.join("state.agiw-lock");
    if lock.exists() {
        fs::remove_file(&lock).unwrap();
    }
    if state.is_symlink() || state.is_file() {
        fs::remove_file(&state).unwrap();
    } else if state.exists() {
        fs::remove_dir_all(&state).unwrap();
    }
    match scenario {
        "doctor_denied" | "doctor_vanished" => {
            use std::os::unix::fs::PermissionsExt;
            fs::create_dir(&state).unwrap();
            if scenario == "doctor_denied" {
                fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
            } else {
                fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
                fs::create_dir(state.join("trusted")).unwrap();
                fs::write(state.join("identity.json"), []).unwrap();
                fs::set_permissions(
                    state.join("identity.json"),
                    fs::Permissions::from_mode(0o600),
                )
                .unwrap();
                fs::write(state.join("trusted/dummy.json"), []).unwrap();
            }
        }
        "symlink" => symlink(home.join("unused"), state).unwrap(),
        "file" => fs::File::create(state).map(drop).unwrap(),
        "folder" => fs::create_dir(state).unwrap(),
        "tree" | "invalid" | "valid" | "junction" | "occupied" | "probe_error" | "unknown"
        | "variant" => {
            fs::create_dir_all(state.join("trusted")).unwrap();
            for name in [
                "identity.json",
                "identity.backup.json",
                "peers.json",
                "other",
                ".session.tmp",
                "trusted/.write.tmp",
                "trusted/user.json",
                "trusted/00000000-0000-4000-9000-000000000000.json",
                "trusted/abcdefab-abcd-4abc-Babc-123456789abc.json.quarantined-7",
            ] {
                fs::File::create(state.join(name)).unwrap();
            }
            symlink(state.join("other"), state.join("trusted/.link.tmp")).unwrap();
            if matches!(scenario, "valid" | "invalid") {
                fs::File::create(state.join("control-token")).unwrap();
            }
            if scenario == "variant" {
                fs::File::create(state.join("CONTROL-TOKEN")).unwrap();
            }
        }
        _ => {}
    }
}

// agiw/cli.py: def purge_plan(state_dir)
fn remaining(state: &Path) -> V {
    let mut left = Vec::new();
    if state.is_dir() && !state.is_symlink() {
        for directory in [state.to_path_buf(), state.join("trusted")] {
            if directory.is_dir() {
                for entry in fs::read_dir(&directory).unwrap() {
                    left.push(
                        entry
                            .unwrap()
                            .path()
                            .strip_prefix(state)
                            .unwrap()
                            .display()
                            .to_string(),
                    );
                }
            }
        }
    }
    left.sort();
    strings(&left)
}

// agiw/cli.py: def build_parser()
fn namespace_value(arg: Arg) -> V {
    match arg {
        Arg::None => V::Null,
        Arg::Str(v) => V::String(v),
        Arg::Bool(v) => V::Bool(v),
        Arg::Int(n) => V::Integer(n.lexeme()),
        _ => panic!("unexpected option"),
    }
}

struct Writer {
    fail_at: usize,
    events: Vec<V>,
    text: String,
}

impl Writer {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn record(&mut self, event: V) -> io::Result<()> {
        self.events.push(event);
        if self.events.len() == self.fail_at {
            return Err(if self.fail_at == 1 {
                io::Error::from_raw_os_error(32)
            } else {
                io::Error::new(io::ErrorKind::BrokenPipe, "closed")
            });
        }
        Ok(())
    }
}

impl Write for Writer {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).unwrap();
        self.record(V::string(text))?;
        self.text.push_str(text);
        Ok(bytes.len())
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn flush(&mut self) -> io::Result<()> {
        self.record(V::Null)
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn invoke(
    mode: &str,
    argv: &[String],
    ctx: &Context<'_>,
    io: &mut Fixture<'_>,
    out: &mut Output,
) -> V {
    match mode {
        "parse" | "options" => match cli::build_parser().parse_args(argv, ctx.columns) {
            Parsed::Exit {
                code,
                stdout,
                stderr,
            } => {
                out.stdout = stdout.into();
                out.stderr = stderr.into();
                V::integer(code.into())
            }
            Parsed::Namespace(ns) => {
                let args = Args::new(ns, ctx);
                if mode == "parse" {
                    V::Object(
                        args.values
                            .into_iter()
                            .map(|(k, v)| (k.into(), namespace_value(v)))
                            .collect(),
                    )
                } else {
                    V::Array(vec![
                        strings(&cli::serve_args(&args, ctx.home).unwrap()),
                        strings(&cli::serve_options(&args, ctx.home).unwrap()),
                        V::Bool(cli::needs_status_file(&args, ctx.detected)),
                    ])
                }
            }
        },
        "control" => cli::control(
            io,
            &ctx.home.join("state"),
            &PyInt::from_i128(cli::STATUS_PORT.into()),
            &argv[0],
            "/control/status",
            None,
        )
        .unwrap_or_else(|e| {
            V::Array(vec![
                V::string(e.code),
                V::string(e.message),
                V::integer(e.exit.into()),
                e.reason.map_or(V::Null, V::string),
                V::Bool(e.may_have_applied),
            ])
        }),
        "rows" => V::Array(cli::machine_rows(&io.doc, &ctx.now).unwrap()),
        "bytes" => {
            let mut data = Vec::new();
            let mut err = Vec::new();
            let code = __main__::main(argv, ctx, io, &mut data, &mut err).unwrap();
            out.stderr = String::from_utf8(err).unwrap().into();
            V::Array(vec![
                V::integer(code.into()),
                V::Array(data.into_iter().map(|b| V::integer(b.into())).collect()),
            ])
        }
        "writer" | "writer_err" => {
            let V::Integer(index) = &io.doc else {
                panic!("expected write index")
            };
            let mut writer = Writer {
                fail_at: index.parse().unwrap(),
                events: Vec::new(),
                text: String::new(),
            };
            let mut other = Vec::new();
            let code = if mode == "writer" {
                let code = __main__::main(argv, ctx, io, &mut writer, &mut other).unwrap();
                out.stdout = writer.text.into();
                out.stderr = String::from_utf8(other).unwrap().into();
                code
            } else {
                let code = __main__::main(argv, ctx, io, &mut other, &mut writer).unwrap();
                out.stdout = String::from_utf8(other).unwrap().into();
                out.stderr = writer.text.into();
                code
            };
            V::Array(vec![V::integer(code.into()), V::Array(writer.events)])
        }
        _ => {
            let _guard =
                (io.scenario == "busy").then(|| StateLock::enter(&ctx.home.join("state")).unwrap());
            *out = cli::main(argv, ctx, io);
            V::integer(out.code.into())
        }
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn compare(
    oracle: &mut Oracle,
    mode: &str,
    argv: &[String],
    kind: &str,
    scenario: &str,
    doc: V,
    width: usize,
) {
    let width = width.to_string();
    let home = oracle.home.clone();
    setup(&home, scenario);
    let expected = oracle.ask(&V::Array(vec![
        V::string(mode),
        strings(argv),
        V::string(kind),
        V::string(scenario),
        doc.clone(),
        V::string(&width),
    ]));
    setup(&home, scenario);
    let ctx = context(&home, kind, &width);
    let mut io = Fixture {
        home: &home,
        scenario,
        doc,
        calls: Default::default(),
    };
    let mut out = Output::default();
    let result = invoke(mode, argv, &ctx, &mut io, &mut out);
    let state = home.join("state");
    let got = V::Array(vec![
        result,
        V::String(out.stdout),
        V::string(out.stderr),
        V::Array(io.calls.into_inner()),
        remaining(&state),
        V::Bool(state.exists()),
        V::Bool(home.join("state.agiw-lock").exists()),
    ]);
    let dump = |v: &V| json::dumps(v, json::DUMPS_COMPACT_SORTED);
    assert_eq!(
        dump(&got),
        dump(&expected),
        "{mode} {argv:?} {kind} {scenario} {width}"
    );
}

// agiw/cli.py: def cmd_status(args, out)
fn snapshot(name: impl Into<json::PyStr> + Copy, paired: bool, age: i128) -> V {
    let status = V::object(vec![
        ("schemaVersion", V::integer(1)),
        ("generatedAt", V::integer(1_700_000_000 - age)),
        ("producer", V::string("mac")),
        ("models", V::Array(vec![])),
    ]);
    let row = V::object(vec![
        ("name", V::string(name)),
        ("host", V::string("windows")),
        ("node", V::string("b")),
        ("state", V::string("connected")),
        ("paired", V::Bool(paired)),
        ("inviteWaiting", V::Bool(!paired)),
    ]);
    V::object(vec![
        (
            "self",
            V::object(vec![
                ("name", V::string("local")),
                ("host", V::string("mac")),
                ("node", V::string("a")),
            ]),
        ),
        ("selfStatus", status),
        ("peers", V::Array(vec![row.clone()])),
        ("invitesShowingPin", V::Array(vec![row])),
        ("quarantined", V::Array(vec![V::Null])),
        ("pin", V::string("000001")),
        ("peer", V::string(name)),
        ("expiresInSeconds", V::integer(300 - age)),
    ])
}

#[test]
// agiw/cli.py: def build_parser()
fn arguments() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, n) = fuzz(0x7a590, 400);
    let commands = [
        "",
        "serve",
        "pair",
        "accept",
        "unpair",
        "peers",
        "status",
        "doctor",
        "service",
        "restore-identity",
        "uninstall",
    ];
    for cmd in commands {
        for suffix in ["", " --help", " --", " a b", " --json"] {
            compare(
                &mut oracle,
                "parse",
                &words(&format!("{cmd}{suffix}")),
                "mac",
                "",
                V::Null,
                80,
            );
        }
    }
    for cmd in [
        "--version",
        "--state-dir x//y/./ --status-port -12 serve --service",
        "service --host linux",
        "service install --lmstudio x --status-file y",
        "serve --status-file foo --lmstudio bar",
        "service status --beacon-port=１２",
        "--status-port 1_0 doctor --beacon-port 22",
        "serve --host=w --service",
        "accept -- -a",
        "-- serve",
        "--s a",
    ] {
        compare(&mut oracle, "parse", &words(cmd), "mac", "", V::Null, 80);
    }
    let flags = [
        "--",
        "-h",
        "--help",
        "-1",
        "--s",
        "--st",
        "--version",
        "--j",
        "--json",
        "--full",
        "--host=mac",
        "--name",
        "--status-port",
        "--beacon-port",
        "--status-file",
        "--lmstudio",
        "--service",
        "--purge-keys",
        "--yes",
        "--other",
        "--x=",
        "--h",
        "1",
        "x",
        "install",
        "uninstall",
        "status",
        "windows",
        "serve",
        "",
        "a b",
        "--v",
    ];
    for _ in 0..n {
        let mut args = words(rng.choice(&commands));
        for _ in 0..rng.below(6) {
            args.push((*rng.choice(&flags)).into());
        }
        compare(
            &mut oracle,
            "parse",
            &args,
            "mac",
            "",
            V::Null,
            1 + rng.below(160),
        );
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_status(args, out)
fn status_samples_after_control() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let doc = json::loads_with_message(
        r#"{"selfStatus":{"schemaVersion":1,"host":"mac","observedAt":"2023-11-14T22:13:18Z","health":"ok","models":[]}}"#
    ).unwrap();
    compare(
        &mut oracle,
        "main",
        &words("status --json"),
        "mac",
        "elapsed",
        doc,
        80,
    );
    oracle.finish();
}

#[test]
// agiw/cli.py: def control(state_dir, port, method, path, body=None)
fn control_and_output() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, n) = fuzz(0xab103, 160);
    let modes = [
        "", "denied", "missing", "refused", "timeout", "http", "read", "bad", "error", "other",
    ];
    let commands = [
        "pair peer",
        "accept",
        "accept peer",
        "unpair peer",
        "peers",
        "peers --json",
        "status",
        "status --full --json",
        "status --json",
    ];
    for mode in modes {
        for method in ["GET", "POST"] {
            compare(
                &mut oracle,
                "control",
                &words(method),
                "mac",
                mode,
                V::object(vec![]),
                80,
            );
        }
        for cmd in commands {
            compare(
                &mut oracle,
                "main",
                &words(cmd),
                "mac",
                mode,
                snapshot("peer", false, 30),
                80,
            );
        }
    }
    let V::String(peer) = &mut json::loads_with_message(r#""ab\ud800""#).unwrap() else {
        unreachable!()
    };
    let peer = std::mem::take(peer);
    for cmd in ["peers", "status"] {
        compare(
            &mut oracle,
            "main",
            &words(cmd),
            "mac",
            "",
            snapshot(&peer, true, 30),
            80,
        );
    }
    for cmd in ["peers", "status", "status --json"] {
        compare(
            &mut oracle,
            "main",
            &words(cmd),
            "mac",
            "",
            V::object(vec![]),
            80,
        );
    }
    compare(
        &mut oracle,
        "main",
        &words("accept"),
        "mac",
        "interrupt",
        V::Null,
        80,
    );
    for _ in 0..n {
        let name = *rng.choice(&[
            "a",
            "Ω",
            "é😊",
            "space here",
            "x\n",
            "",
            "ddddddddddddddddddddddddddddddddddd",
        ]);
        let doc = snapshot(name, rng.below(2) == 0, rng.below(360) as i128);
        compare(&mut oracle, "rows", &[], "mac", "", doc.clone(), 80);
        compare(
            &mut oracle,
            "main",
            &words(rng.choice(&commands)),
            "mac",
            "",
            doc,
            80,
        );
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_uninstall(args, out, manager, probe=None)
fn purge_stdout_order() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let mut args = vec![
        "--state-dir".into(),
        oracle.home.join("state").display().to_string(),
    ];
    args.extend(words("uninstall --purge-keys --yes"));
    for fail_at in (1..=36).chain([0]) {
        compare(
            &mut oracle,
            "writer",
            &args,
            "mac",
            "tree",
            V::integer(fail_at),
            80,
        );
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_pair(args, out)
fn pair_minutes() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, count) = fuzz(0xab104, 128);
    let cases = [
        V::Float(90.0),
        V::integer(90),
        V::Float(120.0),
        V::Float(59.999),
        V::Float(-0.0),
        V::Float(-0.01),
        V::Float(-60.0),
        V::Float(-60.1),
        V::Float(-f64::from_bits(1)),
        V::Float(1e22),
        V::Float(f64::MAX),
        V::Float(f64::INFINITY),
        V::Float(f64::NEG_INFINITY),
        V::Float(f64::NAN),
        V::integer(-61),
        V::integer(i128::MIN),
        V::Integer("9".repeat(80)),
        V::Bool(true),
        V::Bool(false),
    ];
    for i in 0..cases.len() + count {
        let seconds = cases.get(i).cloned().unwrap_or_else(|| {
            if rng.below(2) == 0 {
                V::integer(rng.next_u64() as i64 as i128)
            } else {
                V::Float(f64::from_bits(rng.next_u64()))
            }
        });
        let mut doc = snapshot("peer", false, 0);
        doc.set("expiresInSeconds", seconds);
        compare(&mut oracle, "main", &words("pair peer"), "mac", "", doc, 80);
    }
    oracle.finish();
}

#[test]
#[should_panic(expected = "TypeError: unsupported operand type(s) for //: 'str' and 'int'")]
// agiw/cli.py: def cmd_pair(args, out)
fn pair_string_lifetime() {
    let mut doc = snapshot("peer", false, 0);
    doc.set("expiresInSeconds", V::string("90"));
    main_raises(
        "pair peer",
        "mac",
        "",
        doc,
        "TypeError",
        "unsupported operand type(s) for //: 'str' and 'int'",
        "PIN 000001\n",
    );
}

#[test]
#[should_panic(expected = "KeyError: 'expiresInSeconds'")]
// agiw/cli.py: def cmd_pair(args, out)
fn pair_missing_lifetime() {
    let doc = V::object(vec![
        ("pin", V::string("000001")),
        ("peer", V::string("peer")),
    ]);
    main_raises(
        "pair peer",
        "mac",
        "",
        doc,
        "KeyError",
        "'expiresInSeconds'",
        "PIN 000001\n",
    );
}

#[test]
#[should_panic(expected = "ValueError: invalid runner input")]
// agiw/cli.py: def cmd_service(args, out, manager)
fn windows_runner_value_error() {
    main_raises(
        "service status",
        "windows",
        "runner_value",
        V::Null,
        "ValueError",
        "invalid runner input",
        "",
    );
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn main_raises(
    command: &str,
    kind: &str,
    scenario: &str,
    doc: V,
    class: &str,
    message: &str,
    stdout: &str,
) {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let argv = words(command);
    let V::Array(reply) = &oracle.ask(&V::Array(vec![
        V::string("raises"),
        strings(&argv),
        V::string(kind),
        V::string(scenario),
        doc.clone(),
        V::string("80"),
    ])) else {
        panic!("expected CLI reply")
    };
    assert_eq!(
        reply[0],
        V::Array(vec![V::string(class), V::string(message)])
    );
    assert_eq!(reply[1], V::string(stdout));
    assert_eq!(reply[2], V::string(""));
    let home = oracle.home.clone();
    oracle.finish();
    let ctx = context(&home, kind, "80");
    let mut fixture = Fixture {
        home: &home,
        scenario,
        doc,
        calls: Default::default(),
    };
    cli::main(&argv, &ctx, &mut fixture);
}

#[test]
// agiw/cli.py: def cmd_serve(args, out)
fn verify_denied_is_busy() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let state = oracle.home.join("state").display().to_string();
    for cmd in ["serve", "serve --service"] {
        let mut args = vec!["--state-dir".into(), state.clone()];
        args.extend(words(cmd));
        compare(
            &mut oracle,
            "main",
            &args,
            "mac",
            "verify_denied",
            V::Null,
            80,
        );
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_restore_identity(args, out)
fn restore_reports_close_error_once() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let args = [
        "--state-dir".into(),
        oracle.home.join("state").display().to_string(),
        "restore-identity".into(),
    ];
    compare(&mut oracle, "main", &args, "mac", "close_eio", V::Null, 80);
    assert_eq!(
        cli_fixture::LOCK_CLOSES.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_uninstall(args, out, manager, probe=None)
fn lifecycle() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, n) = fuzz(0x73aa2, 72);
    let prefix = vec![
        "--state-dir".into(),
        oracle.home.join("state").display().to_string(),
    ];
    let cases = [
        ("mac", "serve --name demo --host mac --lmstudio fixture", ""),
        ("mac", "serve --status-file example --beacon-port 8888", ""),
        ("windows", "serve", ""),
        ("windows", "serve --host mac", ""),
        ("mac", "serve", "busy"),
        ("mac", "serve --service", "busy"),
        ("mac", "restore-identity", "busy"),
        ("mac", "restore-identity", ""),
        ("linux", "uninstall --purge-keys --yes", ""),
        ("mac", "doctor", ""),
        ("mac", "doctor", "probe_error"),
        ("mac", "service install --name hello", ""),
        ("windows", "service install", ""),
        ("mac", "service status", "running"),
        ("mac", "service status --json", "runner_timeout"),
        ("mac", "service status --json", ""),
        ("mac", "service uninstall", ""),
        ("mac", "service uninstall", "running"),
        ("mac", "uninstall", ""),
        ("mac", "uninstall --yes", ""),
        ("mac", "uninstall --purge-keys", "tree"),
    ];
    for (kind, cmd, scenario) in cases {
        let mut args = prefix.clone();
        args.extend(words(cmd));
        compare(&mut oracle, "main", &args, kind, scenario, V::Null, 80);
    }
    let scenarios = [
        "",
        "folder",
        "tree",
        "valid",
        "invalid",
        "occupied",
        "probe_error",
        "unknown",
        "symlink",
        "file",
        "busy",
        "junction",
    ];
    for i in 0..scenarios.len() + n {
        let mut args = prefix.clone();
        let scenario = if i < scenarios.len() {
            scenarios[i]
        } else {
            *rng.choice(&scenarios)
        };
        if rng.below(2) == 0 {
            args.extend(words("--status-port 8888"));
        }
        args.extend(words("uninstall --purge-keys --yes"));
        compare(&mut oracle, "main", &args, "mac", scenario, V::Null, 80);
    }
    for _ in 0..n {
        let mut args = prefix.clone();
        args.extend(words(
            "--status-port 9988 service install --host windows --beacon-port 9999 --name sample",
        ));
        args.extend(words(rng.choice(&[
            "--status-file ~/file",
            "--lmstudio mock",
            "",
        ])));
        compare(&mut oracle, "options", &args, "mac", "", V::Null, 80);
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def build_parser()
fn surrogate_path_arguments() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, count) = fuzz(0xc110, 64);
    for i in 0..count + 2 {
        let mut state =
            agiw_orchestrator_mcp::python_str::fsdecode(oracle.home.as_os_str()) + "//./state-";
        state.push_codepoint(match i {
            0 => 0xdc80,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let mut file = state.clone() + "//./report-";
        file.push_codepoint(if i == 0 {
            0xd800
        } else {
            0xd800 + rng.below(2048) as u32
        });
        let argv = [
            "--state-dir".into(),
            state,
            "serve".into(),
            "--status-file".into(),
            file,
        ];
        let request = V::Array(vec![
            V::string("parse"),
            V::Array(argv.iter().map(V::string).collect()),
            V::string("mac"),
            V::string(""),
            V::Null,
            V::string("80"),
        ]);
        let expected = oracle.ask(&request);
        let Parsed::Namespace(ns) = cli::build_parser().parse_py_args(&argv, Some("80")) else {
            panic!("parse")
        };
        let args = Args::new(ns, &context(&oracle.home, "mac", "80"));
        assert!(!cli::needs_status_file(&args, "windows"));
        assert_eq!(args.values["state_dir"].as_pystr(), Some(&args.state_dir));
        let fields = V::Object(
            args.values
                .into_iter()
                .map(|(key, v)| (key.into(), namespace_value(v)))
                .collect(),
        );
        let actual = V::Array(vec![
            fields,
            V::string(""),
            V::string(""),
            V::Array(vec![]),
            V::Array(vec![]),
            V::Bool(false),
            V::Bool(false),
        ]);
        let dump = |v: &V| json::dumps(v, json::DUMPS_COMPACT_SORTED);
        assert_eq!(dump(&actual), dump(&expected), "case {i}");
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn surrogate_command_arguments() {
    use agiw_orchestrator_mcp::python_str::fsdecode;
    use json::PyStr;
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let home = oracle.home.clone();
    let ctx = context(&home, "windows", "80");
    let (mut rng, count) = fuzz(0xc111, 32);
    for i in 0..count + 2 {
        let mut name = PyStr::from("node-");
        name.push_codepoint(match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let base = fsdecode(home.as_os_str());
        let mut escaped = base.clone() + "/raw-";
        escaped.push_codepoint(0xdc80 + rng.below(128) as u32);
        let doc = V::object(vec![
            ("peer", V::string(&name)),
            ("pin", V::string("000001")),
            ("expiresInSeconds", V::integer(120)),
        ]);
        for cmd in ["pair", "accept", "unpair", "serve", "options"] {
            let state = if cmd == "options" {
                escaped.clone()
            } else {
                base.clone() + "/state"
            };
            let mut argv = vec![PyStr::from("--state-dir"), state];
            if matches!(cmd, "serve" | "options") {
                argv.extend([PyStr::from("serve"), "--name".into(), name.clone()]);
                if i % 2 == 0 {
                    argv.extend([
                        PyStr::from("--status-file"),
                        if cmd == "options" {
                            escaped.clone()
                        } else {
                            base.clone() + "/" + &name
                        },
                    ]);
                } else {
                    argv.extend([PyStr::from("--lmstudio"), name.clone()]);
                }
            } else {
                argv.extend([PyStr::from(cmd), name.clone()]);
            }
            setup(&home, "");
            let expected = oracle.ask(&V::Array(vec![
                V::string(if cmd == "options" { "options" } else { "main" }),
                strings(&argv),
                V::string("windows"),
                V::string(""),
                doc.clone(),
                V::string("80"),
            ]));
            setup(&home, "");
            let Parsed::Namespace(ns) = cli::build_parser().parse_py_args(&argv, ctx.columns)
            else {
                panic!("parse")
            };
            let args = Args::new(ns, &ctx);
            let mut io = Fixture {
                home: &home,
                scenario: "",
                doc: doc.clone(),
                calls: Default::default(),
            };
            let mut out = Output::default();
            let answer = match cmd {
                "options" => V::Array(vec![
                    strings(&cli::serve_args(&args, &home).unwrap()),
                    strings(&cli::serve_options(&args, &home).unwrap()),
                    V::Bool(cli::needs_status_file(&args, "windows")),
                ]),
                "serve" => V::integer(cli::cmd_serve(&args, "windows", &mut io).unwrap().into()),
                "pair" => V::integer(cli::cmd_pair(&args, &mut out, &mut io).unwrap().into()),
                "accept" => V::integer(cli::cmd_accept(&args, &mut out, &mut io).unwrap().into()),
                "unpair" => V::integer(cli::cmd_unpair(&args, &mut out, &mut io).unwrap().into()),
                _ => unreachable!(),
            };
            let state = home.join("state");
            let actual = V::Array(vec![
                answer,
                V::String(out.stdout),
                V::string(out.stderr),
                V::Array(io.calls.into_inner()),
                remaining(&state),
                V::Bool(state.exists()),
                V::Bool(home.join("state.agiw-lock").exists()),
            ]);
            assert_eq!(actual, expected, "case {i} {cmd}");
        }
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_peers(args, out)
fn peers_surrogateescape_bytes() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    let (mut rng, count) = fuzz(0xfeed, 48);
    for index in 0..=count {
        let mut name = json::PyStr::from("x");
        name.push_codepoint(if index == 0 {
            0xdcff
        } else {
            0xdc80 + rng.below(128) as u32
        });
        let doc = V::object(vec![(
            "self",
            V::object(vec![("name", V::string(name)), ("host", V::string("mac"))]),
        )]);
        compare(&mut oracle, "bytes", &words("peers"), "mac", "", doc, 80);
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_status(args, out)
fn status_redacts_full_share() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    for prefix in ["smb://share/", "/mnt/", r"\\server\", "nfs://"] {
        let mut name = json::PyStr::from(prefix);
        name.push_codepoint(0xdcff);
        name.push_str("/private");
        let doc = V::object(vec![(
            "self",
            V::object(vec![("name", V::string(name)), ("host", V::string("mac"))]),
        )]);
        compare(&mut oracle, "main", &words("status"), "mac", "", doc, 80);
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def control(state_dir, port, method, path, body=None)
fn control_keeps_message_until_redaction() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    for prefix in ["message ", "smb://share/"] {
        for code in [0xd800, 0xdcff] {
            let mut error = json::PyStr::from(prefix);
            error.push_codepoint(code);
            error.push_str("/private");
            let doc = V::object(vec![("error", V::string(error))]);
            compare(
                &mut oracle,
                "control",
                &words("GET"),
                "mac",
                "denied_doc",
                doc.clone(),
                80,
            );
            compare(
                &mut oracle,
                "main",
                &words("peers"),
                "mac",
                "denied_doc",
                doc,
                80,
            );
        }
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def cmd_peers(args, out)
fn peers_accept_empty_and_sized_values() {
    let mut oracle = Oracle::new(include_str!("cli.pyfragment"));
    for (key, values) in [
        ("peers", vec![V::object(vec![]), V::string("")]),
        ("invitesShowingPin", vec![V::object(vec![]), V::string("")]),
        (
            "quarantined",
            vec![
                V::string("abc"),
                V::string("a\u{1f60a}"),
                V::object(vec![("a", V::integer(1)), ("b", V::integer(2))]),
                V::object(vec![]),
                V::string(""),
                V::integer(0),
                V::Null,
                V::Bool(false),
                V::Array(vec![V::integer(1), V::integer(2)]),
            ],
        ),
    ] {
        for value in values {
            for command in ["peers", "status"] {
                let doc = V::object(vec![
                    (
                        "self",
                        V::object(vec![
                            ("name", V::string("local")),
                            ("host", V::string("mac")),
                        ]),
                    ),
                    (key, value.clone()),
                ]);
                compare(&mut oracle, "main", &words(command), "mac", "", doc, 80);
            }
        }
    }
    oracle.finish();
}
