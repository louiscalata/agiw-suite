use super::{
    __main__, compare, context, fuzz, isolated, json, remaining, snapshot, strings, words, Fixture,
    Oracle, V,
};
use crate::cli_support::fuzz_support::soup;
use std::fs;
use std::io::Write;
use std::path::Path;

#[test]
// agiw/cli.py: def cmd_doctor(args, out, manager)
fn doctor_denied_before_probes() {
    compare_main(|_| vec![("doctor", "doctor_denied", V::Null)]);
}

#[test]
// agiw/cli.py: def cmd_doctor(args, out, manager)
fn doctor_vanished_before_probes() {
    compare_main(|_| vec![("doctor", "doctor_vanished", V::Null)]);
}

#[test]
// CPython 3.13, Lib/argparse.py: def _print_message(self, message, file=None)
fn parser_writer_errors() {
    let mut oracle = Oracle::new(include_str!("../cli.pyfragment"));
    let (mut rng, n) = fuzz(0xab105, 24);
    for (mode, command) in [
        ("writer", "--help"),
        ("writer", "--version"),
        ("writer", "service --help"),
        ("writer_err", ""),
        ("writer_err", "service"),
        ("writer_err", "serve --host other"),
    ] {
        for i in 0..3 + n {
            let failure = if i < 3 { i } else { rng.below(3) };
            let width = if i < 3 { 80 } else { 1 + rng.below(140) };
            compare(
                &mut oracle,
                mode,
                &words(command),
                "mac",
                "forbid",
                V::integer(failure as i128),
                width,
            );
        }
    }
    oracle.finish();
}

#[test]
// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn deleted_cwd_state_dir() {
    compare_main(|_| {
        vec![
            ("doctor", "deleted_cwd", V::Null),
            ("service install", "deleted_cwd", V::Null),
            ("uninstall --purge-keys", "deleted_cwd", V::Null),
            ("uninstall --purge-keys --yes", "deleted_cwd", V::Null),
            ("serve", "deleted_cwd", V::Null),
            ("doctor", "deleted_cwd_tilde", V::Null),
            ("doctor", "deleted_cwd_absolute", V::Null),
        ]
    });
}

#[test]
// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn main_exception_classes() {
    compare_main(|_| {
        vec![
            ("service status", "runner_decode", V::Null),
            ("service status", "runner_subprocess", V::Null),
            ("service status", "runner_called", V::Null),
            ("service status", "runner_timeout", V::Null),
            ("service status", "runner_os", V::Null),
            ("service status", "runner_unsupported", V::Null),
            ("service status", "runner_csv", V::Null),
            ("service status", "windows_cli", V::Null),
            ("service status", "windows_unreachable", V::Null),
            ("peers", "control_subprocess", V::Null),
        ]
    });
}

#[test]
// agiw/cli.py: def control(state_dir, port, method, path, body=None)
fn large_status_port_reaches_control() {
    compare_main(|_| {
        vec![
            (
                "--status-port 9223372036854775808 status",
                "denied",
                V::Null,
            ),
            (
                "--status-port -9223372036854775809 unpair peer",
                "refused",
                V::Null,
            ),
        ]
    });
}

#[test]
// agiw/cli.py: def cmd_doctor(args, out, manager)
fn probes_keep_large_ports() {
    compare_main(|_| {
        vec![
            ("--status-port 9223372036854775808 doctor --beacon-port -9223372036854775809", "", V::Null),
            ("--status-port 10000000000000000000000000000000000000000 uninstall --purge-keys --yes", "occupied", V::Null),
        ]
    });
}

#[test]
// agiw/cli.py: def cmd_accept(args, out, read_pin)
fn accept_peer_field() {
    compare_main(|_| {
        vec![
            ("accept", "refused", V::Null),
            ("accept", "", V::object(vec![])),
            ("accept", "", V::object(vec![("peer", V::Null)])),
        ]
    });
}

#[test]
// agiw/cli.py: def cmd_peers(args, out)
fn peers_self_field() {
    compare_main(|_| {
        vec![
            ("peers", "", V::object(vec![("self", V::Null)])),
            ("peers --json", "", V::object(vec![("self", V::Null)])),
            ("peers", "", V::object(vec![])),
            ("peers", "", V::object(vec![("self", V::Array(vec![]))])),
        ]
    });
}

#[test]
// agiw/cli.py: def cmd_peers(args, out)
fn peers_nonobject_row() {
    compare_main(|_| {
        let mut doc = snapshot("peer", true, 0);
        doc.set("peers", V::Array(vec![V::string("x")]));
        let mut mixed = doc.clone();
        mixed.set("peers", V::Array(vec![V::object(vec![]), V::Null]));
        vec![
            ("peers", "", doc.clone()),
            ("peers --json", "", doc),
            ("peers", "", mixed),
        ]
    });
}

