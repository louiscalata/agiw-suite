use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::mem_guard_cli::{self as cli, Context, Inputs};
use agiw_orchestrator_mcp::mem_guard_common::Error;
use agiw_orchestrator_mcp::mem_guard_registry::{Registry, Tree};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::token_hex;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SCRIPT: &str = r#"
import io, json, os, signal, sys
from pathlib import Path
assert sys.implementation.name == 'cpython' and sys.version_info[:3] == (3, 13, 18)
sys.path.insert(0, sys.argv[1])
import mem_guard as g
root = Path.home() / 'python'
cfg, samples = map(json.loads, sys.argv[2:4])
case, args = sys.argv[4], sys.argv[5:]
trace, now = [], 1000.125

class Probes:
    def read(self, gpu=None):
        return samples.pop(0)
    def consumers(self, gpu_alloc_bytes=None):
        trace.append(['consumers', now])
        return []

def sleep(seconds):
    global now
    now += seconds
    if root.is_symlink() or root.is_file():
        root.unlink()

out, err = io.StringIO(), io.StringIO()
clock = lambda: now
def kill(pid, sig):
    trace.append([pid, int(sig)])
    if case == 'failed' and pid == 43 and sig == signal.SIGCONT:
        raise PermissionError

tree = {pid: (ppid, os.getuid()) for pid, ppid in [(999999, 1), (42, 1), (43, 42)]}
registry = g.Registry(root, clock=clock, pid=999999, runner=lambda *a, **k: None, kill=kill)
registry.tree = lambda: tree
registry.identities = lambda pids: {
    pid: dict(uid=os.getuid(), ppid=tree[pid][0], startTime='fixture', comm='worker')
    for pid in pids if pid in tree
}
ctx = g.Context(state_root=root, registry=registry, cfg=cfg, probes=Probes(), clock=clock, sleep=sleep,
                gpu=lambda: None, notifier=lambda *args: trace.append(list(args)), stdout=out, stderr=err)
code = g.main(args, ctx)
print(json.dumps([code, out.getvalue(), err.getvalue(), trace]))
"#;

struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

