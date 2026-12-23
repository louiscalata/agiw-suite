use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::process::{self, Outcome};
use std::path::Path;
use std::time::Duration;

const CASE: &str = "AGIW_ISOLATED_CLI_CASE";

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn input() -> Option<Value> {
    let data = std::env::var(CASE).ok()?;
    let json::Parsed::Value(case) = json::loads(&data, json::LOADS) else {
        panic!("invalid fixture")
    };
    Some(case)
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn run(cwd: &Path, home: &str, case: &Value, exception: Option<&Value>) {
    let argv = [
        std::env::current_exe().unwrap().display().to_string(),
        "--exact".into(),
        std::thread::current().name().unwrap().into(),
        "--nocapture".into(),
    ];
    let env = [
        ("HOME".into(), home.into()),
        ("TMPDIR".into(), cwd.display().to_string()),
        (CASE.into(), json::dumps(case, json::DUMPS_COMPACT)),
    ];
    let Outcome::Exited {
        code,
        stdout,
        stderr,
    } = process::run(&argv, Some(cwd), &env, Duration::from_secs(10))
    else {
        panic!("fixture did not exit")
    };
    if let Some(error) = exception {
        let Value::Array(parts) = error else {
            panic!("expected exception")
        };
        let [Value::String(class), Value::String(message)] = parts.as_slice() else {
            panic!("expected class and message")
        };
        let expected = format!("{}: {}", class.as_str().unwrap(), message.as_str().unwrap());
        assert_ne!(code, Some(0), "{case:?}");
        assert!(
            stderr.lines().any(|line| line == expected),
            "{expected:?} vs {stderr:?}"
        );
    } else {
        assert_eq!(code, Some(0), "{stdout}\n{stderr}");
        assert_eq!(stderr, "");
        assert!(stdout.contains("test result: ok. 1 passed;"), "{stdout}");
    }
}
