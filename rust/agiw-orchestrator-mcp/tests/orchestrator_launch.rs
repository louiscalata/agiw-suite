pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::orchestrator::{Config, Orchestrator};
use agiw_orchestrator_mcp::orchestrator_launch::PoolLaunch;
use agiw_orchestrator_mcp::process::{self, Outcome};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use suite_oracle::{corpus, Oracle};

// agiw/orchestrator_mcp.py: def __init__(self, config)
fn fixture(home: &Path) -> Value {
    let text = fs::read_to_string(home.join("fixture.json")).unwrap();
    json::loads_with_message(&text).unwrap()
}

// agiw/orchestrator_mcp.py: def _pool_today(self)
fn checked_run(
    command: &[OsString],
    cwd: Option<&Path>,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> Outcome {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let case = fixture(&home);
    let work = cwd.unwrap();
    assert_eq!(work.parent(), Some(home.as_path()));
    let prompt = work.join("prompt.txt");
    let name = if command.last().unwrap() == "--budget-only" {
        "status"
    } else {
        "plan"
    };
    let call = case.get("calls").unwrap().get(name).unwrap();
    let Some(Value::Integer(seconds)) = call.get("timeout") else {
        panic!("expected timeout")
    };
    assert_eq!(timeout, Duration::from_secs(seconds.parse().unwrap()));
    assert_eq!(
        call.get("prompt"),
        Some(&Value::string(fs::read_to_string(&prompt).unwrap()))
    );
    let mut expected_env = call.get("env").unwrap().clone();
    expected_env.set("TMPDIR", Value::string(work.to_str().unwrap()));
    let actual_env = Value::Object(
        env.iter()
            .map(|(k, v)| {
                let value = if k == "OPENAI_FREE_POOL_KEY_FD" {
                    "inherited"
                } else {
                    v.to_str().unwrap()
                };
                (k.to_str().unwrap().into(), Value::string(value))
            })
            .collect(),
    );
    assert_eq!(
        json::dumps(&actual_env, json::DUMPS_COMPACT_SORTED),
        json::dumps(&expected_env, json::DUMPS_COMPACT_SORTED)
    );
    let Value::Array(argv) = call.get("argv").unwrap() else {
        panic!("expected arguments")
    };
    let mut expected: Vec<OsString> = argv.iter().map(|s| s.as_str().unwrap().into()).collect();
    let python = Path::new(&expected[0]).ends_with("python3");
    expected.insert(if python { 2 } else { 1 }, prompt.into_os_string());
    let mut launch = expected.clone();
    if python {
        launch[0] = "python3".into();
    }
    assert_eq!(command, launch);
    let deadline = if case.get("slow") == Some(&Value::Bool(true)) {
        Duration::from_millis(500)
    } else {
        timeout
    };
    let mut record = vec![work.as_os_str().to_owned()];
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "CODEX_API_FREE_POOL_ENV",
        "OPENAI_FREE_POOL_API_KEY",
    ] {
        record.push(
            expected_env
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
        );
    }
    record.extend(expected);
    let outcome = process::run_os(command, cwd, env, deadline);
    let seen = home.join("seen");
    let received = fs::read_to_string(&seen).unwrap();
    assert_eq!(
        received
            .split_terminator('\0')
            .map(OsString::from)
            .collect::<Vec<_>>(),
        record
    );
    let receipt = home.join(format!("{name}.seen"));
    assert!(!receipt.exists());
    fs::rename(seen, receipt).unwrap();
    outcome
}

// agiw/orchestrator_mcp.py: def plan(self, arguments)
fn isolated(home: PathBuf) {
    let case = fixture(&home);
    let config = Config {
        root: home.join("rust"),
        free_pool_call: case.get("cli").and_then(Value::as_pystr).cloned(),
        fleet_configs: vec![],
        gh: home.join("unused").into_os_string(),
        repos: vec![],
    };
    let launch = PoolLaunch {
        executable: case
            .get("executable")
            .and_then(Value::as_str)
            .map(PathBuf::from),
        run: checked_run,
    };
    let server = Orchestrator::with_launch(home.clone(), config, launch);
    let status = server
        .status(&Value::object(vec![("include_github", Value::Bool(false))]))
        .unwrap();
    let plan = server
        .plan(case.get("args").unwrap())
        .unwrap_or_else(|e| Value::string(e.0));
    for (name, actual) in [("status", status), ("plan", plan)] {
        assert_eq!(
            home.join(format!("{name}.seen")).exists(),
            case.get("calls").unwrap().contains_key(name)
        );
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(case.get(name).unwrap(), json::DUMPS_COMPACT_SORTED)
        );
    }
    assert!(!fs::read_dir(home).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("agiw-orchestrator-")));
}

// agiw/orchestrator_mcp.py: def status(self, arguments)
fn check(oracle: &mut Oracle, kind: &str, outcome: &str, args: &Value) {
    let case = Value::Array(vec![
        Value::string(kind),
        Value::string(outcome),
        args.clone(),
    ]);
    let environment = oracle.ask(&case);
    let Value::Object(pairs) = &environment else {
        panic!("expected fixture environment")
    };
    let mut env: Vec<(OsString, OsString)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str().unwrap().into(), v.as_str().unwrap().into()))
        .collect();
    let home = Path::new(environment.get("HOME").unwrap().as_str().unwrap());
    env.push(("AGIW_LAUNCH_FIXTURE".into(), home.into()));
    let argv = [
        std::env::current_exe().unwrap().into_os_string(),
        "--exact".into(),
        stringify!(orchestrator_launch).into(),
        "--nocapture".into(),
    ];
    let result = process::run_os(&argv, Some(home), &env, Duration::from_secs(12));
    assert!(
        matches!(&result, Outcome::Exited { code: Some(0), stdout, .. } if stdout.contains("1 passed")),
        "{case:?} {result:?}"
    );
}

#[test]
// agiw/orchestrator_mcp.py: def plan(self, arguments)
fn orchestrator_launch() {
    if let Some(home) = std::env::var_os("AGIW_LAUNCH_FIXTURE") {
        return isolated(home.into());
    }
    let mut oracle = Oracle::new(include_str!("orchestrator_launch.pyfragment"));
    let mut args = Value::object(vec![
        ("request", Value::string("verify launch")),
        ("project", Value::string("nisi")),
    ]);
    for kind in [
        "native",
        "native-only",
        "missing",
        "nonexec",
        "directory",
        "symlink",
        "unknown",
        "extensionless",
        "absent",
        "cli",
        "env",
        "bad-cli",
        "bad-env",
        "blank",
    ] {
        check(&mut oracle, kind, "ok", &args);
    }
    for kind in ["native", "missing"] {
        for outcome in ["fail", "slow"] {
            check(&mut oracle, kind, outcome, &args);
        }
    }
    let (mut rng, count) = corpus(8);
    for _ in 0..count {
        args.set(
            "model",
            Value::string(*rng.choice(&["mini", "luna", "terra"])),
        );
        args.set(
            "project",
            Value::string(*rng.choice(&["nisi", "jaryo", "opos", "agiw-suite"])),
        );
        args.set(
            "request",
            Value::string(format!(
                "verify {} π\n{}",
                rng.next_u64(),
                suite_oracle::soup(&mut rng, 6)
            )),
        );
        check(
            &mut oracle,
            rng.choice(&["native", "missing", "cli", "env"]),
            "ok",
            &args,
        );
    }
}
