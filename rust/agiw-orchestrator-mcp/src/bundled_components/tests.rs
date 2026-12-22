use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

const RUNTIME: &str = r#"{"version":"24.18.0","arch":"arm64"}"#;
const REPORT: &str = r#"{"outcome":"COMPLETED","reportStored":true,"modelCalls":0}"#;

#[test]
// bundled_components.py: def _run_check(self)
fn scratch_path_parity() -> io::Result<()> {
    let nodes = [std::env::current_exe()?];
    for parent in [b"nisi-ok".as_slice(), b"nisi-\xff"] {
        let scratch = crate::checkout::fixture::root()
            .join(OsStr::from_bytes(parent))
            .join("agiw-nisi-check-12345678");
        check_paths(&nodes, Some(&scratch), &["{}"])?;
        check_paths(&nodes, Some(&scratch), &[RUNTIME, REPORT])?;
    }
    Ok(())
}

#[test]
// bundled_components.py: NODE_PATHS, def node_path() and def _run_check(self)
fn node_path_parity() -> io::Result<()> {
    // Only the runner is mocked. Both normalized executables must be selectable.
    let nodes = [
        PathBuf::from("/bin//sh"),
        PathBuf::from("///bin/./ls/"),
        PathBuf::from(OsStr::from_bytes(b"//bin//node-\xff/./../node/")),
    ];
    check_paths(&nodes, None, &["{}", "{}"])?;
    check_paths(&nodes, None, &[RUNTIME, REPORT])?;
    let status = check_paths(&nodes, None, &["{}", RUNTIME, REPORT])?;
    let selected = status.get("node").and_then(|node| node.get("path"));
    let checked = status.get("check").and_then(|check| check.get("nodePath"));
    if selected != Some(&Value::string("/bin/ls")) || selected != checked {
        return Err(io::Error::other(format!(
            "expected the second executable /bin/ls, selected {selected:?}, checked {checked:?}"
        )));
    }
    Ok(())
}

// bundled_components.py: def _run_check(self)
fn check_paths(
    nodes: &[PathBuf],
    scratch: Option<&Path>,
    replies: &'static [&'static str],
) -> io::Result<Value> {
    let root = crate::checkout::fixture::root();
    let record = Arc::new(Mutex::new((Vec::new(), None::<PathBuf>)));
    let trace = record.clone();
    let owner = BundledComponents::new(
        root,
        nodes.to_vec(),
        Arc::new(move |argv, cwd, env, timeout| {
            let (Ok(mut record), Some(cwd)) = (trace.lock(), cwd) else {
                return Outcome::NotStarted(ErrorKind::InvalidInput);
            };
            let (calls, first_cwd) = &mut *record;
            first_cwd.get_or_insert_with(|| cwd.to_path_buf());
            let stdout = replies.get(calls.len()).copied();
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
                Value::string(fsdecode(cwd.as_os_str())),
                Value::integer(timeout.as_secs().into()),
            ]));
            let Some(stdout) = stdout else {
                return Outcome::NotStarted(ErrorKind::InvalidInput);
            };
            Outcome::Exited {
                code: Some(0),
                stdout: stdout.into(),
                stderr: String::new(),
            }
        }),
    );
    if let Some(scratch) = scratch {
        // The synthetic scratch paths need not be creatable on the host filesystem.
        let result = owner
            .demo_in(scratch)
            .ok_or_else(|| io::Error::other("mocked demo failed"))?;
        *owner
            .check
            .lock()
            .map_err(|_| io::Error::other("check lock"))? = result;
    } else {
        owner.run_check();
    }
    let status = owner.status();
    let (calls, cwd) = record
        .lock()
        .map_err(|_| io::Error::other("trace lock"))?
        .clone();
    // Replay the same scratch name in Python even after run_check has cleaned it up.
    let scratch = scratch
        .or(cwd.as_deref())
        .ok_or_else(|| io::Error::other("missing probe working directory"))?;
    let output = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../../tests/bundled_components_scratch.pyfragment"),
        ])
        .arg(root)
        .arg(scratch)
        .args(replies)
        .arg("--")
        .args(nodes)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let actual = Value::Array(vec![
        Value::Array(
            owner
                .nodes
                .iter()
                .map(|p| Value::string(fsdecode(p.as_os_str())))
                .collect(),
        ),
        status.clone(),
        Value::Array(calls),
    ]);
    assert_eq!(
        json::Parsed::Value(actual),
        json::loads(
            std::str::from_utf8(&output.stdout).map_err(io::Error::other)?,
            json::LOADS
        ),
        "{nodes:?} {scratch:?} {replies:?}"
    );
    Ok(status)
}
