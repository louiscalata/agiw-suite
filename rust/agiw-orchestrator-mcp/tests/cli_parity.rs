pub mod cli_fixture;
pub mod cli_support;

use agiw_orchestrator_mcp::argparse::{Parsed, Value as Arg};
use agiw_orchestrator_mcp::cli::{self, Args, Context, Output};
use agiw_orchestrator_mcp::json::{self, Value as V};
use agiw_orchestrator_mcp::state_lock::StateLock;
use cli_fixture::{context, strings, Fixture};
use cli_support::{fuzz, Oracle};
use std::fs;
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
                out.stdout = stdout;
                out.stderr = stderr;
                V::integer(code.into())
            }
            Parsed::Namespace(ns) => {
                let args = Args::new(ns, ctx);
                if mode == "parse" {
                    V::Object(
                        args.values
                            .into_iter()
                            .map(|(k, v)| (k, namespace_value(v)))
                            .collect(),
                    )
                } else {
                    V::Array(vec![
                        strings(&cli::serve_args(&args, ctx.home)),
                        strings(&cli::serve_options(&args, ctx.home)),
                        V::Bool(cli::needs_status_file(&args, ctx.detected)),
                    ])
                }
            }
        },
        "control" => cli::control(
            io,
            &ctx.home.join("state"),
            cli::STATUS_PORT,
            &argv[0],
            "/control/status",
            None,
        )
        .unwrap_or_else(|e| {
            V::Array(vec![
                V::string(e.code),
                V::String(e.message),
                V::integer(e.exit.into()),
                e.reason.map_or(V::Null, V::string),
                V::Bool(e.may_have_applied),
            ])
        }),
        "rows" => V::Array(cli::machine_rows(&io.doc, &ctx.now).unwrap()),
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
        V::String(out.stderr),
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
fn snapshot(name: &str, paired: bool, age: i128) -> V {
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
