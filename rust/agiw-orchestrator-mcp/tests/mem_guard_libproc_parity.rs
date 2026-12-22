use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::mem_guard_registry::{registration_entry, registration_tree};
use agiw_orchestrator_mcp::process::{self, Outcome};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::path::PathBuf;
use std::time::Duration;

struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    // mem_guard.py: def main(argv=None, ctx=None)
    fn run(&self, argv: &[String]) -> Outcome {
        let env = [
            ("PATH".into(), std::env::var("PATH").expect("PATH")),
            ("HOME".into(), self.0.to_str().expect("home").to_owned()),
            ("TMPDIR".into(), self.0.to_str().expect("tmpdir").to_owned()),
        ];
        process::run(argv, Some(&self.0), &env, Duration::from_secs(35))
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn python(&self, script: &str, args: &[&str]) -> Outcome {
        let mut argv = vec![
            "python3".into(),
            "-IB".into(),
            "-c".into(),
            format!("import sys\nassert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3, 13, 18)\nsys.path.insert(0, sys.argv[1])\nimport mem_guard as g\n{script}"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../..").into(),
        ];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        self.run(&argv)
    }
}

#[test]
// mem_guard.py: def _sources_failed(self)
fn registration_source_errors_match_python() {
    let home = Home(mkdtemp("mem-guard-sources-").expect("mkdtemp"));
    let expected = home.python(
        r#"
r = g.Registry(pid=42, uid=501)
r.identities = lambda pids: None
for tree in (None, {42: (50, 501), 99: (50, 501)}):
    r.tree = lambda: tree
    try:
        r.register(99, "job")
    except g.RegistryError as e:
        print(type(e).__name__.upper(), str(e))
"#,
        &[],
    );
    let mut stdout = String::new();
    let libproc = cfg!(target_os = "macos");
    for error in [
        registration_tree(99, 42, None, &Default::default(), libproc).expect_err("table"),
        registration_entry(99, &Value::string("job"), None, 501, 0.0, libproc)
            .expect_err("identity"),
    ] {
        stdout.push_str(&format!("{} {}\n", error.code(), error.text()));
    }
    assert_eq!(
        expected,
        Outcome::Exited {
            code: Some(0),
            stdout,
            stderr: String::new()
        }
    );
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard.py: def _cmd_register(ctx, args)
fn live_register_matches_python_without_ps() {
    let python = Home(mkdtemp("mem-guard-python-").expect("mkdtemp"));
    let rust = Home(mkdtemp("mem-guard-rust-").expect("mkdtemp"));
    let child = start_job(&rust);
    let pid = child.0.id().to_string();
    let args = ["register", "--pid", &pid, "--label", "job", "--json"];
    let expected = python.python(
        r#"
ctx = g.Context()
assert ctx.registry._procs is not None
ctx.registry._runner = lambda *a, **kw: None
sys.exit(g.main(sys.argv[2:], ctx))
"#,
        &args,
    );
    assert!(
        matches!(expected, Outcome::Exited { code: Some(0), .. }),
        "{expected:?}"
    );
    let mut argv = vec![env!("CARGO_BIN_EXE_mem-guard").to_owned()];
    argv.extend(args.map(str::to_owned));
    assert_eq!(rust.run(&argv), expected);
}

#[cfg(target_os = "macos")]
// mem_guard.py: def _cmd_register(ctx, args)
fn start_job(home: &Home) -> process::ChildGuard {
    process::ChildGuard(
        std::process::Command::new("/bin/sleep")
            .arg("120")
            .env_clear()
            .env("HOME", &home.0)
            .current_dir(&home.0)
            .spawn()
            .expect("spawn owned job"),
    )
}

#[cfg(target_os = "macos")]
// mem_guard_probes.py: def short(self, pid)
fn check_job(home: &Home, pid: i32, stopped: bool) {
    let outcome = home.python(
        r#"
import os, time
pid, stopped = int(sys.argv[2]), sys.argv[3] == "true"
procs = g.default_procs()
deadline = time.monotonic() + 2
while True:
    state, info = procs.short(pid)
    assert state == "ok" and info[:2] == (os.getppid(), os.getuid())
    if (info[3] == g.SSTOP) == stopped:
        break
    assert time.monotonic() < deadline
    time.sleep(0.01)
print(procs.path(pid) or "")
"#,
        &[&pid.to_string(), &stopped.to_string()],
    );
    let path = agiw_posix_sys::process_path(pid).unwrap_or_default();
    assert_eq!(
        outcome,
        Outcome::Exited {
            code: Some(0),
            stdout: format!("{}\n", path.to_string_lossy()),
            stderr: String::new(),
        }
    );
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard.py: def resume_overdue(self)
fn live_recovery_matches_python_after_pauser_exit() {
    let home = Home(mkdtemp("mem-guard-recovery-").expect("mkdtemp"));
    let child = start_job(&home);
    let pid = i32::try_from(child.0.id()).expect("job pid");
    let paused = home.0.join(".local/state/agiw/mem-guard/paused.json");
    for command in ["resume-all", "resume-overdue"] {
        let setup = home.python(
            r#"
import os, signal
pid = int(sys.argv[2])
def stop(target, sig):
    assert target == pid and pid > 1 and sig == signal.SIGSTOP
    os.kill(target, sig)
r = g.Registry(kill=stop)
r._runner = lambda *a, **kw: None
r.register(pid, "job")
job, = r.pause_all(max_pause_seconds=3600)
assert job["pauser"]["pid"] == os.getpid()
assert [m["pid"] for m in job["members"]] == [pid]
"#,
            &[&pid.to_string()],
        );
        assert_eq!(
            setup,
            Outcome::Exited {
                code: Some(0),
                stdout: String::new(),
                stderr: String::new()
            }
        );
        let record = std::fs::read(&paused).expect("recovery record");
        check_job(&home, pid, true);
        let expected = home.python("sys.exit(g.main(sys.argv[2:]))", &[command]);
        assert!(
            matches!(expected, Outcome::Exited { code: Some(0), .. }),
            "{expected:?}"
        );
        assert!(!paused.exists());
        check_job(&home, pid, false);
        std::fs::write(&paused, record).expect("restore identical recovery record");
        agiw_posix_sys::kill(pid, agiw_posix_sys::SIGSTOP).expect("stop owned job");
        check_job(&home, pid, true);
        let actual = home.run(&[env!("CARGO_BIN_EXE_mem-guard").into(), command.into()]);
        assert_eq!(actual, expected);
        assert!(!paused.exists());
        check_job(&home, pid, false);
    }
}

#[cfg(target_os = "macos")]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_signal(home: &Home, job: Option<&process::ChildGuard>, python: bool) -> Outcome {
    home.python(
        r#"
import json, os, select, signal, subprocess, time
pid = int(sys.argv[2]) if sys.argv[2] else None
program, ignore = sys.argv[3], pid is None
argv = [sys.executable, '-Bu', g.__file__] if program == 'python' else [program]
argv += ['watch','--interval','3600'] if ignore else ['--','watch','--interval','3600']
g.CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
g.CONFIG_PATH.write_text('{"notifications":false}')
signal.signal(signal.SIGINT, signal.SIG_IGN if ignore else signal.SIG_DFL)
def stop(target, sig):
    assert target == pid and pid > 1 and sig == signal.SIGSTOP
    os.kill(target, sig)
with subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
    try:
        assert select.select([child.stdout], [], [], 20)[0]
        assert json.loads(child.stdout.readline())["type"] == "level"
        if not ignore:
            registry = g.Registry(kill=stop)
            registry.register(pid, "job")
            job, = registry.pause_all(max_pause_seconds=3600)
            assert [m["pid"] for m in job["members"]] == [pid]
            deadline = time.monotonic() + 1
            while g.default_procs().short(pid)[1][3] != g.SSTOP:
                assert time.monotonic() < deadline
                time.sleep(.01)
        child.send_signal(signal.SIGINT)
        if ignore:
            try:
                child.wait(timeout=.5)
            except subprocess.TimeoutExpired:
                pass
            else:
                raise AssertionError("inherited SIG_IGN was replaced")
        else:
            out, err = child.communicate(timeout=8)
            assert child.returncode == 0 and err == b""
            event = json.loads(out.splitlines()[-1])
            assert event["why"] == "shutdown" and event["jobs"][0]["pid"] == pid
            assert not registry.paused_path.exists()
            print(json.dumps(event, sort_keys=True))
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
"#,
        &[
            &job.map(|child| child.0.id().to_string())
                .unwrap_or_default(),
            if python {
                "python"
            } else {
                env!("CARGO_BIN_EXE_mem-guard")
            },
        ],
    )
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_shutdown_continues_owned_member() {
    let home = Home(mkdtemp("mem-guard-watch-").expect("mkdtemp"));
    let job = start_job(&home);
    let pid = i32::try_from(job.0.id()).expect("job pid");
    let run = |python| {
        let home = Home(mkdtemp("mem-guard-watch-").expect("mkdtemp"));
        let output = watch_signal(&home, Some(&job), python);
        assert!(
            matches!(output, Outcome::Exited { code: Some(0), .. }),
            "{output:?}"
        );
        check_job(&home, pid, false);
        output
    };
    let expected = run(true);
    assert_eq!(run(false), expected);
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_preserves_inherited_ignore() {
    let home = Home(mkdtemp("mem-guard-ignore-").expect("mkdtemp"));
    let expected = watch_signal(&home, None, true);
    assert_eq!(
        expected,
        Outcome::Exited {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new()
        }
    );
    assert_eq!(watch_signal(&home, None, false), expected);
}
