use super::{num, process, s, Array, Oracle, WAIT};
use agiw_orchestrator_mcp::checkout::find_checkout;
use agiw_orchestrator_mcp::freeze_build_inputs::freeze_inputs;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};

// build.sh: stage_program "$program" "$rust_bin"
fn stage(oracle: &mut Oracle, script: &Path) -> PathBuf {
    let home = oracle.home.canonicalize().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let listed = oracle.ask(&s(script.to_str().unwrap()));
    let Array(layout) = &listed else {
        panic!("expected app layout");
    };
    let [Array(files), Array(programs), folder] = layout.as_slice() else {
        panic!("expected resources, programs and program folder");
    };
    let names: Vec<_> = files.iter().map(|file| file.as_str().unwrap()).collect();
    let resources = home.join("Contents/Resources");
    fs::create_dir(home.join("Contents")).unwrap();
    freeze_inputs(&fs::File::open(repo).unwrap(), &resources, &names).unwrap();
    let bin = home.join(folder.as_str().unwrap());
    fs::create_dir_all(&bin).unwrap();
    let binaries = Path::new(env!("CARGO_BIN_EXE_agiw-monitor"))
        .parent()
        .unwrap();
    for program in programs {
        let name = program.as_str().unwrap();
        fs::copy(binaries.join(name), bin.join(name)).unwrap();
    }
    bin
}

#[test]
// build.sh and package-release.sh: case "$monitor_server" in
fn rust_layout_matches_release() {
    let mut oracle = Oracle::new(include_str!("../monitor_app_layout.pyfragment"));
    assert_eq!(
        oracle.ask(&s("build.sh")),
        oracle.ask(&s("package-release.sh"))
    );
}

#[test]
// build.sh: case "$monitor_server" in
fn layout_follows_temporary_build_script() {
    let mut oracle = Oracle::new(include_str!("../monitor_app_layout.pyfragment"));
    let home = oracle.home.canonicalize().unwrap();
    let script = home.join("build.sh");
    let changed = include_str!("../../../../build.sh")
        .replace("resources+=(pyproject.toml)", "")
        .replace("Contents/Resources/bin", "Contents/Resources/tools")
        .replace(" agiw-status)", " agiw-build-glue)");
    fs::write(&script, changed).unwrap();
    let bin = stage(&mut oracle, &script);
    assert!(!home.join("Contents/Resources/pyproject.toml").exists());
    assert_eq!(bin, home.join("Contents/Resources/tools"));
    assert!(bin.join("agiw-monitor").is_file());
    assert!(bin.join("agiw-build-glue").is_file());
    assert!(!bin.join("agiw-status").exists());
}

#[test]
// server.py: def main()
fn packaged_monitor_requires_both_markers_before_binding() {
    let mut oracle = Oracle::new(include_str!("../monitor_app_layout.pyfragment"));
    let home = oracle.home.canonicalize().unwrap();
    assert_eq!(find_checkout(&home), None);
    let bin = stage(&mut oracle, Path::new("build.sh"));
    let resources = home.join("Contents/Resources");
    let monitor = bin.join("agiw-monitor");
    assert!(monitor.is_file());
    assert!(bin.join("agiw-status").is_file());
    assert_eq!(find_checkout(&bin), Some(resources.as_path()));
    for marker in ["pyproject.toml", "bundle_nisi.py"] {
        fs::copy(resources.join(marker), home.join(marker)).unwrap();
    }
    assert_eq!(find_checkout(&home), Some(home.as_path()));

    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let run = || {
        process::run(
            &[
                monitor.to_str().unwrap().into(),
                "--port".into(),
                port.to_string(),
            ],
            Some(&resources),
            &[
                ("HOME".into(), home.to_str().unwrap().into()),
                ("TMPDIR".into(), home.to_str().unwrap().into()),
            ],
            WAIT,
        )
    };
    let expected = oracle.ask(&num(port.into()));
    let result = run();
    let process::Output::Exited {
        code: Some(1),
        stdout,
        stderr,
    } = result
    else {
        panic!("expected bind failure: {result:?}");
    };
    assert_eq!(Array(vec![num(1), s(stdout), s(stderr)]), expected);

    let check_damage = |marker: &str, wrong_project: bool| {
        let path = resources.join(marker);
        let saved = home.join("saved");
        fs::rename(&path, &saved).unwrap();
        if wrong_project {
            fs::write(&path, "[project]\nname = 'other'\n").unwrap();
        }
        let reason = if wrong_project {
            "pyproject.toml does not identify the agiw project".to_owned()
        } else {
            format!("missing {marker}")
        };
        assert_eq!(
            run(),
            process::Output::Exited {
                code: Some(1),
                stdout: String::new(),
                stderr: format!(
                    "Invalid monitor bundle in {}: {reason}\n",
                    resources.display()
                ),
            },
            "{reason}"
        );
        fs::rename(saved, path).unwrap();
    };
    check_damage("pyproject.toml", true);
    for marker in ["pyproject.toml", "bundle_nisi.py"] {
        check_damage(marker, false);
    }
    for marker in ["pyproject.toml", "bundle_nisi.py"] {
        fs::remove_file(home.join(marker)).unwrap();
    }
    for marker in ["pyproject.toml", "bundle_nisi.py"] {
        check_damage(marker, false);
    }
    assert!(!home
        .join(".local/state/inference-monitor/endpoint.json")
        .try_exists()
        .unwrap());
}
