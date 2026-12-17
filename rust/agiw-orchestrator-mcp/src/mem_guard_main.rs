use agiw_orchestrator_mcp::checkout::checkout_root;
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::mem_guard_cli::{self as cli, Context, Inputs};
use agiw_orchestrator_mcp::mem_guard_common::bytes_or_none;
use agiw_orchestrator_mcp::mem_guard_events::osascript_args;
use agiw_orchestrator_mcp::mem_guard_policy::load_config_file;
use agiw_orchestrator_mcp::mem_guard_probes::{ProbeOptions, Probes};
use agiw_orchestrator_mcp::mem_guard_registry::Registry;
use agiw_orchestrator_mcp::{gpu_probe, process};
use std::cell::OnceCell;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Live {
    root: PathBuf,
    config_path: PathBuf,
    cfg: OnceCell<Value>,
    probes: OnceCell<Probes>,
}

// mem_guard.py: def __init__(self, *, state_root=None, config_path=None, cfg=None, probes=None, registry=None, notifier=None, clock=None, sleep=None, gpu=None, stdin=None, stdout=None, stderr=None)
fn clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("wall clock")
        .as_secs_f64()
}

// mem_guard_events.py: def __call__(self, title, body)
fn notify(title: &str, body: &str) {
    let args = osascript_args(&Value::string(title), &Value::string(body));
    let _ = run_notification(&args);
}

// mem_guard_events.py: def __call__(self, title, body)
fn run_notification(args: &[String]) -> process::Outcome {
    process::run_interruptible(args, Duration::from_secs(5), None)
}

impl Live {
    // mem_guard.py: def probes(self)
    fn probes(&self) -> &Probes {
        self.probes.get_or_init(|| {
            Probes::new(ProbeOptions {
                level_file: Some(cli::level_file(&self.root, clock, self.cfg())),
                memory_pressure: true,
                ..ProbeOptions::default()
            })
        })
    }
}

