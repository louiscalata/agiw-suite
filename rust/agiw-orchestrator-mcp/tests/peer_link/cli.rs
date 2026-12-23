use super::fuzz_support::soup;
use super::{fuzz, oracle, outcome, Temp};
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::peer_link::{
    cli::{self, Defaults, Provider, RunArgs, Runtime},
    Error,
};
use agiw_orchestrator_mcp::py_int::PyInt;
use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
use std::path::Path;
use Value::{Array, Bool, Null};

const SCRIPT: &str = include_str!("../peer_link_cli.pyfragment");

struct Fixture {
    status: u16,
    response: Value,
    trace: Vec<Value>,
}

impl Runtime for Fixture {
    // peer_link.py: def _cmd_run(args, parser)
    fn run(
        &mut self,
        args: &RunArgs,
        started: &mut dyn FnMut(&str, &str, u16, u16, usize),
    ) -> Result<(), Error> {
        let provider = match &args.provider {
            Provider::File(path) => Array(vec![s("file"), s(path.to_str().unwrap())]),
            Provider::LmStudio(base) => Array(vec![s("lmstudio"), s(base), s(&args.host)]),
            Provider::Linux => Array(vec![s("linux")]),
        };
        self.trace.push(Array(vec![
            s("link"),
            s(fsdecode(args.state_dir.as_os_str())),
            s(&args.host),
            s(&args.name),
            provider,
            Value::Integer(args.status_port.lexeme()),
            Value::Integer(args.beacon_port.lexeme()),
        ]));
        self.trace.push(Array(vec![
            s("snapshot"),
            s(fsdecode(args.state_dir.join("peers.json").as_os_str())),
        ]));
        self.trace.push(Array(vec![s("start")]));
        started(&args.name, "fixture-node", 42000, 42001, 2);
        self.trace.push(Array(vec![s("wait"), num(3600)]));
        self.trace.push(Array(vec![s("stop")]));
        Ok(())
    }

    // peer_link.py: def _control(state_dir, port, method, path, body=None)
    fn control(
        &mut self,
        state_dir: &Path,
        port: &PyInt,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), Error> {
        self.trace.push(Array(vec![
            s("request"),
            s(fsdecode(state_dir.as_os_str())),
            Value::Integer(port.lexeme()),
            s(method),
            s(path),
            body.cloned().unwrap_or(Null),
        ]));
        Ok((self.status, self.response.clone()))
    }

    // peer_link.py: def _cmd_accept(args)
    fn getpass(&mut self, prompt: &str) -> Result<String, Error> {
        self.trace.push(Array(vec![s("prompt"), s(prompt)]));
        Ok("\u{1c} 404040 \r".into())
    }
}

struct Cases {
    home: Temp,
    input: Vec<Value>,
    expected: Vec<Value>,
}

impl Cases {
    // peer_link.py: def main(argv=None)
    fn add(
        &mut self,
        args: Option<&[&str]>,
        width: &str,
        host: &str,
        status: u16,
        response: Value,
    ) {
        let defaults = Defaults {
            state_dir: self.home.0.clone(),
            host: host.into(),
            hostname: "fixture.example".into(),
        };
        let mut fixture = Fixture {
            status,
            response,
            trace: Vec::new(),
        };
        let (argv, result) = if let Some(args) = args {
            let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let result = cli::main(&argv, Some(width), &defaults, &mut fixture)
                .map(|(code, out, err)| Array(vec![num(usize::from(code)), s(&out), s(&err)]));
            (Array(argv.into_iter().map(Value::string).collect()), result)
        } else {
            let result = cli::control(
                &mut fixture,
                &self.home.0,
                &PyInt::from_i128(0),
                "GET",
                "/control/peers",
                None,
            );
            (Null, result)
        };
        self.input.push(Array(vec![
            argv,
            s(width),
            s(host),
            num(usize::from(status)),
            fixture.response,
        ]));
        self.expected
            .push(Array(vec![outcome(result), Array(fixture.trace)]));
    }

    // peer_link.py: def main(argv=None)
    fn check(self) {
        let actual = oracle(SCRIPT, &self.input, &self.home.0);
        for (i, (got, want)) in actual.iter().zip(self.expected).enumerate() {
            assert_eq!(got, &want, "peer CLI case {i} {:?}", self.input[i]);
        }
    }
}

// peer_link.py: def main(argv=None)
fn cases() -> Cases {
    Cases {
        home: Temp::new(),
        input: Vec::new(),
        expected: Vec::new(),
    }
}

