mod checkout;
mod fuzz_support;
mod l15;

use agiw_orchestrator_mcp::{
    bundle_nisi,
    bundled_components::{node_path, payload_path, BundledComponents},
    json::{self, Value as V},
    process::Outcome,
    python_str::fsdecode,
};
use fuzz_support::{soup, XorShift64Star};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const RUNTIME: &str = r#"{"version":"24.18.0","arch":"arm64"}"#;
const OLD: &str = r#"{"version":"21.0.0","arch":"arm64"}"#;
const BAD_ARCH: &str = r#"{"version":"24.0.0","arch":"x64"}"#;
const REPORT: &str = r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":0}"#;

// bundled_components.py: def payload_path()
fn path_value(path: &Path) -> V {
    V::string(fsdecode(path.as_os_str()))
}

// tempfile.py: def _resetperms(path)
fn mode(path: &Path) -> V {
    V::integer((fs::metadata(path).expect("stat").permissions().mode() & 0o777).into())
}

// tempfile.py: def _rmtree(cls, name, ignore_errors=False, repeated=False, dir_fd=None, fullname=None)
fn lock(cwd: &Path, outside: &Path, case: &str) {
    let child = cwd.join("locked");
    fs::create_dir(&child).expect("locked");
    let held = child.join("held");
    if case == "lock" || case == "lock-nested" {
        if case == "lock-nested" {
            fs::create_dir(&held).expect("nested");
            fs::write(held.join("inner"), b"x").expect("inner");
        } else {
            fs::write(&held, b"x").expect("held");
        }
        fs::set_permissions(&held, fs::Permissions::from_mode(0o0)).expect("held mode");
    } else {
        fs::create_dir(outside).expect("outside");
        let target = outside.join("target");
        fs::write(&target, b"outside").expect("target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("file mode");
        fs::set_permissions(outside, fs::Permissions::from_mode(0o750)).expect("dir mode");
        if case == "lock-order" {
            fs::create_dir(child.join("nested")).expect("nested");
        }
        match case {
            "lock-hardlink" | "lock-order" => fs::hard_link(target, held),
            "lock-dir" => std::os::unix::fs::symlink(outside, held),
            _ => std::os::unix::fs::symlink(target, held),
        }
        .expect("link");
    }
    let permissions = match case {
        "lock-unlink" => 0o500,
        "lock-order" => 0o400,
        _ => 0o0,
    };
    fs::set_permissions(child, fs::Permissions::from_mode(permissions)).expect("lock");
}

// bundled_components.py: def _run_check(self)
fn run(root: &Path, nodes: &[PathBuf], replies: &[&str]) -> V {
    let record = Arc::new(Mutex::new((Vec::new(), None::<PathBuf>)));
    let trace = record.clone();
    let responses: Vec<String> = replies.iter().map(|r| r.to_string()).collect();
    let outside = root.join("outside");
    let owner = BundledComponents::new(
        root,
        nodes.to_vec(),
        Arc::new(move |argv, cwd, env, timeout| {
            let cwd = cwd.expect("working directory");
            let path = cwd.as_os_str();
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
                V::Array(argv.iter().map(|arg| V::string(fsdecode(arg))).collect()),
                V::integer(timeout.as_secs().into()),
            ]));
            let value = match response.as_str() {
                "timeout" => return Outcome::TimedOut,
                case if case == "lock" || case.starts_with("lock-") => {
                    lock(cwd, &outside, case);
                    RUNTIME
                }
                "cleanup-error" => {
                    fs::remove_dir(cwd).expect("remove scratch");
                    fs::write(cwd, "left").expect("replace scratch");
                    fs::set_permissions(cwd, fs::Permissions::from_mode(0o600)).expect("mode");
                    REPORT
                }
                value => value,
            };
            Outcome::Exited {
                code: Some(i32::from(value == "failed")),
                stdout: value.into(),
                stderr: String::new(),
            }
        }),
    );
    let mut result = vec![
        path_value(&payload_path(root)),
        node_path(nodes).unwrap().map_or(V::Null, path_value),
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
    result.push(V::Array(trace.0.clone()));
    let outside = root.join("outside");
    if outside.exists() {
        let target = outside.join("target");
        result.extend([
            mode(&outside),
            mode(&target),
            V::string(fs::read_to_string(target).expect("target")),
        ]);
        fs::remove_dir_all(outside).expect("remove outside");
    }
    if let Some(path) = &trace.1 {
        if replies.contains(&"cleanup-error") {
            result.extend([
                mode(path),
                V::string(fs::read_to_string(path).expect("left")),
            ]);
            fs::remove_file(path).expect("remove replacement");
        }
        assert!(!path.exists());
    }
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
            V::Array(replies.iter().map(V::string).collect()),
        ]));
        expected.push(run(root, paths, &replies));
    };
    add(&invalid, &nodes, [RUNTIME, REPORT, ""]);
    add(
        &root.join(std::ffi::OsStr::from_bytes(b"missing-\xff")),
        &nodes,
        [RUNTIME, REPORT, ""],
    );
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

