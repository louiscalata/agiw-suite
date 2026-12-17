mod checkout;
mod fuzz_support;
mod l15;

use agiw_orchestrator_mcp::{
    bundle_nisi,
    bundled_components::{node_path, payload_path, BundledComponents},
    json::{self, Value as V},
    process::Outcome,
};
use fuzz_support::{soup, XorShift64Star};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const RUNTIME: &str = r#"{"version":"24.18.0","arch":"arm64"}"#;
const OLD: &str = r#"{"version":"21.0.0","arch":"arm64"}"#;
const BAD_ARCH: &str = r#"{"version":"24.0.0","arch":"x64"}"#;
const REPORT: &str = r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":0}"#;

// bundled_components.py: def payload_path()
fn path_value(path: &Path) -> V {
    V::string(path.to_str().expect("path"))
}

// bundled_components.py: def _run_check(self)
fn run(root: &Path, nodes: &[PathBuf], replies: &[&str]) -> V {
    let record = Arc::new(Mutex::new((Vec::new(), None::<PathBuf>)));
    let trace = record.clone();
    let responses: Vec<String> = replies.iter().map(|r| r.to_string()).collect();
    let owner = BundledComponents::new(
        root,
        nodes.to_vec(),
        Arc::new(move |argv, cwd, env, timeout| {
            let cwd = cwd.expect("working directory");
            let path = cwd.to_str().expect("temp path");
            assert!(cwd.is_dir());
            assert_eq!(
                env,
                [
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), path.into()),
                    ("TMPDIR".into(), path.into()),
                    ("LANG".into(), "en_US.UTF-8".into())
                ]
            );
            let mut record = trace.lock().expect("trace");
            assert_eq!(record.1.get_or_insert_with(|| cwd.to_path_buf()), cwd);
            let response = &responses[record.0.len()];
            record.0.push(V::Array(vec![
                V::Array(argv.iter().cloned().map(V::String).collect()),
                V::integer(timeout.as_secs().into()),
            ]));
            match response.as_str() {
                "timeout" => Outcome::TimedOut,
                value => Outcome::Exited {
                    code: Some(i32::from(value == "failed")),
                    stdout: value.into(),
                    stderr: String::new(),
                },
            }
        }),
    );
    let mut result = vec![
        path_value(&payload_path(root)),
        node_path(nodes).map_or(V::Null, path_value),
        owner.status(),
        owner.request_check_with(|_| false),
    ];
    let mut starts = 0;
    for _ in 0..2 {
        result.push(owner.request_check_with(|_| {
            starts += 1;
            true
        }));
    }
    result.push(V::integer(starts));
    owner.run_check();
    result.push(owner.status());
    let trace = record.lock().expect("trace");
    if let Some(path) = &trace.1 {
        assert!(!path.exists());
    }
    result.push(V::Array(trace.0.clone()));
    V::Array(result)
}

#[test]
// bundled_components.py: def request_check(self)
fn check_parity() {
    let temp = l15::Temp::new();
    let root = temp.0.canonicalize().expect("root");
    let invalid = root.join("invalid");
    fs::create_dir_all(invalid.join("nisi")).expect("invalid");
    fs::create_dir(root.join("vendor")).expect("vendor");
    bundle_nisi::copy_bundle(
        &root.join("vendor/nisi"),
        &bundle_nisi::source(checkout::root()),
    )
    .expect("payload");
    let nodes = ["absent", "not-executable", "first", "second"].map(|name| root.join(name));
    for (i, path) in nodes.iter().enumerate().skip(1) {
        fs::write(path, "fixture").expect("fixture");
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if i == 1 { 0o600 } else { 0o700 }),
        )
        .expect("mode");
    }
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    let mut add = |root: &Path, paths: &[PathBuf], replies: [&str; 3]| {
        cases.push(V::Array(vec![
            path_value(root),
            V::Array(paths.iter().map(|p| path_value(p)).collect()),
            V::Array(replies.iter().map(|s| V::string(s)).collect()),
        ]));
        expected.push(run(root, paths, &replies));
    };
    add(&invalid, &nodes, [RUNTIME, REPORT, ""]);
    add(&root, &nodes[..2], [RUNTIME, REPORT, ""]);
    add(&root, &nodes, [OLD, RUNTIME, REPORT]);
    add(&root, &nodes, [BAD_ARCH, RUNTIME, REPORT]);
    add(&root, &nodes, ["timeout", "[]", ""]);
    add(
        &root,
        &nodes,
        [r#"{"version":"2٢.00.0","arch":"arm64"}"#, REPORT, ""],
    );
    for report in [
        REPORT,
        "[]",
        "timeout",
        "failed",
        "bad-json",
        r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":true}"#,
        r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":0.0}"#,
        r#"{"outcome":"COMPLETED","reportStored":1,"modelCalls":0}"#,
    ] {
        add(&root, &nodes, [RUNTIME, report, ""]);
    }
    let (seed, count) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let text = soup(&mut rng, 4);
        let options = [
            RUNTIME, OLD, BAD_ARCH, REPORT, &text, "failed", "timeout", "[]", "{}",
        ];
        let replies = std::array::from_fn(|_| *rng.choice(&options));
        add(&root, &nodes[..rng.below(5)], replies);
    }
    let output = l15::oracle(
        include_str!("bundled_components.pyfragment"),
        &json::dumps(&V::Array(cases), json::DUMPS_COMPACT),
    );
    assert_eq!(output.lines().count(), expected.len());
    for (index, (line, row)) in output.lines().zip(expected).enumerate() {
        assert_eq!(
            json::loads(line, json::LOADS),
            json::Parsed::Value(row),
            "case {index}"
        );
    }
}
