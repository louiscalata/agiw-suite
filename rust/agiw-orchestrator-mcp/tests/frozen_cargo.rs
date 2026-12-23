pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, process};
use std::path::Path;
use std::time::Duration;
use suite_oracle::Oracle;
use Value::Array;

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn cargo_checks_frozen_programs_in_both_server_modes() {
    for script in ["build.sh", "package-release.sh"] {
        let request = Value::string(script);
        let layout = Oracle::new(include_str!("monitor_app_layout.pyfragment")).ask(&request);
        let mut frozen = Oracle::new(include_str!("frozen_cargo.pyfragment"));
        let build = frozen.ask(&request);
        let (Array(layout), Array(build)) = (&layout, &build) else {
            panic!("expected build settings for {script}");
        };
        let ([_, Array(programs), _], [directory, Array(base)]) =
            (layout.as_slice(), build.as_slice())
        else {
            panic!("expected program lists for {script}");
        };
        let home = frozen.home.canonicalize().unwrap();
        let inputs = home.join("inputs");
        let cwd = inputs.join(directory.as_str().unwrap());
        assert!(cwd.starts_with(&inputs));
        let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
        let target = home.join("target");
        let env = [
            ("HOME".into(), home.display().to_string()),
            ("TMPDIR".into(), home.display().to_string()),
            ("PATH".into(), std::env::var("PATH").unwrap()),
            ("RUSTC".into(), rustc.display().to_string()),
            ("CARGO_BUILD_JOBS".into(), "2".into()),
            ("CARGO_TARGET_DIR".into(), target.display().to_string()),
            ("MACOSX_DEPLOYMENT_TARGET".into(), "13.0".into()),
        ];
        let mut args = [env!("CARGO"), "check", "--release", "--locked", "--offline"]
            .map(String::from)
            .to_vec();
        if cfg!(target_os = "macos") {
            args.extend(["--target".into(), "aarch64-apple-darwin".into()]);
        }
        args.extend(["--manifest-path".into(), "Cargo.toml".into()]);
        args.extend(base.iter().map(|arg| arg.as_str().unwrap().to_owned()));
        for mode in ["python", "rust"] {
            if mode == "rust" {
                for name in programs {
                    args.extend(["--bin".into(), name.as_str().unwrap().to_owned()]);
                }
            }
            let result = process::run(&args, Some(&cwd), &env, Duration::from_secs(120));
            assert!(
                matches!(&result, process::Output::Exited { code: Some(0), .. }),
                "{script} MONITOR_SERVER={mode}: {result:?}"
            );
        }
    }
}