impl Inputs for Live {
    // mem_guard.py: def cfg(self)
    fn cfg(&self) -> &Value {
        self.cfg
            .get_or_init(|| load_config_file(&self.config_path, agiw_posix_sys::getuid()))
    }

    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu: Option<&Value>) -> Value {
        self.probes().read(gpu)
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, gpu: Option<&Value>) -> Vec<Value> {
        self.probes().consumers(None, gpu).unwrap_or_default()
    }

    // mem_guard.py: def _default_gpu()
    fn gpu(&self) -> Option<Value> {
        let (gpu, _) = gpu_probe::mac_gpu_with(
            |args, timeout| process::run_interruptible(args, timeout, None),
            None,
        );
        bytes_or_none(gpu.as_ref()?.get("allocatedBytes")).map(Value::integer)
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn sleep(&self, seconds: f64) {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while !self.interrupted() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }

    // mem_guard.py: def notifier(self)
    fn notifier(&self) -> Option<fn(&str, &str)> {
        Some(notify)
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn interrupted(&self) -> bool {
        agiw_posix_sys::interrupted()
    }
}

struct HookStdin(Option<std::fs::File>);

impl Read for HookStdin {
    // mem_guard.py: def _read_stdin(stream, limit)
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let input = match &mut self.0 {
            Some(file) => file,
            None => self.0.insert(std::fs::File::from(
                io::stdin().as_fd().try_clone_to_owned()?,
            )),
        };
        while !agiw_posix_sys::pipe_ready(input)? {
            if agiw_posix_sys::interrupted() {
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        input.read(buf)
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
fn main() -> ExitCode {
    let root = checkout_root(std::env::current_exe());
    let argv: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| agiw_orchestrator_mcp::python_str::fsdecode(&arg))
        .collect();
    let command = match argv.as_slice() {
        [separator, command, ..] if separator == "--" => Some(command.as_str()),
        _ => argv.first().map(String::as_str),
    };
    if matches!(command, Some("watch" | "hook")) {
        agiw_posix_sys::record_sigint();
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(agiw_orchestrator_mcp::http::THREAD_STACK)
        .spawn(move || sender.send(run(&root, &argv)).expect("main thread waits"))
        .expect("spawn mem-guard worker");
    receiver.recv().expect("worker finished")
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn home_dir(value: Option<std::ffi::OsString>) -> PathBuf {
    match value {
        Some(home) if home.is_empty() => PathBuf::from("/"),
        Some(home) => PathBuf::from(home),
        None => std::env::home_dir().expect("home directory"),
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
fn run(_checkout: &Path, argv: &[String]) -> ExitCode {
    let home = home_dir(std::env::var_os("HOME"));
    let root = home.join(".local/state/agiw/mem-guard");
    let live = Live {
        root: root.clone(),
        config_path: home.join(".config/agiw/mem-guard.json"),
        cfg: OnceCell::new(),
        probes: OnceCell::new(),
    };
    let ctx = Context {
        state_root: root.clone(),
        clock,
        registry: Registry::new(
            root,
            agiw_posix_sys::getuid(),
            i128::from(std::process::id()),
            clock,
        ),
        stdout: io::stdout().lock(),
        stderr: io::stderr().lock(),
    };
    let columns = std::env::var("COLUMNS")
        .ok()
        .filter(|s| agiw_orchestrator_mcp::python_str::int_from_str(s).is_some_and(|n| n > 0))
        .or_else(|| agiw_posix_sys::terminal_columns(&io::stdout()).map(|n| n.to_string()));
    let code = cli::main(argv, ctx, &live, HookStdin(None), columns.as_deref());
    ExitCode::from(u8::try_from(code).expect("mem-guard exit code"))
}

#[cfg(test)]
#[path = "../tests/checkout/mod.rs"]
mod checkout;

#[cfg(test)]
mod tests {
    use super::*;
    use agiw_orchestrator_mcp::process::Outcome;
    use agiw_orchestrator_mcp::urandom::mkdtemp;

    // CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
    fn test_binary() -> String {
        PathBuf::from(std::env::args_os().next().expect("test binary"))
            .canonicalize()
            .expect("test binary")
            .to_str()
            .expect("path")
            .into()
    }

    struct Home(PathBuf);

    impl Drop for Home {
        // CPython 3.13, Lib/tempfile.py: def cleanup(self)
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn compare(name: &str, oracle: &str) {
        let root = Home(mkdtemp("mem-guard-"));
        let env = [
            ("PATH".into(), std::env::var("PATH").expect("PATH")),
            ("TMPDIR".into(), root.0.to_str().expect("temp").into()),
            ("HOME".into(), root.0.to_str().expect("temp").into()),
            ("GUARD_TEST".into(), name.into()),
        ];
        let check = |args: &[String]| {
            let outcome = process::run(args, Some(&root.0), &env, Duration::from_secs(12));
            assert!(
                matches!(outcome, Outcome::Exited { code: Some(0), .. }),
                "{outcome:?}"
            );
            std::fs::read(root.0.join("result")).expect("result")
        };
        let driver = format!(
            r#"
import os, sys, pathlib
assert sys.implementation.name == "cpython" and sys.version_info[:3] == (3,13,18)
sys.path.insert(0, sys.argv[1])
{oracle}"#
        );
        let result = check(&[
            "python3".into(),
            "-IB".into(),
            "-c".into(),
            driver,
            checkout::root().to_str().expect("checkout").into(),
        ]);
        std::fs::remove_file(root.0.join("result")).expect("reset result");
        let rust = check(&[test_binary(), "--exact".into(), format!("tests::{name}")]);
        assert_eq!(rust, result);
    }

    #[test]
    // CPython 3.13, Lib/pathlib/_abc.py: def home(cls)
    fn empty_home_matches_python() {
        let name = "empty_home_matches_python";
        if std::env::var("GUARD_TEST").as_deref() == Ok(name) {
            std::fs::write(
                "result",
                home_dir(Some("".into())).as_os_str().as_encoded_bytes(),
            )
            .expect("result");
            return;
        }
        compare(
            name,
            r#"
from unittest.mock import patch
with patch.dict(os.environ, HOME=""):
    value = str(pathlib.Path.home())
    assert value == os.path.expanduser("~") == "/"
pathlib.Path("result").write_text(value)"#,
        );
    }

    #[test]
    // mem_guard_events.py: def __call__(self, title, body)
    fn notifier_inherits_environment_like_python() {
        let name = "notifier_inherits_environment_like_python";
        if std::env::var("GUARD_TEST").as_deref() == Ok(name) {
            let mut args = osascript_args(&Value::string("title"), &Value::string("body"));
            args.splice(
                0..1,
                [
                    "/bin/sh",
                    "-c",
                    r#"printf '%s\n' "$HOME" "$TMPDIR" "$GUARD_TEST" "$@""#,
                    "sh",
                ]
                .map(String::from),
            );
            let Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } = run_notification(&args)
            else {
                panic!("notification probe")
            };
            std::fs::write("result", stdout).expect("result");
            return;
        }
        compare(
            name,
            r#"
import mem_guard as g, subprocess
def runner(args, **kw):
    command = ["/bin/sh", "-c", 'printf "%s\\n" "$HOME" "$TMPDIR" "$GUARD_TEST" "$@"', "sh", *args[1:]]
    result = subprocess.run(command, **kw)
    pathlib.Path("result").write_text(result.stdout)
assert g.OsascriptNotifier(runner)("title", "body")
"#,
        );
    }

    #[test]
    // mem_guard_events.py: def __call__(self, title, body)
    fn interrupt_cancels_in_flight_notification() {
        let name = "interrupt_cancels_in_flight_notification";
        let shell = ": > ready; exec /bin/sleep 4";
        if std::env::var("GUARD_TEST").as_deref() == Ok(name) {
            agiw_posix_sys::record_sigint();
            let _ = run_notification(&["/bin/sh".into(), "-c".into(), shell.into()]);
            assert!(agiw_posix_sys::interrupted());
            return;
        }
        let root = Home(mkdtemp("mem-guard-"));
        let driver = r#"
import os, pathlib, signal, subprocess, sys, time
assert sys.implementation.name == "cpython" and sys.version_info[:3] == (3,13,18)
signal.signal(signal.SIGINT, signal.SIG_DFL)
oracle = '''
import subprocess, sys
sys.path.insert(0,sys.argv[1])
import mem_guard as g
def runner(args, **kw):
    subprocess.run(["/bin/sh", "-c", sys.argv[2]], **kw)
try:
    g.OsascriptNotifier(runner)("title", "body")
except KeyboardInterrupt:
    sys.exit(0)
sys.exit(1)
'''
for command in ([sys.executable, "-IB", "-c", oracle, *sys.argv[1:3]], sys.argv[3:]):
    ready = pathlib.Path("ready")
    with subprocess.Popen(command) as child:
        try:
            deadline = time.monotonic() + 4
            while not ready.exists():
                assert child.poll() is None and time.monotonic() < deadline
                time.sleep(.01)
            start = time.monotonic()
            child.send_signal(signal.SIGINT)
            assert child.wait(timeout=6) == 0
            assert time.monotonic() - start < 2
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    ready.unlink()
"#;
        let path = root.0.to_str().expect("temp");
        let outcome = process::run(
            &[
                "python3".into(),
                "-IB".into(),
                "-c".into(),
                driver.into(),
                checkout::root().to_str().expect("checkout").into(),
                shell.into(),
                test_binary(),
                "--exact".into(),
                format!("tests::{name}"),
            ],
            Some(&root.0),
            &[
                ("PATH".into(), std::env::var("PATH").expect("PATH")),
                ("GUARD_TEST".into(), name.into()),
                ("HOME".into(), path.into()),
                ("TMPDIR".into(), path.into()),
            ],
            Duration::from_secs(24),
        );
        assert!(
            matches!(outcome, Outcome::Exited { code: Some(0), .. }),
            "{outcome:?}"
        );
    }
}