#[test]
// agiw/cli.py: def cmd_status(args, out)
fn process_home_redaction() {
    compare_main(|home| {
        let (mut rng, n) = fuzz(0xab106, 8);
        let mut cases = Vec::new();
        for i in 0..=n {
            let suffix = if i == 0 {
                "fixture".into()
            } else {
                soup(&mut rng, 5)
            };
            let text = format!("{home}/{suffix} {home}/manager/{suffix}");
            cases.push(("status", "home_status", snapshot(&text, true, 30)));
            cases.push(("peers", "home_error", V::string(text)));
        }
        cases
    });
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn compare_main(cases: impl FnOnce(&str) -> Vec<(&'static str, &'static str, V)>) {
    if let Some(case) = isolated::input() {
        run_main_fixture(case);
        return;
    }
    let mut oracle = Oracle::new(include_str!("../cli.pyfragment"));
    let home = oracle.home.display().to_string();
    for (command, scenario, doc) in cases(&home) {
        let state = match scenario {
            "deleted_cwd" => "state".into(),
            "deleted_cwd_tilde" => "~/state".into(),
            _ => oracle.home.join("state").display().to_string(),
        };
        let mut argv = vec!["--state-dir".into(), state];
        argv.extend(words(command));
        let request = V::Array(vec![
            V::string("raises"),
            strings(&argv),
            V::string(if scenario.starts_with("windows_") {
                "windows"
            } else {
                "mac"
            }),
            V::string(scenario),
            doc,
            V::string("80"),
        ]);
        if scenario.starts_with("doctor_") {
            super::setup(&oracle.home, scenario);
        }
        let V::Array(expected) = &mut oracle.ask(&request) else {
            panic!("expected reply")
        };
        let exception = matches!(&expected[0], V::Array(e) if e[0] != V::string("AttributeError"))
            .then(|| std::mem::replace(&mut expected[0], V::Null));
        if scenario.starts_with("doctor_") {
            super::setup(&oracle.home, scenario);
        }
        isolated::run(&oracle.home, &home, &request, exception.as_ref());
        let path = oracle.home.join("output.json");
        let actual = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            actual,
            json::dumps(
                &V::Array(std::mem::take(expected)),
                json::DUMPS_COMPACT_SORTED
            ),
            "{request:?}"
        );
    }
    oracle.finish();
}

struct MainTrace<'a> {
    io: Fixture<'a>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    result: V,
}

impl Drop for MainTrace<'_> {
    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn drop(&mut self) {
        if self.io.scenario.starts_with("deleted_cwd") {
            std::env::set_current_dir(self.io.home).unwrap();
        }
        let state = Path::new("state");
        let result = V::Array(vec![
            self.result.clone(),
            V::string(std::str::from_utf8(&self.stdout).unwrap()),
            V::string(std::str::from_utf8(&self.stderr).unwrap()),
            V::Array(self.io.calls.take()),
            remaining(state),
            V::Bool(state.exists()),
            V::Bool(Path::new("state.agiw-lock").exists()),
        ]);
        let mut file = fs::File::create_new("output.json").unwrap();
        file.write_all(json::dumps(&result, json::DUMPS_COMPACT_SORTED).as_bytes())
            .unwrap();
    }
}

// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn run_main_fixture(case: V) {
    let V::Array(fields) = &case else {
        panic!("expected case")
    };
    let [_, V::Array(args), V::String(kind), V::String(scenario), doc, V::String(width)] =
        fields.as_slice()
    else {
        panic!("expected CLI request")
    };
    let argv: Vec<_> = args
        .iter()
        .map(|v| match v {
            V::String(s) => s.as_str().unwrap().to_owned(),
            _ => panic!("expected argument"),
        })
        .collect();
    let mut home = std::env::current_dir().unwrap();
    if scenario.starts_with("home_") {
        home.push("manager");
    }
    let mut ctx = context(&home, kind.as_str().unwrap(), width.as_str().unwrap());
    if scenario.as_str().unwrap().starts_with("doctor_") {
        ctx.platform = "darwin";
    }
    let mut trace = MainTrace {
        io: Fixture {
            home: &home,
            scenario: scenario.as_str().unwrap(),
            doc: doc.clone(),
            calls: Default::default(),
        },
        stdout: vec![],
        stderr: vec![],
        result: V::Null,
    };
    if scenario.starts_with("deleted_cwd") {
        let gone = home.join("gone");
        fs::create_dir(&gone).unwrap();
        std::env::set_current_dir(&gone).unwrap();
        fs::remove_dir(gone).unwrap();
    }
    trace.result = match __main__::main(
        &argv,
        &ctx,
        &mut trace.io,
        &mut trace.stdout,
        &mut trace.stderr,
    ) {
        Ok(code) => V::integer(code.into()),
        Err(e) => {
            assert_eq!(e.code, "ATTRIBUTEERROR");
            V::Array(vec![V::string("AttributeError"), V::string(e.message)])
        }
    };
}