#[test]
// peer_link.py: def _build_parser()
fn arguments_and_help() {
    let mut suite = cases();
    let mut invalid: Vec<Vec<&str>> = vec![
        vec![],
        vec!["--help"],
        vec!["--s"],
        vec!["--status-port", "bad"],
        vec!["unsupported"],
        vec!["run", "--help"],
        vec!["run", "--host", "other"],
        vec!["run", "--host", "windows"],
        vec![
            "--status=0",
            "run",
            "--lmstudio",
            "base",
            "--status-file",
            "file",
        ],
        vec!["run", "--stat=x", "--lm=y"],
        vec!["run", "--status-file"],
        vec!["run", "--beacon-port=no"],
        vec!["run", "--h"],
        vec!["run", "--help=x"],
        vec!["run", "--unknown"],
        vec!["run", "--"],
        vec!["peers", "--help"],
        vec!["peers", "extra"],
        vec!["invite", "--help"],
        vec!["invite"],
        vec!["accept", "--help"],
        vec!["accept", "a", "b"],
        vec!["unpair", "--help"],
        vec!["unpair"],
        vec!["invite", "--bad"],
        vec!["--state-dir"],
    ];
    invalid.push(vec![
        "run",
        "--status-file",
        "x",
        "--lmstudio",
        "y",
        "--help",
    ]);
    for width in ["24", "48", "80", "144"] {
        for argv in &invalid {
            suite.add(Some(argv), width, "mac", 200, Null);
        }
    }
    suite.check();
}

#[test]
// peer_link.py: def _build_parser()
fn end_of_options_for_peer_arguments() {
    let mut suite = cases();
    for (command, key) in [
        ("unpair", "unpaired"),
        ("accept", "peer"),
        ("invite", "pin"),
    ] {
        for argv in [
            vec![command, "--", "accept", "--"],
            vec![command, "accept", "--"],
            vec![command, "--", "--"],
            vec![command, "--"],
        ] {
            let response = Value::object(vec![(key, s("node")), ("say", s("fixture"))]);
            suite.add(Some(&argv), "80", "mac", 200, response);
        }
    }
    suite.check();
}

#[test]
// peer_link.py: def _build_parser()
fn end_of_options_after_run_name() {
    let mut suite = cases();
    suite.add(
        Some(&["run", "--name", "accept", "--"]),
        "80",
        "mac",
        200,
        Null,
    );
    suite.add(Some(&["run", "--name", "accept"]), "80", "mac", 200, Null);
    suite.check();
}

#[test]
// peer_link.py: def _cmd_run(args, parser)
fn run_dispatch() {
    let mut suite = cases();
    let (mut rng, count) = fuzz();
    for argv in [
        vec!["run"],
        vec!["run", "--host", "linux"],
        vec!["run", "--host", "windows", "--status-file", "snapshot"],
        vec!["run", "--host", "windows", "--lmstudio", "fixture"],
        vec!["run", "--host", "mac", "--lmstudio="],
        vec!["run", "--host", "linux", "--lmstudio="],
        vec!["--status-port", "0", "run", "--beacon-port", "0"],
        vec!["--state-dir", "state//./", "run", "--status-file="],
    ] {
        suite.add(Some(&argv), "80", "mac", 200, Null);
    }
    for _ in 0..count {
        let name = format!("--name={}", soup(&mut rng, 7));
        let port = rng.next_u64().to_string();
        let beacon = rng.below(65536).to_string();
        let source = rng.choice(&[
            "--status-file=fixture/./data",
            "--lmstudio=test",
            "--stat=reports",
        ]);
        let host = rng.choice(&["mac", "linux", "windows"]);
        suite.add(
            Some(&["--status-p", &port, "run", &name, source, "--b", &beacon]),
            "80",
            host,
            200,
            Null,
        );
    }
    suite.check();
}

