use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;
use Value::{Array, Bool, Float, Null};

const ROOTS: [&[u8]; 2] = [b"/tmp/control", b"/tmp/c\xff"];

// online_code_repair.py: def _work(self, operation_id, action)
fn oracle(case: &str, arg: impl AsRef<OsStr>) -> Value {
    let output = Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", "/tmp/repair-fixture")
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../../tests/online_code_repair_boundaries.pyfragment"),
        ])
        .arg(crate::checkout::fixture::root())
        .arg(case)
        .arg(arg)
        .output()
        .expect("CPython oracle");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    strict_json(&output.stdout).expect("oracle result")
}

// online_code_repair.py: def _run_bounded(command, data, timeout)
fn argv(args: &[impl AsRef<OsStr>]) -> Value {
    Array(
        args.iter()
            .map(|a| Value::string(python_str::fsdecode(a.as_ref())))
            .collect(),
    )
}

// online_code_repair.py: def __init__(self, runner, **options)
fn repair() -> OnlineCodeRepair {
    let mut options = Options::scripted(
        Path::new("/tmp/repair-fixture"),
        Arc::new(|_, _, _| unreachable!()),
    );
    options.l2_open = true;
    options.guard_windows_reader = true;
    options.stuck_readers = Arc::new(|| Some(0));
    OnlineCodeRepair::new(options)
}

#[test]
// online_code_repair.py: def _work(self, operation_id, action)
fn pre_epoch_wall_clock() {
    for seconds in [12.5_f64, -31536000.0, -0.25] {
        let expected = oracle("clock", seconds.to_string());
        let delta = Duration::from_secs_f64(seconds.abs());
        let now = wall_seconds(if seconds < 0.0 {
            UNIX_EPOCH - delta
        } else {
            UNIX_EPOCH + delta
        });
        let diagnosis = read_only_diagnosis(None, &Value::Object(vec![]), now);
        assert_eq!(
            Array(vec![
                Float(now),
                field(&diagnosis, "status").clone(),
                field(&repair().read(), "status").clone()
            ]),
            expected
        );
    }
}

// online_code_repair.py: def _headless(self, action)
fn check_headless(case: &str, root: &Path) {
    let expected = oracle(case, root);
    let action = if case == "off" { "off" } else { "on" };
    static HEADLESS: Mutex<()> = Mutex::new(());
    let _serial = HEADLESS.lock().unwrap();
    let mut trace = vec![];
    let mut steps = vec![];
    let result = repair().headless_with(
        &root.join("bin/pc-llm"),
        action,
        |args, data, timeout| {
            assert!(data.is_none());
            trace.extend([argv(args), Null, Float(timeout)]);
            if case == "timeout" {
                return Err(Error::new("TIMEOUTEXPIRED", ""));
            }
            Ok(CommandResult {
                returncode: 0,
                stdout: format!(r#"{{"state":"{action}"}}"#).into_bytes(),
            })
        },
        |name, state| {
            steps.push(Array(vec![
                Value::string(name),
                Value::string(state),
                Bool(WINDOWS_WORKER_IO_LOCK.try_lock().is_err()),
            ]))
        },
    );
    let outcome = match result {
        Ok((status, message)) => vec![Value::string(status), Value::string(message)],
        Err(e) => vec![
            Value::string(e.code),
            Value::string(e.status.unwrap()),
            Value::string(e.message),
        ],
    };
    trace.extend([
        Array(steps),
        Array(outcome),
        Bool(WINDOWS_WORKER_IO_LOCK.try_lock().is_err()),
    ]);
    assert_eq!(Array(trace), expected);
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_executable_bytes() {
    for root in ROOTS {
        check_headless("off", Path::new(OsStr::from_bytes(root)));
    }
}

#[test]
// online_code_repair.py: def _local_server_stopped()
fn lms_executable_bytes() {
    for root in ROOTS {
        let root = Path::new(OsStr::from_bytes(root));
        let expected = oracle("lms", root);
        let mut trace = vec![];
        let value = lms_status_with(
            root.join(".lmstudio/bin/lms"),
            |args, limit, timeout, codes| {
                assert_eq!(codes, [0]);
                trace.extend([argv(&args), Value::integer(limit as i128), Float(timeout)]);
                Ok(r#"{"running":false}"#.into())
            },
        )
        .unwrap();
        trace.push(Bool(local_server_stopped(&value).unwrap()));
        assert_eq!(Array(trace), expected);
    }
}

#[test]
// online_code_repair.py: def _headless(self, action)
fn headless_timeout_gate() {
    for case in ["on", "timeout"] {
        check_headless(case, Path::new("/tmp/control"));
    }
}

#[test]
// online_code_repair.py: def launcher_runner(args, data, timeout)
fn launcher_executable_bytes() {
    for root in ROOTS {
        let root = Path::new(OsStr::from_bytes(root));
        let expected = oracle("launcher", root);
        let mut trace = vec![];
        let reply = launcher_runner_with(root, ROUTE_STATUS, None, 5.0, |args, data, timeout| {
            assert!(data.is_none());
            trace.extend([argv(args), Null, Float(timeout)]);
            Ok(CommandResult {
                returncode: 0,
                stdout: b"ok".to_vec(),
            })
        })
        .unwrap();
        trace.extend([
            Value::integer(reply.returncode.into()),
            Value::string(String::from_utf8(reply.stdout).unwrap()),
        ]);
        assert_eq!(Array(trace), expected);
    }
}

#[test]
// online_code_repair.py: def lms_ps_listing()
fn lms_listing_executable_bytes() {
    for path in [
        b"/tmp/control".as_slice(),
        b"/tmp/lms\xff",
        b"/tmp/c\xff/.lmstudio/bin/lms",
    ] {
        let path = OsStr::from_bytes(path);
        let expected = oracle("listing", path);
        let mut trace = vec![];
        let value = lms_ps_listing_with(
            || Ok(path.into()),
            |args, limit, timeout, codes| {
                assert_eq!(codes, [0]);
                trace.extend([argv(&args), Value::integer(limit as i128), Float(timeout)]);
                Ok("[]".into())
            },
        )
        .unwrap();
        trace.push(value);
        assert_eq!(Array(trace), expected);
    }
}
