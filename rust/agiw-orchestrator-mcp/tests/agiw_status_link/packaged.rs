use super::suite_oracle::Oracle;
use agiw_orchestrator_mcp::{json::Value, process};
use std::path::Path;
use std::time::Duration;
use Value::{Array, Bool, Null};

// agiw_status.py: def main(argv=None)
fn check_programs(directory: &Path) {
    for name in ["agiw-status", "agiw-monitor", "agiw-orchestrator"] {
        let path = directory.join(name);
        super::check(
            &std::fs::read(&path).unwrap(),
            matches!(name, "agiw-status" | "agiw-monitor"),
            path.to_str().unwrap(),
        );
    }
    check_monitor(&directory.join("agiw-monitor"));
    let binary = directory.join("agiw-status");
    let mut oracle = Oracle::new(include_str!("../agiw_status_output.pyfragment"));
    for fd in 0..=2 {
        for arg in ["--help", "--bad", "--json"] {
            let request = Array(vec![
                Value::string(binary.to_str().unwrap()),
                Array(vec![Value::string(arg)]),
                Value::string(if fd == 1 { "closed" } else { "ok" }),
                Value::string(if fd == 2 { "closed" } else { "ok" }),
                Null,
                Bool(fd == 0),
            ]);
            let result = oracle.ask(&request);
            assert!(
                matches!(&result, Array(pair) if pair.first() == Some(&Bool(true))),
                "{binary:?} {arg} fd {fd} closed: {result:?}"
            );
        }
    }
}

// server.py: def main()
fn check_monitor(binary: &Path) {
    let mut oracle = Oracle::new(include_str!("../server_stdin.pyfragment"));
    for (mode, args) in [
        ("detached-stdin", &["--parent-pid", "parent"][..]),
        ("stdout", &["--help"]),
        ("stderr", &["--bad"]),
    ] {
        let result = oracle.ask(&Array(vec![
            Value::string(binary.to_str().unwrap()),
            Value::string(mode),
            Array(args.iter().copied().map(Value::string).collect()),
        ]));
        let Array(pair) = &result else { unreachable!() };
        assert_eq!(pair[0], pair[1], "{binary:?} {mode}: Python vs Rust");
    }
}

#[test]
// agiw_status.py: def main(argv=None)
fn mac_app_release_records_closed_descriptors() {
    let mut scripts = Oracle::new(include_str!("../agiw_status_link.pyfragment"));
    let build = Value::string("build.sh");
    let settings = scripts.ask(&build);
    assert_eq!(settings, scripts.ask(&Value::string("package-release.sh")));
    drop(scripts);
    let Array(settings) = &settings else {
        panic!("expected Mac build settings");
    };
    let target = settings[0].as_str().unwrap();
    let deployment = settings[1].as_str().unwrap();
    let mut frozen = Oracle::new(include_str!("../frozen_cargo.pyfragment"));
    let layout = frozen.ask(&build);
    let Array(layout) = &layout else {
        panic!("expected frozen crate");
    };
    let home = frozen.home.canonicalize().unwrap();
    let inputs = home.join("inputs");
    let cwd = inputs.join(layout[0].as_str().unwrap());
    assert!(cwd.starts_with(&inputs));
    let stage = home.join("stage");
    let output = stage.join("cargo-target");
    let flags = settings[2]
        .as_str()
        .unwrap()
        .replace("${input_dir}", inputs.to_str().unwrap())
        .replace("${stage_dir}", stage.to_str().unwrap())
        .replace("${HOME}", home.to_str().unwrap());
    assert!(!flags.contains('$'));
    let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
    let mut env = vec![
        ("HOME".into(), home.display().to_string()),
        ("TMPDIR".into(), home.display().to_string()),
        ("PATH".into(), std::env::var("PATH").unwrap()),
        ("RUSTC".into(), rustc.display().to_string()),
        ("CARGO_BUILD_JOBS".into(), "2".into()),
        ("CARGO_TARGET_DIR".into(), output.display().to_string()),
        ("MACOSX_DEPLOYMENT_TARGET".into(), deployment.into()),
        ("CARGO_ENCODED_RUSTFLAGS".into(), flags),
    ];
    for name in ["SDKROOT", "DYLD_FALLBACK_LIBRARY_PATH"] {
        if let Ok(value) = std::env::var(name) {
            env.push((name.into(), value));
        }
    }
    let args = [
        env!("CARGO"),
        "build",
        "--release",
        "--locked",
        "--offline",
        "--target",
        target,
        "--bin",
        "agiw-status",
        "--bin",
        "agiw-monitor",
        "--bin",
        "agiw-orchestrator",
    ]
    .map(String::from);
    let result = process::run(&args, Some(&cwd), &env, Duration::from_secs(240));
    if let process::Output::Exited { code, stderr, .. } = &result {
        assert_eq!(*code, Some(0), "{stderr}");
    } else {
        panic!("Mac app build failed: {result:?}");
    }
    check_programs(&output.join(target).join("release"));
}