#[test]
// peer_link.py: def _control(state_dir, port, method, path, body=None)
fn control_commands() {
    let mut suite = cases();
    let (mut rng, count) = fuzz();
    let mark = s([0xd800]
        .into_iter()
        .collect::<agiw_orchestrator_mcp::json::PyStr>());
    for args in [None, Some(["peers"].as_slice())] {
        suite.add(
            args,
            "80",
            "mac",
            409,
            Value::object(vec![("error", mark.clone())]),
        );
    }
    suite.add(
        Some(&["peers"]),
        "80",
        "mac",
        200,
        Value::object(vec![(
            "peers",
            Array(vec![Value::object(vec![
                ("state", mark.clone()),
                ("name", mark.clone()),
                ("host", mark.clone()),
                ("node", mark.clone()),
                ("inviteWaiting", Bool(false)),
            ])]),
        )]),
    );
    suite.add(
        Some(&["invite", "peer"]),
        "80",
        "mac",
        200,
        Value::object(vec![("pin", mark.clone()), ("say", mark.clone())]),
    );
    suite.add(
        Some(&["accept"]),
        "80",
        "mac",
        200,
        Value::object(vec![("peer", mark.clone())]),
    );
    for key in ["unpaired", "cancelled"] {
        suite.add(
            Some(&["unpair", "peer"]),
            "80",
            "mac",
            200,
            Value::object(vec![(key, mark.clone())]),
        );
    }
    for (status, doc) in [
        (200, Value::object(vec![])),
        (500, Null),
        (403, Value::object(vec![("error", s("denied"))])),
        (409, Value::object(vec![("error", s(""))])),
    ] {
        suite.add(None, "80", "mac", status, doc);
    }
    suite.add(
        Some(&["accept", "--"]),
        "80",
        "mac",
        200,
        Value::object(vec![("peer", s("fixture"))]),
    );
    suite.add(
        Some(&["peers"]),
        "80",
        "mac",
        200,
        Value::object(vec![("peers", Array(vec![]))]),
    );
    suite.add(Some(&["peers"]), "80", "mac", 200, Null);
    suite.add(Some(&["peers"]), "80", "mac", 200, Value::object(vec![]));
    suite.add(Some(&["unpair", "unknown"]), "80", "mac", 404, Null);
    suite.add(
        Some(&["invite", "unknown"]),
        "80",
        "mac",
        403,
        Value::object(vec![("error", s("not found"))]),
    );
    for i in 0..count + 2 {
        let name = if i < 2 {
            String::from("fixture")
        } else {
            soup(&mut rng, 6)
        };
        let doc = Value::object(vec![(
            "peers",
            Array(vec![Value::object(vec![
                ("state", s("paired")),
                ("name", s(&name)),
                ("host", Null),
                ("node", s("fixture-id")),
                ("inviteWaiting", Bool(i % 2 == 0)),
            ])]),
        )]);
        suite.add(Some(&["peers"]), "80", "mac", 200, doc);
        suite.add(
            Some(&["invite", "--", &name]),
            "80",
            "mac",
            200,
            Value::object(vec![("pin", s("404040")), ("say", s(&name))]),
        );
        let args = if i % 2 == 0 {
            vec!["accept"]
        } else {
            vec!["accept", "--", &name]
        };
        suite.add(
            Some(&args),
            "80",
            "mac",
            200,
            Value::object(vec![("peer", s(&name))]),
        );
        let key = if i % 2 == 0 { "unpaired" } else { "cancelled" };
        suite.add(
            Some(&["unpair", "--", &name]),
            "80",
            "mac",
            200,
            Value::object(vec![(key, s(&name))]),
        );
    }
    suite.check();
}

#[test]
// peer_link.py: def _build_parser()
fn surrogateescape_default_state_directory() {
    let (mut rng, count) = fuzz();
    let mut suite = cases();
    for i in 0..count + 2 {
        let mut name = agiw_orchestrator_mcp::json::PyStr::from("state-");
        name.push_codepoint(match i {
            0 => 0xdc80,
            1 => 0xdcff,
            _ => 0xdc80 + rng.below(128) as u32,
        });
        let defaults = Defaults {
            state_dir: suite.home.0.join(fsencode(&name).unwrap()),
            host: "mac".into(),
            hostname: "fixture.example".into(),
        };
        let mut fixture = Fixture {
            status: 200,
            response: Value::object(vec![("peers", Array(vec![]))]),
            trace: Vec::new(),
        };
        let command = if i % 2 == 0 { "run" } else { "peers" };
        let result = cli::main(&[command.into()], Some("80"), &defaults, &mut fixture)
            .map(|(code, out, err)| Array(vec![num(usize::from(code)), s(out), s(err)]));
        suite.input.push(Array(vec![
            Array(vec![s(command)]),
            s("80"),
            s("mac"),
            num(200),
            fixture.response,
            s(name),
        ]));
        suite
            .expected
            .push(Array(vec![outcome(result), Array(fixture.trace)]));
    }
    suite.check();
}
