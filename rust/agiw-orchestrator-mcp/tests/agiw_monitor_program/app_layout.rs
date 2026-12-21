use super::{num, process, s, Array, Oracle, WAIT};
use agiw_orchestrator_mcp::checkout::find_checkout;
use agiw_orchestrator_mcp::freeze_build_inputs::freeze_inputs;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;

#[test]
// server.py: def main()
fn packaged_monitor_requires_both_markers_before_binding() {
    let mut oracle = Oracle::new(include_str!("../monitor_app_layout.pyfragment"));
    let home = oracle.home.canonicalize().unwrap();
    assert_eq!(find_checkout(&home), None);
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let listed = oracle.ask(&s("resources"));
    let Array(files) = &listed else {
        panic!("expected release resources");
    };
    let mut names: Vec<_> = files.iter().map(|file| file.as_str().unwrap()).collect();
    names.push("pyproject.toml");
    let resources = home.join("Contents/Resources");
    fs::create_dir(home.join("Contents")).unwrap();
    freeze_inputs(&fs::File::open(repo).unwrap(), &resources, &names).unwrap();
    let bin = resources.join("bin");
    fs::create_dir(&bin).unwrap();
    let monitor = bin.join("agiw-monitor");
    fs::copy(env!("CARGO_BIN_EXE_agiw-monitor"), &monitor).unwrap();
    assert_eq!(find_checkout(&bin), Some(resources.as_path()));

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

    for marker in ["pyproject.toml", "bundle_nisi.py"] {
        let path = resources.join(marker);
        let saved = home.join("saved");
        fs::rename(&path, &saved).unwrap();
        assert_eq!(
            run(),
            process::Output::Exited {
                code: Some(1),
                stdout: String::new(),
                stderr: format!("AGIW checkout not found: no matching pyproject.toml and bundle_nisi.py in {} or its ancestors\n", bin.display()),
            },
            "missing {marker}"
        );
        fs::rename(saved, path).unwrap();
    }
    assert!(!home
        .join(".local/state/inference-monitor/endpoint.json")
        .try_exists()
        .unwrap());
}
