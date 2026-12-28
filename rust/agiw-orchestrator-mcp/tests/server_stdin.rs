mod checkout_bin;
mod program_file;
pub mod suite_oracle;

use agiw_orchestrator_mcp::argparse::Parsed;
use agiw_orchestrator_mcp::json::Value::{self, Array};
use agiw_orchestrator_mcp::server::cli::{check_native_stdin, native_capability_with_tail};
use std::net::{Ipv4Addr, TcpListener};
use suite_oracle::{corpus, Oracle};

const SCRIPT: &str = include_str!("server_stdin.pyfragment");

// server.py: def main()
fn compare(oracle: &mut Oracle, binary: &std::path::Path, mode: &str, args: &[&str]) {
    let result = oracle.ask(&Array(vec![
        Value::string(binary.to_str().unwrap()),
        Value::string(mode),
        Array(args.iter().copied().map(Value::string).collect()),
    ]));
    let Array(pair) = &result else { unreachable!() };
    assert_eq!(pair[0], pair[1], "{mode} {args:?}: Python vs Rust");
}

#[test]
// server.py: def read_native_capability(parent_pid, stream=None)
fn closed_stdin() {
    if std::env::var_os("AGIW_STDIN_CHILD").is_some()
        && std::env::args_os().any(|arg| arg == "--exact")
    {
        let parent = agiw_posix_sys::getppid();
        let stdin = std::io::stdin().lock();
        assert_eq!(check_native_stdin(0, &stdin).unwrap(), None);
        assert_eq!(check_native_stdin(-1, &stdin).unwrap(), None);
        let answer = match check_native_stdin(parent, &stdin).unwrap() {
            Some(Parsed::Exit {
                code: 1,
                stdout,
                stderr,
            }) if stdout.is_empty() => stderr.lines().last().unwrap().to_owned(),
            Some(other) => panic!("unexpected exit: {other:?}"),
            None => match native_capability_with_tail(parent, stdin).unwrap().0 {
                Some(_) => "present".to_owned(),
                None => "None".to_owned(),
            },
        };
        let home = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(
            home,
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        std::fs::write(home.join("answer"), answer).unwrap();
        return;
    }
    let mut oracle = Oracle::new(SCRIPT);
    let binary = std::env::current_exe().unwrap();
    let (mut rng, cases) = corpus(4);
    for size in [64, 0, 65]
        .into_iter()
        .chain((0..cases).map(|_| rng.below(70)))
    {
        compare(&mut oracle, &binary, "read", &[&size.to_string()]);
    }
    compare(&mut oracle, &binary, "read", &["closed"]);
}

#[test]
// server.py: def main()
fn monitor_rejects_closed_stdin_before_opening_services() {
    let mut oracle = Oracle::new(SCRIPT);
    let home = oracle.home.canonicalize().unwrap();
    assert!(agiw_orchestrator_mcp::checkout::find_checkout(&home).is_none());
    let binary = home.join("agiw-monitor");
    program_file::copy_program(env!("CARGO_BIN_EXE_agiw-monitor"), &binary).unwrap();
    for mode in ["detached-stdin", "detached-stdin-stderr"] {
        compare(&mut oracle, &binary, mode, &["--parent-pid", "parent"]);
    }
}

#[test]
// server.py: def main()
fn closed_stdout_help() {
    let mut oracle = Oracle::new(SCRIPT);
    let binary = checkout_bin::binary("agiw-monitor");
    compare(&mut oracle, binary.path(), "stdout", &["--help"]);
}

#[test]
// server.py: def main()
fn closed_stderr_usage() {
    let mut oracle = Oracle::new(SCRIPT);
    let binary = checkout_bin::binary("agiw-monitor");
    compare(&mut oracle, binary.path(), "stderr", &["--bad"]);
}

#[test]
// server.py: def main()
fn monitor_with_held_port() {
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    let mut oracle = Oracle::new(SCRIPT);
    let binary = checkout_bin::binary("agiw-monitor");
    for mode in ["stdin", "eof", "valid", "stdout", "stderr", "stdin-stderr"] {
        compare(
            &mut oracle,
            binary.path(),
            mode,
            &["--port", &port, "--parent-pid", "parent"],
        );
    }
    for pid in ["0", "-1"] {
        compare(
            &mut oracle,
            binary.path(),
            "stdin",
            &["--port", &port, "--parent-pid", pid],
        );
    }
}