#[test]
// bundled_components.py: def _run_check(self)
fn deep_json_parity() {
    let deep = "[".repeat(10_000) + &"]".repeat(10_000);
    check_replies(&[[&deep, REPORT, ""], [RUNTIME, &deep, ""]]);
}

#[test]
// bundled_components.py: def _run_check(self)
fn locked_scratch_parity() {
    check_replies(&[
        ["lock", REPORT, ""],
        ["lock-file", REPORT, ""],
        ["lock-dir", REPORT, ""],
        ["lock-nested", REPORT, ""],
        ["lock-unlink", REPORT, ""],
        ["lock-hardlink", REPORT, ""],
        ["lock-order", REPORT, ""],
        [RUNTIME, "cleanup-error", ""],
    ]);
}

// bundled_components.py: def _run_check(self)
fn check_replies(inputs: &[[&str; 3]]) {
    let temp = l15::Temp::new();
    let root = temp.0.canonicalize().expect("root");
    fs::create_dir(root.join("vendor")).expect("vendor");
    bundle_nisi::copy_bundle(
        &root.join("vendor/nisi"),
        &bundle_nisi::source(checkout::root()),
    )
    .expect("payload");
    check_replies_in(&root, inputs);
}

#[cfg(target_os = "linux")]
#[test]
// bundled_components.py: def _run_check(self)
fn native_non_utf8_scratch_parity() {
    let temp = l15::Temp::new();
    let root = temp.0.canonicalize().expect("root");
    let parent = std::ffi::OsStr::from_bytes(b"nisi-\xff");
    if let Some(staging) = std::env::var_os("AGIW_NISI_TEST_STAGING") {
        assert_eq!(root.parent().and_then(Path::file_name), Some(parent));
        bundle_nisi::copy_bundle(Path::new(&staging), &bundle_nisi::source(checkout::root()))
            .expect("payload");
        fs::rename(staging, root.join("nisi")).expect("non-UTF-8 payload");
        check_replies_in(&root, &[["{}", "{}", ""], [OLD, RUNTIME, REPORT]]);
        return;
    }
    let tmpdir = root.join(parent);
    fs::create_dir(&tmpdir).expect("non-UTF-8 directory");
    let status = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", "native_non_utf8_scratch_parity"])
        .env("TMPDIR", tmpdir)
        .env("AGIW_NISI_TEST_STAGING", root.join("staging"))
        .status()
        .expect("run test");
    assert!(status.success());
}

// bundled_components.py: def _run_check(self)
fn check_replies_in(root: &Path, inputs: &[[&str; 3]]) {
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
    for replies in inputs {
        cases.push(V::Array(vec![
            path_value(root),
            V::Array(nodes.iter().map(|p| path_value(p)).collect()),
            V::Array(replies.iter().map(V::string).collect()),
        ]));
        expected.push(run(root, &nodes, replies));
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

#[test]
// bundled_components.py: def _run_check(self)
fn node_stat_error() {
    let temp = l15::Temp::new();
    let root = temp.0.canonicalize().unwrap();
    fs::create_dir(root.join("vendor")).unwrap();
    bundle_nisi::copy_bundle(
        &root.join("vendor/nisi"),
        &bundle_nisi::source(checkout::root()),
    )
    .unwrap();
    let blocked = root.join("locked");
    fs::create_dir(&blocked).unwrap();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    let owner = BundledComponents::new(
        &root,
        vec![blocked.join("node"), root.join("absent")],
        Arc::new(|_, _, _, _| unreachable!()),
    );
    let output = l15::oracle(
        include_str!("bundled_components_stat.pyfragment"),
        &json::dumps(&path_value(&root), json::DUMPS_COMPACT),
    );
    assert_eq!(
        owner.try_status().unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let status = owner.status();
    owner.run_check();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
    let after = owner.status();
    let actual = V::Array(vec![
        status.get("error").cloned().unwrap_or(V::Null),
        after.get("check").unwrap().get("state").unwrap().clone(),
    ]);
    assert_eq!(json::loads_with_message(output.trim()).unwrap(), actual);
}

#[test]
fn panic_in_demo_allows_another_check() {
    let owner = BundledComponents::new(
        checkout::root(),
        vec!["/bin/sh".into()],
        Arc::new(|_, _, _, _| panic!("runner")),
    );
    for _ in 0..2 {
        let mut started = false;
        owner.request_check_with(|worker| {
            started = true;
            worker.run_check();
            true
        });
        assert!(started);
        assert_eq!(
            owner.status().get("check").unwrap().get("state"),
            Some(&V::string("failed"))
        );
    }
}
