mod fixture_dir;
pub mod suite_oracle;

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::pc_tunnel::{self, Stop};
use agiw_orchestrator_mcp::process::{run_os, Outcome};
use fixture_dir::FixtureDir;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::process::Child;
use std::time::Duration;
use suite_oracle::{corpus, oracle_io, Oracle};

const ORACLE: &str = include_str!("pc_tunnel_spawn.pyfragment");
const CONFIG: &str = r#"{"user":"fixture","host":"127.0.0.1","identityFile":"/unused","forwards":[{"name":"test","localPort":1,"remotePort":2}]}"#;

#[test]
// pc_tunnel.py: def main(argv=None)
fn failed_program_search_matches_python() {
    let home = FixtureDir::new("tunnel-spawn-");
    let dir = &home.0;
    fs::write(dir.join("config.json"), CONFIG).unwrap();
    fs::create_dir(dir.join("missing")).unwrap();
    fs::create_dir(dir.join("nonexec")).unwrap();
    let nonexec = dir.join("nonexec/ssh");
    fs::write(&nonexec, []).unwrap();
    fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir_all(dir.join("directory/ssh")).unwrap();
    fs::write(dir.join("file"), []).unwrap();
    let python = [
        oracle_io::python().into_os_string(),
        "-IB".into(),
        "-c".into(),
        ORACLE.into(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/../..").into(),
        "cli".into(),
    ];
    for path in [
        "missing",
        "nonexec",
        "directory",
        "file",
        "nonexec:missing",
        "missing:file",
    ] {
        let env = [
            ("HOME".into(), dir.as_os_str().to_owned()),
            ("TMPDIR".into(), dir.as_os_str().to_owned()),
            ("AGIW_PC_SSH_CONFIG".into(), "config.json".into()),
            ("PATH".into(), path.into()),
        ];
        let run = |argv: &[_]| run_os(argv, Some(dir), &env, Duration::from_secs(12));
        let expected = run(&python);
        assert!(
            matches!(&expected, Outcome::Exited { code: Some(1), stdout, stderr }
            if stdout.is_empty() && stderr.ends_with(": 'ssh'\n")),
            "{path}: {expected:?}"
        );
        assert_eq!(
            run(&[env!("CARGO_BIN_EXE_pc-tunnel").into()]),
            expected,
            "{path}"
        );
    }
}

#[test]
// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
fn injected_spawn_errors_match_python() {
    let mut oracle = Oracle::new(ORACLE);
    let config = pc_tunnel::config_from_bytes(Some(CONFIG.as_bytes()), &Value::Object(vec![]));
    let (mut rng, count) = corpus(128);
    for errno in (1..=133).chain((0..count).map(|_| rng.next_u64() as i32)) {
        let expected = oracle.ask(&Value::Array(vec![
            config.clone(),
            Value::integer(errno.into()),
        ]));
        let (class, message) = pc_tunnel::try_supervise(&config, &Stop::default(), |_| {
            Err::<Child, _>(io::Error::from_raw_os_error(errno))
        })
        .unwrap_err();
        assert_eq!(
            Value::Array(vec![Value::string(class), Value::string(message)]),
            expected,
            "errno {errno}"
        );
    }
}
