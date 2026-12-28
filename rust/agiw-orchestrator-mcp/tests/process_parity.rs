mod fixture_dir;
pub mod fuzz_support;
mod oracle_batch;
mod sigint;

use agiw_orchestrator_mcp::{
    json::{self, Parsed, Value},
    orchestrator::spawn_error_code,
    process::{self, Outcome, SurrogateOutcome},
};
use fixture_dir::FixtureDir;
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(10);

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn oracle(home: &Path) -> Command {
    let mut command = Command::new(oracle_batch::python());
    command
        .args(["-I", "-B", "-c", include_str!("process.pyfragment")])
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", env::var_os("PATH").unwrap());
    command
}

// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
fn compare(oracle: &mut Command, argv: &[&str], cwd: Option<&Path>, env: &[(&str, &str)]) {
    let request = Value::Array(vec![
        Value::Array(argv.iter().copied().map(Value::string).collect()),
        cwd.map_or(Value::Null, |p| Value::string(p.to_str().unwrap())),
        Value::object(env.iter().map(|&(k, v)| (k, Value::string(v))).collect()),
    ]);
    let input = json::dumps(&request, json::DUMPS_COMPACT);
    let response = oracle_batch::run(oracle, &format!("{input}\n"));
    let Parsed::Value(Value::Array(reply)) = &json::loads(&response, json::LOADS) else {
        panic!("invalid oracle reply: {response}");
    };
    let expected = match reply.as_slice() {
        [Value::Integer(code), stdout, stderr] => Outcome::Exited {
            code: Some(code.parse().unwrap()),
            stdout: stdout.as_str().unwrap().to_owned(),
            stderr: stderr.as_str().unwrap().to_owned(),
        },
        [_, _, Value::Integer(errno)] => {
            Outcome::NotStarted(std::io::Error::from_raw_os_error(errno.parse().unwrap()).kind())
        }
        _ => panic!("unexpected oracle reply: {response}"),
    };
    let args: Vec<_> = argv.iter().map(|&arg| arg.to_owned()).collect();
    let pairs: Vec<_> = env
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let actual = process::run(&args, cwd, &pairs, TIMEOUT);
    assert_eq!(actual, expected, "run {input}: {response}");
    if let Outcome::NotStarted(kind) = actual {
        assert_eq!(
            Value::string(spawn_error_code(kind)),
            reply[0],
            "{response}"
        );
    }
    let args: Vec<_> = args.into_iter().map(Into::into).collect();
    let pairs: Vec<_> = pairs
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    assert_eq!(
        process::run_os(&args, cwd, &pairs, TIMEOUT),
        expected,
        "run_os {input}: {response}"
    );
    if cwd.is_none() {
        assert_eq!(
            process::run_interruptible(argv, TIMEOUT, Some(env)),
            expected,
            "run_interruptible {input}: {response}"
        );
    }
    let expected = match expected {
        Outcome::Exited {
            code,
            stdout,
            stderr,
        } => SurrogateOutcome::Exited {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        },
        Outcome::NotStarted(kind) => SurrogateOutcome::NotStarted(kind),
        _ => unreachable!(),
    };
    assert_eq!(
        process::run_surrogateescape(&args, cwd, &pairs, TIMEOUT),
        expected,
        "run_surrogateescape {input}: {response}"
    );
}

// CPython 3.13, Modules/_posixsubprocess.c: child_exec
fn executable(path: &Path, body: &str, mode: u32) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
// CPython 3.13, Modules/_posixsubprocess.c: child_exec
fn exec_format_path_and_cwd() {
    let tmp = FixtureDir::new("agiw-exec-");
    let home = tmp.0.to_str().unwrap();
    let mut oracle = oracle(&tmp.0);
    for dir in ["bad", "denied", "good"] {
        fs::create_dir(tmp.0.join(dir)).unwrap();
    }
    let script = "#!/bin/sh\nprintf '%s' \"$1\"\nprintf warning >&2\nexit 7\n";
    executable(&tmp.0.join("good/probe"), script, 0o755);
    executable(&tmp.0.join("good/sh"), script, 0o755);
    let bad = tmp.0.join("bad/probe");
    executable(&bad, "echo \"[]\"\n", 0o755);
    executable(&tmp.0.join("denied/probe"), script, 0o644);
    executable(&tmp.0.join("probe"), "#!/bin/sh\nprintf current\n", 0o755);
    let env = [("HOME", home), ("TMPDIR", home)];
    compare(&mut oracle, &[bad.to_str().unwrap()], None, &env);
    compare(&mut oracle, &["sh", "-c", "printf default"], None, &env);
    let path = tmp.0.join("good");
    let env = [env[0], env[1], ("PATH", path.to_str().unwrap())];
    compare(&mut oracle, &["sh", "-c", "printf parent"], None, &env);
    compare(&mut oracle, &["probe", "child path"], None, &env);
    for cwd in ["missing", "probe"] {
        compare(
            &mut oracle,
            &[bad.to_str().unwrap()],
            Some(&tmp.0.join(cwd)),
            &env,
        );
    }
    compare(&mut oracle, &["./probe"], Some(&tmp.0), &env);
    let fixed = [
        "bad:good",
        "denied:good",
        "bad:denied",
        "denied:bad",
        "bad:missing",
        "missing:probe",
        "probe:missing",
        "denied:probe:missing",
        ":good",
        "",
    ];
    let seed = env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().unwrap());
    let count = env::var("AGIW_FUZZ_CASES").map_or(32, |s| s.parse().unwrap());
    let mut rng = fuzz_support::XorShift64Star::new(seed);
    let generated = (0..count).map(|_| {
        (0..=rng.below(6))
            .map(|_| *rng.choice(&["missing", "probe", "bad", "denied", "good", ""]))
            .collect::<Vec<_>>()
            .join(":")
    });
    for path in fixed.map(str::to_owned).into_iter().chain(generated) {
        let env = [env[0], env[1], ("PATH", &path)];
        compare(
            &mut oracle,
            &["probe", "arg with spaces"],
            Some(&tmp.0),
            &env,
        );
    }
}

