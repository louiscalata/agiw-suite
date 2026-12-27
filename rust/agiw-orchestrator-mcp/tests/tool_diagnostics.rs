mod program_file;
mod tool_checkout;

use agiw_orchestrator_mcp::{
    checkout,
    process::{run_os, Outcome},
};
use std::fs;
use std::path::Path;
use std::time::Duration;
use tool_checkout::FixtureDir;

const BINARIES: [&str; 7] = [
    env!("CARGO_BIN_EXE_tiny-live-once"),
    env!("CARGO_BIN_EXE_tiny-arithmetic-once"),
    env!("CARGO_BIN_EXE_tiny-extraction-once"),
    env!("CARGO_BIN_EXE_free-pool-call"),
    env!("CARGO_BIN_EXE_worker-service"),
    env!("CARGO_BIN_EXE_fleet-local-pilot"),
    env!("CARGO_BIN_EXE_fleet-router-client"),
];

// once_common.py: def parse_args(program, description)
fn help(binary: &Path, home: &Path) -> Outcome {
    let dir = home.as_os_str();
    run_os(
        &[binary.as_os_str().to_owned(), "--help".into()],
        Some(home),
        &[
            ("HOME".into(), dir.to_owned()),
            ("TMPDIR".into(), dir.to_owned()),
            ("PATH".into(), dir.to_owned()),
            (
                "AGIW_FREE_POOL_ROUTING".into(),
                home.join("routing.json").into_os_string(),
            ),
            (
                "AGIW_FREE_POOL_MACHINE".into(),
                home.join("machine.json").into_os_string(),
            ),
            ("COLUMNS".into(), "80".into()),
        ],
        Duration::from_secs(10),
    )
}

#[test]
// fleet_local_pilot.py: def main()
fn detached_executables_report_missing_checkout() {
    let scratch = FixtureDir::new("agiw-detached-");
    let home = scratch.0.canonicalize().unwrap();
    assert!(checkout::find_checkout(&home).is_none());
    for binary in BINARIES {
        let detached = home.join(Path::new(binary).file_name().unwrap());
        program_file::copy_program(binary, &detached).unwrap();
        assert_eq!(
            help(&detached, &home),
            Outcome::Exited {
                code: Some(1),
                stdout: String::new(),
                stderr: "AGIW checkout not found\n".into(),
            },
            "{binary}"
        );
        fs::remove_file(detached).unwrap();
    }
}

#[test]
// once_common.py: def parse_args(program, description)
fn staged_executables_find_checkout_for_help() {
    let home = FixtureDir::new("agiw-help-");
    for binary in BINARIES {
        let program = tool_checkout::program(binary, &[]);
        let output = help(&program.path, &home.0);
        assert!(
            matches!(&output, Outcome::Exited { code: Some(0), stdout, stderr }
            if stdout.starts_with("usage: ") && stderr.is_empty()),
            "{binary} {output:?}"
        );
    }
}