thread_local! {
    static NOW: Cell<f64> = const { Cell::new(1000.125) };
    static TRACE: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

// mem_guard.py: def tick(self, state=None)
fn clock() -> f64 {
    NOW.get()
}

// mem_guard.py: def _notify(self, body)
fn notify(title: &str, body: &str) {
    TRACE.with_borrow_mut(|calls| {
        calls.push(Value::Array(vec![
            Value::string(title),
            Value::string(body),
        ]));
    });
}

// mem_guard.py: def tree(self)
fn tree() -> Option<Tree> {
    let uid = i128::from(agiw_posix_sys::getuid());
    Some(Tree::from([
        (999999, (1, uid)),
        (42, (1, uid)),
        (43, (42, uid)),
    ]))
}

// mem_guard.py: def identities(self, pids)
fn identities(pids: &[i128]) -> Option<BTreeMap<i128, Value>> {
    let tree = tree()?;
    Some(
        pids.iter()
            .filter_map(|pid| {
                let &(ppid, uid) = tree.get(pid)?;
                Some((
                    *pid,
                    Value::object(vec![
                        ("uid", Value::integer(uid)),
                        ("ppid", Value::integer(ppid)),
                        ("startTime", Value::string("fixture")),
                        ("comm", Value::string("worker")),
                    ]),
                ))
            })
            .collect(),
    )
}

// mem_guard.py: def _signal(self, pid, sig)
fn signal(pid: i32, sig: i32) -> std::io::Result<()> {
    TRACE.with_borrow_mut(|calls| {
        calls.push(Value::Array(vec![
            Value::integer(pid.into()),
            Value::integer(sig.into()),
        ]));
    });
    Ok(())
}

// mem_guard.py: def _signal(self, pid, sig)
fn refusal(pid: i32, sig: i32) -> std::io::Result<()> {
    signal(pid, sig)?;
    if pid == 43 && sig == agiw_posix_sys::SIGCONT {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

struct Fixture {
    root: PathBuf,
    cfg: Value,
    samples: RefCell<std::vec::IntoIter<Value>>,
}

impl Inputs for Fixture {
    // mem_guard.py: def cfg(self)
    fn cfg(&self) -> Result<&Value, Error> {
        Ok(&self.cfg)
    }

    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, _: Option<&Value>) -> Result<Value, Error> {
        Ok(self.samples.borrow_mut().next().expect("sample"))
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, _: Option<&Value>) -> Vec<Value> {
        TRACE.with_borrow_mut(|calls| {
            calls.push(Value::Array(vec![
                Value::string("consumers"),
                Value::Float(clock()),
            ]));
        });
        Vec::new()
    }

    // mem_guard.py: def _default_gpu()
    fn gpu(&self) -> Option<Value> {
        None
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn sleep(&self, seconds: f64) {
        NOW.set(clock() + seconds);
        if self.root.is_symlink() || self.root.is_file() {
            fs::remove_file(&self.root).expect("repair state path");
        }
    }

    // mem_guard.py: def notifier(self)
    fn notifier(&self) -> Option<fn(&str, &str)> {
        Some(notify)
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
fn oracle(home: &Path, case: &str, cfg: &Value, states: &[Value], args: &[String]) -> Value {
    let mut child = ChildGuard(
        Command::new("python3")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home)
            .args(["-I", "-B", "-c", SCRIPT])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .arg(json::dumps(cfg, json::DUMPS_COMPACT))
            .arg(json::dumps(
                &Value::Array(states.to_vec()),
                json::DUMPS_COMPACT,
            ))
            .arg(case)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python oracle"),
    );
    let mut text = String::new();
    child
        .0
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut text)
        .expect("reply");
    assert!(child.0.wait().expect("oracle exit").success());
    let Parsed::Value(reply) = json::loads(&text, json::LOADS) else {
        panic!("oracle output {text:?}");
    };
    reply
}

// mem_guard.py: def main(argv=None, ctx=None)
fn check(case: &str, args: &[&str], percentages: &[i128]) -> String {
    let path = std::env::temp_dir().join(format!("mem-guard-watch-{}", token_hex(12).unwrap()));
    fs::create_dir(&path).expect("private home");
    let home = Home(path);
    let python = home.0.join("python");
    let root = home.0.join("rust");
    for path in [&python, &root] {
        match case {
            "symlink" => std::os::unix::fs::symlink(&home.0, path).expect("state symlink"),
            "file" => fs::write(path, b"").expect("state file"),
            "registered" => {
                fs::create_dir_all(path.join("pausable")).expect("entries");
                let entry = r#"{"schemaVersion":1,"pid":42,"label":"job","startTime":"fixture","comm":"worker"}"#;
                fs::write(path.join("pausable/42.json"), entry).expect("register");
            }
            "dead" | "failed" => {
                fs::create_dir(path).expect("state");
                fs::write(
                    path.join("paused.json"),
                    r#"{"schemaVersion":1,"jobs":[{
                    "pid":42,"label":"job","startTime":"fixture","comm":"worker",
                    "pausedAt":990.0,"resumeBy":1100.0,"pauser":{"pid":88,"startTime":"gone"},
                    "members":[{"pid":42,"startTime":"fixture","comm":"worker"},
                               {"pid":43,"startTime":"fixture","comm":"worker"}]
                }]}"#,
                )
                .expect("paused");
            }
            _ => panic!("unknown case"),
        }
    }
    let args: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    let cfg = Value::object(vec![
        ("pause_after_seconds", Value::Float(1.0)),
        ("resume_after_seconds", Value::Float(1.0)),
        ("max_pause_seconds", Value::Float(60.0)),
    ]);
    let samples: Vec<_> = percentages
        .iter()
        .map(|&percent| {
            Value::object(vec![
                ("levelSource", Value::string("memory_pressure")),
                ("availablePercent", Value::integer(percent)),
                ("consumers", Value::Array(Vec::new())),
            ])
        })
        .collect();
    let expected = oracle(&home.0, case, &cfg, &samples, &args);
    NOW.set(1000.125);
    TRACE.with_borrow_mut(Vec::clear);
    let fixture = Fixture {
        root: root.clone(),
        cfg,
        samples: RefCell::new(samples.into_iter()),
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let ctx = Context {
        state_root: root.clone(),
        clock,
        registry: Registry::new(root.clone(), agiw_posix_sys::getuid(), 999999, clock)
            .with_processes(
                tree,
                identities,
                if case == "failed" { refusal } else { signal },
            ),
        stdout: &mut out,
        stderr: &mut err,
    };
    let code = cli::main(&args, ctx, &fixture, std::io::empty(), Some("80"));
    assert_eq!(code, i32::from(case == "failed"));
    let actual = Value::Array(vec![
        Value::integer(code.into()),
        Value::string(String::from_utf8(out).expect("stdout")),
        Value::string(String::from_utf8(err).expect("stderr")),
        Value::Array(TRACE.take()),
    ]);
    assert_eq!(actual, expected, "{case}");
    let read = |dir: &Path, name: &str| match fs::read_to_string(dir.join(name)) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("read {name}: {error}"),
    };
    for name in ["events.jsonl", "paused.json", "pausable/42.json"] {
        assert_eq!(read(&root, name), read(&python, name), "{case}: {name}");
    }
    assert_eq!(root.join("paused.json").exists(), case == "failed");
    read(&root, "events.jsonl").unwrap_or_default()
}

#[test]
// mem_guard.py: def tick(self, state=None)
fn watch_retries_transition_after_journal_refusal() {
    let journal = check("symlink", &["watch", "--ticks", "2"], &[5, 5]);
    assert!(journal.contains(r#""to": "critical""#));
}

#[test]
// mem_guard.py: def tick(self, state=None)
fn watch_keeps_transition_after_journal_os_error() {
    let journal = check("file", &["watch", "--ticks", "2"], &[5, 5]);
    assert!(journal.is_empty());
}

#[test]
// mem_guard.py: def _relief(self, level, now, events)
fn watch_resumes_members_after_recovery() {
    let journal = check("registered", &["watch", "--ticks", "4"], &[5, 5, 90, 90]);
    assert!(journal.contains(r#""why": "recovered""#));
    assert!(journal.contains(r#""members": 2"#));
}

#[test]
// mem_guard.py: def _relief(self, level, now, events)
fn watch_resumes_members_at_limit() {
    let journal = check(
        "registered",
        &["watch", "--ticks", "4", "--interval", "60"],
        &[5, 5, 5, 5],
    );
    assert!(journal.contains(r#""why": "limit""#));
    assert!(journal.contains(r#""members": 2"#));
}

#[test]
// mem_guard.py: def resume_overdue(self)
fn resume_overdue_recovers_dead_pauser_before_deadline() {
    let journal = check("dead", &["resume-overdue"], &[]);
    assert!(journal.contains(r#""why": "overdue""#));
}

#[test]
// mem_guard.py: def _cmd_resume_all(ctx)
fn resume_all_reports_failed_member_and_keeps_it_for_retry() {
    let journal = check("failed", &["resume-all"], &[]);
    assert!(journal.contains(r#""notContinued": [43]"#));
}
