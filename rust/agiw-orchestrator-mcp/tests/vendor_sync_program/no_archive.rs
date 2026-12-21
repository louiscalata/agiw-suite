use super::{compare_tree, Oracle};
use crate::suite_oracle::oracle_io::python;
use agiw_orchestrator_mcp::{
    json::Value,
    process::{run_os, Output},
    vendor_sync::asset_url,
};
use std::ffi::OsString;
use std::time::Duration;

// vendor-sync.py: def main()
fn deny_network(program: OsString) -> Vec<OsString> {
    vec![
        "/usr/bin/sandbox-exec".into(),
        "-p".into(),
        "(version 1)(allow default)(deny network*)".into(),
        program,
    ]
}

#[test]
// vendor-sync.py: def main()
fn command_line_without_archive() {
    let mut oracle = Oracle::new();
    let home = &oracle.home.0;
    let probe = run_os(
        &deny_network("/usr/bin/true".into()),
        Some(home),
        &[("HOME".into(), home.into()), ("TMPDIR".into(), home.into())],
        Duration::from_secs(15),
    );
    assert!(
        matches!(probe, Output::Exited { code: Some(0), .. }),
        "sandbox_apply failed for the deny-network profile on /usr/bin/true: {probe:?}"
    );

    let args = ["sync", "--tag", "v1.2.3", "--dest", "sub/bundle"];
    let py = home.join("python");
    let mut script = deny_network(python().into_os_string());
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/vendor-sync.py");
    script.extend(["-I", "-B", path].map(OsString::from));
    let binary = deny_network(env!("CARGO_BIN_EXE_vendor-sync").into());
    for (case, asset) in [("first", "manifest.json"), ("installed", "nisi-1.2.3.tgz")] {
        let (root, _) = oracle.prepare("no-archive", case, vec![]);
        let expected = oracle.invoke(&py, script.clone(), &args);
        let actual = oracle.invoke(&root, binary.clone(), &args);
        assert_eq!(actual, expected, "{case} {args:?}");
        let url = asset_url("v1.2.3", asset);
        assert_eq!(
            actual,
            Value::Array(vec![
                Value::integer(1),
                Value::string(""),
                Value::string(format!(
                    "Nisi vendor sync failed: Could not download {url}\n"
                )),
            ]),
            "{case}"
        );
        compare_tree(&root, &py);
    }
}