#[test]
// CPython 3.13, Modules/_posixsubprocess.c: _close_open_fds
fn close_fds() {
    if env::var_os("AGIW_INHERITED_FDS").is_none() {
        let tmp = FixtureDir::new("agiw-fds-");
        let python = oracle_batch::python();
        let output = oracle_batch::run(
            Command::new(&python)
                .args(["-I", "-B", "-c", include_str!("process_inherit.pyfragment")])
                .arg(env::current_exe().unwrap())
                .args(["--exact", "close_fds", "--nocapture"])
                .current_dir(&tmp.0)
                .env_clear()
                .env("HOME", &tmp.0)
                .env("TMPDIR", &tmp.0)
                .env("PATH", python.parent().unwrap())
                .env("AGIW_INHERITED_FDS", "1"),
            "",
        );
        assert!(output.contains("1 passed"), "{output}");
        return;
    }
    let python = oracle_batch::python();
    let argv = [
        python.to_str().unwrap(),
        "-I",
        "-B",
        "-c",
        include_str!("process_fds.pyfragment"),
    ];
    let control = || oracle_batch::run(Command::new(&python).args(&argv[1..]), "");
    assert_eq!(control(), "[9, 50, 51]\n");
    let home = env::current_dir().unwrap();
    let mut oracle = oracle(&home);
    let home = home.to_str().unwrap();
    compare(
        &mut oracle,
        &argv,
        None,
        &[("HOME", home), ("TMPDIR", home)],
    );
    assert_eq!(
        process::run_interruptible(&argv, TIMEOUT, None),
        Outcome::Exited {
            code: Some(0),
            stdout: "[]\n".to_owned(),
            stderr: String::new()
        }
    );
    assert_eq!(control(), "[9, 50, 51]\n");
}

#[test]
// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, executable, preexec_fn, close_fds, pass_fds, cwd, env, *args)
fn environment_insertion_order() {
    let tmp = FixtureDir::new("agiw-env-");
    let mut oracle = oracle(&tmp.0);
    for env in [
        &[("AAA", "2"), ("ZZZ", "1")][..],
        &[("ZZZ", "1"), ("AAA", "2")],
        &[("ZZZ", "0"), ("AAA", "2"), ("ZZZ", "1")],
    ] {
        compare(&mut oracle, &["/usr/bin/env"], None, env);
    }
}

#[test]
fn analyzer_timeout_stops_descendants() {
    use agiw_orchestrator_mcp::fleet_jev_task::Invocation;
    let dir = FixtureDir::new("analyzer-");
    let result = Invocation {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "(echo started > started; /bin/sleep 0.7; echo done > done) & wait".into(),
        ],
        cwd: &dir.0,
        env: Value::Object(vec![]),
        timeout: 0.3,
    }
    .run();
    assert_eq!(result, SurrogateOutcome::TimedOut);
    assert!(dir.0.join("started").exists());
    std::thread::sleep(Duration::from_millis(800));
    assert!(!dir.0.join("done").exists());
}

#[test]
fn worker_forwards_ctrl_c_to_analyzer() {
    const FIXTURE: &str = "AGIW_ANALYZER_INTERRUPT_FIXTURE";
    let name = "worker_forwards_ctrl_c_to_analyzer";
    if let Some(dir) = env::var_os(FIXTURE).filter(|_| env::args().skip(1).eq(["--exact", name])) {
        agiw_posix_sys::exit_zero_on_sigint();
        let script = r#"
import os, signal, time
def interrupted(*args):
    open("handled", "w").close()
    raise SystemExit
signal.signal(signal.SIGINT, interrupted)
os.kill(os.getppid(), signal.SIGINT)
time.sleep(2)
"#;
        process::run_surrogateescape(
            &[
                oracle_batch::python().into_os_string(),
                "-IBc".into(),
                script.into(),
            ],
            Some(Path::new(&dir)),
            &[],
            TIMEOUT,
        );
        panic!("worker ignored Ctrl-C");
    }
    let dir = FixtureDir::new("analyzer-interrupt-");
    let mut worker = Command::new(env::current_exe().unwrap());
    worker.args(["--exact", name]);
    let output = sigint::command(worker)
        .env(FIXTURE, &dir.0)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    for _ in 0..100 {
        if dir.0.join("handled").exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("analyzer did not receive Ctrl-C");
}

#[test]
fn delayed_exits_are_reaped_without_another_sample() {
    let mut pids = Vec::new();
    let mut writers = Vec::new();
    for _ in 0..12 {
        // Hold the leader alive past the cleanup deadline, as after a failed kill.
        let mut child = process::BoundedChild::spawn(|| {
            Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
        })
        .unwrap();
        pids.push(child.id());
        writers.push(child.stdin.take().unwrap());
        child.reap_after_kill();
    }
    drop(writers);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        pids.retain(|&pid| match agiw_posix_sys::peek_pid_exit_code(pid) {
            Err(error) if error.raw_os_error() == Some(10) => false, // ECHILD
            Err(error) => panic!("waitid: {error}"),
            Ok(_) => true,
        });
        if pids.is_empty() || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(pids.len(), 0, "unreaped children");
}
