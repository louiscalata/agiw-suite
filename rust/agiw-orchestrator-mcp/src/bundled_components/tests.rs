use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

#[test]
// bundled_components.py: def _run_check(self)
fn scratch_path_parity() {
    let root = crate::checkout::fixture::root();
    let node = std::env::current_exe().expect("fixture executable");
    for parent in [b"nisi-ok".as_slice(), b"nisi-\xff"] {
        let scratch = root
            .join(OsStr::from_bytes(parent))
            .join("agiw-nisi-check-12345678");
        for probe in ["{}", r#"{"version":"24.18.0","arch":"arm64"}"#] {
            let report = r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":0}"#;
            let output = Command::new("python3")
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("../../tests/bundled_components_scratch.pyfragment"),
                ])
                .arg(root)
                .arg(&node)
                .arg(&scratch)
                .args([probe, report])
                .output()
                .expect("CPython oracle");
            assert!(output.status.success(), "{output:?}");
            let calls = Arc::new(Mutex::new(Vec::new()));
            let trace = calls.clone();
            let owner = BundledComponents::new(
                root,
                vec![node.clone()],
                Arc::new(move |argv, cwd, env, timeout| {
                    let mut calls = trace.lock().expect("trace");
                    let stdout = if calls.is_empty() { probe } else { report };
                    calls.push(Value::Array(vec![
                        Value::Array(
                            argv.iter()
                                .map(|arg| Value::string(fsdecode(arg)))
                                .collect(),
                        ),
                        Value::Object(
                            env.iter()
                                .map(|(k, v)| (fsdecode(k), Value::string(fsdecode(v))))
                                .collect(),
                        ),
                        Value::string(fsdecode(cwd.expect("cwd").as_os_str())),
                        Value::integer(timeout.as_secs().into()),
                    ]));
                    Outcome::Exited {
                        code: Some(0),
                        stdout: stdout.into(),
                        stderr: String::new(),
                    }
                }),
            );
            let result = owner.demo_in(&scratch).unwrap_or(Value::Null);
            let actual = Value::Array(vec![
                Value::Array(calls.lock().expect("trace").clone()),
                result,
            ]);
            assert_eq!(
                json::Parsed::Value(actual),
                json::loads(
                    std::str::from_utf8(&output.stdout).expect("JSON"),
                    json::LOADS
                ),
                "{scratch:?} {probe}"
            );
        }
    }
}
