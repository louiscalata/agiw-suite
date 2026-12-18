#![cfg(target_os = "linux")]
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common as common;
use agiw_orchestrator_mcp::mem_guard_registry::Registry;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const ORACLE: &str = r#"
import json, os, subprocess, sys, time
sys.path.insert(0, sys.argv[1])
import mem_guard as g
root, guard, job, child = sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
watched = [int(p) for p in sys.argv[6].split(",")]
clock = [1765800000.12345]
reg = g.Registry(root, runner=subprocess.run, uid=os.getuid(), pid=guard, clock=lambda: clock[0])
out = []
def state():
    time.sleep(0.2)
    found = []
    for pid in watched:
        with open(f"/proc/{pid}/stat") as stat:
            found.append(stat.read().rsplit(") ", 1)[1][0])
    return found
def step(fn):
    try:
        result = fn()
    except Exception as exc:
        result = [type(exc).__name__.upper(), str(exc)]
    out.append([result, state()])
start = lambda pid: reg.identities([pid])[pid]["startTime"]
step(lambda: reg.register(guard, "guard"))
step(lambda: reg.register(1, "init"))
step(lambda: reg.register("abc", "text"))
step(lambda: reg.register(job, "job"))
step(lambda: reg.register(job, "again"))
step(lambda: reg.register(child, "child"))
step(lambda: reg.list_pausable())
step(lambda: reg.pause_all())
step(lambda: reg.paused())
step(lambda: reg.pause_all())
step(lambda: reg.resume_overdue())
clock[0] += 100000.0
step(lambda: reg.resume_overdue())
step(lambda: reg.hold([(job, start(job))], 60.0))
step(lambda: reg.list_pausable())
step(lambda: reg.pause_all())
step(lambda: reg.paused_jobs())
step(lambda: reg.resume([child]))
step(lambda: reg.pause_all(max_pause_seconds=120.0))
step(lambda: reg.resume())
step(lambda: reg.unregister(job))
step(lambda: reg.unregister(job))
step(lambda: reg.list_pausable())
step(lambda: reg.has_entries())
step(lambda: reg.stop_pausing())
step(lambda: reg.pause_all())
print(json.dumps(out, sort_keys=True, separators=(",", ":")))
"#;

static CLOCK: AtomicU64 = AtomicU64::new(0);

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Modules/timemodule.c: static PyObject *time_time(PyObject *self, PyObject *unused)
fn clock() -> f64 {
    f64::from_bits(CLOCK.load(Ordering::SeqCst))
}

// Linux proc(5): /proc/pid/task/tid/children
fn children(pid: u32, count: usize) -> Vec<u32> {
    for _ in 0..500 {
        let text =
            std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
        let found: Vec<u32> = text
            .split_whitespace()
            .map(|n| n.parse().expect("pid"))
            .collect();
        if found.len() == count {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("process {pid} did not start {count} children")
}

// Linux proc(5): /proc/pid/stat
fn command(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .expect("comm")
        .trim()
        .to_string()
}

// Linux proc(5): /proc/pid/stat
fn states(watched: &[u32]) -> Value {
    std::thread::sleep(std::time::Duration::from_millis(200));
    Value::Array(
        watched
            .iter()
            .map(|pid| {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("stat");
                let (_, rest) = stat.rsplit_once(") ").expect("stat fields");
                Value::string(rest[..1].to_string())
            })
            .collect(),
    )
}

struct Tree {
    shell: Child,
    roles: BTreeMap<u32, &'static str>,
    guard: u32,
    job: u32,
    child: u32,
    watched: Vec<u32>,
}

// POSIX.1-2017, Shell Command Language 2.9.3: Asynchronous Lists
fn spawn_tree() -> Tree {
    let shell = Command::new("/bin/sh")
        .process_group(0)
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .args([
            "-c",
            "sleep 1000 & /bin/sh -c 'sleep 1000 & sleep 1000 & wait' & wait",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tree");
    let mut tree = Tree {
        roles: BTreeMap::from([(shell.id(), "S")]),
        shell,
        guard: 0,
        job: 0,
        child: 0,
        watched: Vec::new(),
    };
    for _ in 0..500 {
        let top = children(tree.shell.id(), 2);
        let sleeping: Vec<u32> = top
            .iter()
            .copied()
            .filter(|p| command(*p) == "sleep")
            .collect();
        if let [guard] = sleeping[..] {
            tree.guard = guard;
            tree.job = top.into_iter().find(|p| *p != guard).expect("job");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_ne!(tree.guard, 0, "guard never became sleep");
    tree.roles.insert(tree.guard, "G");
    tree.roles.insert(tree.job, "J");
    let mut leaves = children(tree.job, 2);
    leaves.sort_unstable();
    tree.roles.insert(leaves[0], "c0");
    tree.roles.insert(leaves[1], "c1");
    for _ in 0..500 {
        if leaves.iter().all(|p| command(*p) == "sleep") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        leaves.iter().all(|p| command(*p) == "sleep"),
        "leaves never became sleep"
    );
    tree.child = leaves[0];
    tree.watched = vec![tree.job, leaves[0], leaves[1]];
    tree
}

impl Drop for Tree {
    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn drop(&mut self) {
        let group = -i32::try_from(self.shell.id()).expect("owned group");
        drop(agiw_posix_sys::kill(group, agiw_posix_sys::SIGCONT));
        drop(agiw_posix_sys::kill(group, agiw_posix_sys::SIGKILL));
        drop(self.shell.wait());
    }
}

// CPython 3.13, Lib/copy.py: def deepcopy(x, memo=None, _nil=[])
fn normalize(value: &Value, roles: &BTreeMap<u32, &'static str>, field: &str) -> Value {
    match value {
        Value::Integer(text) => match text.parse::<u32>().ok().and_then(|n| roles.get(&n)) {
            Some(role) if field != "count" => Value::string(role.to_string()),
            _ => value.clone(),
        },
        Value::String(_) if field == "startTime" => Value::string("<start>".to_string()),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| normalize(v, roles, field)).collect())
        }
        Value::Object(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.clone(), normalize(v, roles, k.as_str().unwrap())))
                .collect(),
        ),
        _ => value.clone(),
    }
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
fn fresh_root(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "agiw-registry-parity-{}-{name}",
        std::process::id()
    ));
    drop(std::fs::remove_dir_all(&base));
    std::fs::create_dir_all(&base).expect("temp base");
    base.join("state")
}

// mem_guard.py: class Registry
fn python_run(root: &Path, tree: &Tree) -> Vec<Value> {
    let watched: Vec<String> = tree.watched.iter().map(u32::to_string).collect();
    python_version::require_python();
    let output = Command::new(python_version::python())
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/bin:/usr/bin")
        .args([
            "-IB",
            "-c",
            ORACLE,
            repository_root().to_str().expect("utf-8 path"),
            root.to_str().expect("utf-8 path"),
            &tree.guard.to_string(),
            &tree.job.to_string(),
            &tree.child.to_string(),
            &watched.join(","),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("python oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("utf-8");
    match json::loads(text.trim(), json::LOADS) {
        Parsed::Value(Value::Array(steps)) => steps,
        _ => panic!("oracle output: {text}"),
    }
}

// mem_guard.py: class Registry
fn rust_run(root: &Path, tree: &Tree) -> Vec<Value> {
    CLOCK.store(1_765_800_000.123_45_f64.to_bits(), Ordering::SeqCst);
    let reg = Registry::new(
        root.to_path_buf(),
        agiw_posix_sys::getuid(),
        i128::from(tree.guard),
        clock,
    );
    let job = Value::integer(i128::from(tree.job));
    let child = i128::from(tree.child);
    let mut out = Vec::new();
    let mut step = |result: Result<Value, common::Error>| {
        let shown = result.unwrap_or_else(|error| {
            Value::Array(vec![
                Value::string(error.code()),
                Value::string(error.text()),
            ])
        });
        out.push(Value::Array(vec![shown, states(&tree.watched)]));
    };
    let list = |jobs: Vec<Value>| Value::Array(jobs);
    let unit = |_: ()| Value::Null;
    let start = |reg: &Registry| {
        let ids = reg.identities([i128::from(tree.job)]).expect("identities");
        ids[&i128::from(tree.job)]
            .get("startTime")
            .expect("start")
            .clone()
    };
    step(reg.register(
        &Value::integer(i128::from(tree.guard)),
        &Value::string("guard"),
    ));
    step(reg.register(&Value::integer(1), &Value::string("init")));
    step(reg.register(&Value::string("abc"), &Value::string("text")));
    step(reg.register(&job, &Value::string("job")));
    step(reg.register(&job, &Value::string("again")));
    step(reg.register(&Value::integer(child), &Value::string("child")));
    step(Ok(list(reg.list_pausable())));
    step(reg.pause_all(&[], None).map(list));
    step(Ok(list(reg.paused())));
    step(reg.pause_all(&[], None).map(list));
    step(reg.resume_overdue().map(list));
    CLOCK.store((clock() + 100_000.0).to_bits(), Ordering::SeqCst);
    step(reg.resume_overdue().map(list));
    step(reg.hold(&[(job.clone(), start(&reg))], 60.0).map(unit));
    step(Ok(list(reg.list_pausable())));
    step(reg.pause_all(&[], None).map(list));
    step(Ok(list(reg.paused_jobs())));
    step(
        reg.resume(Some(&std::collections::BTreeSet::from([child])), 2.0)
            .map(list),
    );
    step(reg.pause_all(&[], Some(120.0)).map(list));
    step(reg.resume(None, 2.0).map(list));
    step(reg.unregister(&job).map(Value::Bool));
    step(reg.unregister(&job).map(Value::Bool));
    step(Ok(list(reg.list_pausable())));
    step(Ok(Value::Bool(reg.has_entries())));
    reg.stop_pausing(2.0);
    step(Ok(Value::Null));
    step(reg.pause_all(&[], None).map(list));
    out
}

#[test]
fn registry_matches_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python_root = fresh_root("python");
    let python = python_run(&python_root, &python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust_root = fresh_root("rust");
    let rust = rust_run(&rust_root, &rust_tree);
    let rust_roles = rust_tree.roles.clone();
    drop(rust_tree);

    assert_eq!(python.len(), rust.len(), "step count");
    for (index, (expected, actual)) in python.iter().zip(&rust).enumerate() {
        let expected = json::dumps(
            &normalize(expected, &python_roles, ""),
            DUMPS_COMPACT_SORTED,
        );
        let actual = json::dumps(&normalize(actual, &rust_roles, ""), DUMPS_COMPACT_SORTED);
        assert_eq!(expected, actual, "step {index}");
    }
    for root in [python_root, rust_root] {
        drop(std::fs::remove_dir_all(root.parent().expect("base")));
    }
}

const WATCH_ORACLE: &str = r#"
import json, os, subprocess, sys, time
sys.path.insert(0, sys.argv[1])
import mem_guard as g
root, guard, job, child = sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
watched = [int(p) for p in sys.argv[6].split(",")]
plan = json.loads(sys.argv[7])
clock = [1765800000.0]
notes = []
reg = g.Registry(root, runner=subprocess.run, uid=os.getuid(), pid=guard, clock=lambda: clock[0])
reg.register(job, "job")
reg.register(child, "child")
dog = g.Watchdog(clock=lambda: clock[0], notifier=lambda title, body: notes.append([title, body]), registry=reg, cfg=plan["cfg"])
def state():
    time.sleep(0.2)
    found = []
    for pid in watched:
        with open(f"/proc/{pid}/stat") as stat:
            found.append(stat.read().rsplit(") ", 1)[1][0])
    return found
out = [[dog.startup_events, state()]]
for at, sample in plan["ticks"]:
    clock[0] = 1765800000.0 + at
    out.append([dog.tick(sample), state()])
out.append([dog.close(), state()])
with open(os.path.join(root, "events.jsonl")) as journal:
    lines = [json.loads(line) for line in journal]
print(json.dumps([out, notes, lines], sort_keys=True, separators=(",", ":")))
"#;

const WATCH_PLAN: &str = r#"{"cfg":{"pause_after_seconds":1,"resume_after_seconds":1,"max_pause_seconds":60},"ticks":[[0,{"levelSource":"sysctl","pressure":1,"ramBytes":68719476736,"availablePercent":90}],[1,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[2,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[3,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[70,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[80,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[81,{"levelSource":"sysctl","pressure":2,"ramBytes":68719476736,"availablePercent":30}],[82,{"levelSource":"sysctl","pressure":1,"ramBytes":68719476736,"availablePercent":90}],[84,{"levelSource":"sysctl","pressure":1,"ramBytes":68719476736,"availablePercent":90}],[90,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[92,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[200,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[202,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}],[203,{"levelSource":"sysctl","pressure":1,"ramBytes":68719476736,"availablePercent":90}],[205,{"levelSource":"sysctl","pressure":1,"ramBytes":68719476736,"availablePercent":90}],[206,{"levelSource":"sysctl","pressure":4,"ramBytes":68719476736,"availablePercent":5}]]}"#;

static WATCH_CLOCK: AtomicU64 = AtomicU64::new(0);
static NOTES: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());

// CPython 3.13, Modules/timemodule.c: static PyObject *time_time(PyObject *self, PyObject *unused)
fn watch_clock() -> f64 {
    f64::from_bits(WATCH_CLOCK.load(Ordering::SeqCst))
}

// CPython 3.13, Objects/listobject.c: static PyObject *list_append(PyListObject *self, PyObject *object)
fn record_note(title: &str, body: &str) {
    NOTES.lock().expect("notes").push(Value::Array(vec![
        Value::string(title),
        Value::string(body),
    ]));
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, *, cls=None, object_hook=None, parse_float=None, parse_int=None, parse_constant=None, object_pairs_hook=None, **kw)
fn parse(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        _ => panic!("json: {text}"),
    }
}

// mem_guard.py: class Watchdog
fn python_watch(root: &Path, tree: &Tree) -> Value {
    python_version::require_python();
    let watched: Vec<String> = tree.watched.iter().map(u32::to_string).collect();
    let output = Command::new(python_version::python())
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/bin:/usr/bin")
        .args([
            "-IB",
            "-c",
            WATCH_ORACLE,
            repository_root().to_str().expect("utf-8 path"),
            root.to_str().expect("utf-8 path"),
            &tree.guard.to_string(),
            &tree.job.to_string(),
            &tree.child.to_string(),
            &watched.join(","),
            WATCH_PLAN,
        ])
        .stdin(Stdio::null())
        .output()
        .expect("python oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    parse(String::from_utf8(output.stdout).expect("utf-8").trim())
}

// mem_guard.py: class Watchdog
fn rust_watch(root: &Path, tree: &Tree) -> Value {
    use agiw_orchestrator_mcp::mem_guard_watchdog::LiveWatchdog;
    WATCH_CLOCK.store(1_765_800_000.0_f64.to_bits(), Ordering::SeqCst);
    let plan = parse(WATCH_PLAN);
    let reg = Registry::new(
        root.to_path_buf(),
        agiw_posix_sys::getuid(),
        i128::from(tree.guard),
        watch_clock,
    );
    reg.register(&Value::integer(i128::from(tree.job)), &Value::string("job"))
        .expect("register job");
    reg.register(
        &Value::integer(i128::from(tree.child)),
        &Value::string("child"),
    )
    .expect("register child");
    let mut dog =
        LiveWatchdog::new(reg, plan.get("cfg"), watch_clock, Some(record_note)).expect("watchdog");
    let mut out = vec![Value::Array(vec![
        Value::Array(dog.startup_events.clone()),
        states(&tree.watched),
    ])];
    let Some(Value::Array(ticks)) = plan.get("ticks") else {
        panic!("plan ticks")
    };
    for tick in ticks {
        let Value::Array(pair) = tick else {
            panic!("tick pair")
        };
        let at = agiw_orchestrator_mcp::mem_guard_common::number(pair.first()).expect("time");
        WATCH_CLOCK.store((1_765_800_000.0 + at).to_bits(), Ordering::SeqCst);
        let events = dog.tick(&pair[1]);
        out.push(Value::Array(vec![
            Value::Array(events),
            states(&tree.watched),
        ]));
    }
    out.push(Value::Array(vec![
        Value::Array(dog.close(2.0)),
        states(&tree.watched),
    ]));
    let journal = std::fs::read_to_string(root.join("events.jsonl")).expect("journal");
    let lines = journal.lines().map(parse).collect();
    let notes = NOTES.lock().expect("notes").clone();
    Value::Array(vec![
        Value::Array(out),
        Value::Array(notes),
        Value::Array(lines),
    ])
}

#[test]
fn watchdog_matches_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python_root = fresh_root("watch-python");
    let python = python_watch(&python_root, &python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust_root = fresh_root("watch-rust");
    let rust = rust_watch(&rust_root, &rust_tree);
    let rust_roles = rust_tree.roles.clone();
    drop(rust_tree);

    let expected = json::dumps(&normalize(&python, &python_roles, ""), DUMPS_COMPACT_SORTED);
    let actual = json::dumps(&normalize(&rust, &rust_roles, ""), DUMPS_COMPACT_SORTED);
    assert_eq!(expected, actual);
    assert!(
        expected.contains("\"pause\"")
            && expected.contains("\"limit\"")
            && expected.contains("\"recovered\"")
    );
    for root in [python_root, rust_root] {
        drop(std::fs::remove_dir_all(root.parent().expect("base")));
    }
}

const CLI_ORACLE: &str = r#"
import argparse, io, json, os, subprocess, sys
sys.path.insert(0, sys.argv[1])
import mem_guard as g
root, guard, job, child = sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
clock = [1765800000.0]
reg = g.Registry(root, runner=subprocess.run, uid=os.getuid(), pid=guard, clock=lambda: clock[0])
out, err = io.StringIO(), io.StringIO()
ctx = g.Context(state_root=root, registry=reg, clock=lambda: clock[0], stdout=out, stderr=err)
steps = []
def step(fn):
    code = fn()
    steps.append([code, out.getvalue(), err.getvalue()])
    out.seek(0); out.truncate(); err.seek(0); err.truncate()
ns = argparse.Namespace
step(lambda: g._cmd_register(ctx, ns(pid=guard, label="guard", json=True)))
step(lambda: g._cmd_register(ctx, ns(pid=1, label="init", json=False)))
step(lambda: g._cmd_register(ctx, ns(pid=job, label="jobé", json=True)))
step(lambda: g._cmd_register(ctx, ns(pid=job, label="again", json=False)))
step(lambda: g._cmd_register(ctx, ns(pid=child, label="child", json=False)))
step(lambda: len(reg.pause_all()))
step(lambda: g._cmd_resume_all(ctx))
step(lambda: g._cmd_resume_all(ctx))
step(lambda: g._cmd_unregister(ctx, ns(pid=job)))
step(lambda: g._cmd_unregister(ctx, ns(pid=job)))
step(lambda: len(reg.pause_all()))
clock[0] += 100000.0
step(lambda: len(g._resume_overdue(ctx)))
step(lambda: len(g._resume_overdue(ctx)))
with open(os.path.join(root, "events.jsonl")) as journal:
    lines = [json.loads(line) for line in journal]
print(json.dumps([steps, lines], sort_keys=True, separators=(",", ":")))
"#;

static CLI_CLOCK: AtomicU64 = AtomicU64::new(0);

// CPython 3.13, Modules/timemodule.c: static PyObject *time_time(PyObject *self, PyObject *unused)
fn cli_clock() -> f64 {
    f64::from_bits(CLI_CLOCK.load(Ordering::SeqCst))
}

// CPython 3.13, Lib/re/__init__.py: def sub(pattern, repl, string, count=0, flags=0)
fn rename_pids(text: &str, roles: &BTreeMap<u32, &'static str>) -> String {
    let mut out = String::new();
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        match digits.parse::<u32>().ok().and_then(|n| roles.get(&n)) {
            Some(role) => out.push_str(role),
            None => out.push_str(digits),
        }
        digits.clear();
    };
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            flush(&mut digits, &mut out);
            out.push(c);
        }
    }
    flush(&mut digits, &mut out);
    out
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, *, cls=None, object_hook=None, parse_float=None, parse_int=None, parse_constant=None, object_pairs_hook=None, **kw)
fn normalize_output(text: &str, roles: &BTreeMap<u32, &'static str>) -> String {
    text.lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(value @ Value::Object(_)) => {
                json::dumps(&normalize(&value, roles, ""), DUMPS_COMPACT_SORTED)
            }
            _ => rename_pids(line, roles),
        })
        .collect::<Vec<String>>()
        .join("\n")
}

// mem_guard.py: def main(argv=None, ctx=None)
fn rust_cli(root: &Path, tree: &Tree) -> Value {
    use agiw_orchestrator_mcp::mem_guard_cli::{
        cmd_register, cmd_resume_all, cmd_unregister, resume_overdue, Context,
    };
    CLI_CLOCK.store(1_765_800_000.0_f64.to_bits(), Ordering::SeqCst);
    let registry = Registry::new(
        root.to_path_buf(),
        agiw_posix_sys::getuid(),
        i128::from(tree.guard),
        cli_clock,
    );
    let mut ctx = Context {
        state_root: root.to_path_buf(),
        clock: cli_clock,
        registry,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let mut steps = Vec::new();
    let mut step = |ctx: &mut Context<Vec<u8>, Vec<u8>>, code: i128| {
        let out = String::from_utf8(std::mem::take(&mut ctx.stdout)).expect("utf-8");
        let err = String::from_utf8(std::mem::take(&mut ctx.stderr)).expect("utf-8");
        steps.push(Value::Array(vec![
            Value::integer(code),
            Value::string(out),
            Value::string(err),
        ]));
    };
    let pid = |n: u32| Value::integer(i128::from(n));
    let code = cmd_register(&mut ctx, &pid(tree.guard), &Value::string("guard"), true);
    step(&mut ctx, code.into());
    let code = cmd_register(&mut ctx, &Value::integer(1), &Value::string("init"), false);
    step(&mut ctx, code.into());
    let code = cmd_register(&mut ctx, &pid(tree.job), &Value::string("job\u{e9}"), true);
    step(&mut ctx, code.into());
    let code = cmd_register(&mut ctx, &pid(tree.job), &Value::string("again"), false);
    step(&mut ctx, code.into());
    let code = cmd_register(&mut ctx, &pid(tree.child), &Value::string("child"), false);
    step(&mut ctx, code.into());
    let paused = ctx.registry.pause_all(&[], None).expect("pause").len();
    step(&mut ctx, paused as i128);
    let code = cmd_resume_all(&mut ctx).expect("resume-all");
    step(&mut ctx, code.into());
    let code = cmd_resume_all(&mut ctx).expect("resume-all");
    step(&mut ctx, code.into());
    let code = cmd_unregister(&mut ctx, &pid(tree.job));
    step(&mut ctx, code.into());
    let code = cmd_unregister(&mut ctx, &pid(tree.job));
    step(&mut ctx, code.into());
    let paused = ctx.registry.pause_all(&[], None).expect("pause").len();
    step(&mut ctx, paused as i128);
    CLI_CLOCK.store((cli_clock() + 100_000.0).to_bits(), Ordering::SeqCst);
    let resumed = resume_overdue(&mut ctx, false).expect("overdue").len();
    step(&mut ctx, resumed as i128);
    let resumed = resume_overdue(&mut ctx, false).expect("overdue").len();
    step(&mut ctx, resumed as i128);
    let journal = std::fs::read_to_string(root.join("events.jsonl")).expect("journal");
    Value::Array(vec![
        Value::Array(steps),
        Value::Array(journal.lines().map(parse).collect()),
    ])
}

// mem_guard.py: def main(argv=None, ctx=None)
fn python_cli(root: &Path, tree: &Tree) -> Value {
    python_version::require_python();
    let output = Command::new(python_version::python())
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/bin:/usr/bin")
        .args([
            "-IB",
            "-c",
            CLI_ORACLE,
            repository_root().to_str().expect("utf-8 path"),
            root.to_str().expect("utf-8 path"),
            &tree.guard.to_string(),
            &tree.job.to_string(),
            &tree.child.to_string(),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("python oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    parse(String::from_utf8(output.stdout).expect("utf-8").trim())
}

// mem_guard.py: def main(argv=None, ctx=None)
fn shown_cli(result: &Value, roles: &BTreeMap<u32, &'static str>) -> Vec<String> {
    let Value::Array(parts) = result else {
        panic!("cli transcript")
    };
    let Value::Array(steps) = &parts[0] else {
        panic!("steps")
    };
    let mut shown: Vec<String> = steps
        .iter()
        .map(|step| {
            let Value::Array(fields) = step else {
                panic!("step")
            };
            let text = |value: &Value| match value {
                Value::String(text) => normalize_output(text.as_str().unwrap(), roles),
                _ => panic!("output text"),
            };
            format!(
                "{} | {} | {}",
                json::dumps(&fields[0], DUMPS_COMPACT_SORTED),
                text(&fields[1]),
                text(&fields[2])
            )
        })
        .collect();
    shown.push(json::dumps(
        &normalize(&parts[1], roles, ""),
        DUMPS_COMPACT_SORTED,
    ));
    shown
}

#[test]
fn cli_commands_match_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python_root = fresh_root("cli-python");
    let python = python_cli(&python_root, &python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust_root = fresh_root("cli-rust");
    let rust = rust_cli(&rust_root, &rust_tree);
    let rust_roles = rust_tree.roles.clone();
    drop(rust_tree);

    let expected = shown_cli(&python, &python_roles);
    let actual = shown_cli(&rust, &rust_roles);
    assert_eq!(expected, actual);
    assert!(expected
        .iter()
        .any(|line| line.contains("resumed 2 paused jobs")));
    for root in [python_root, rust_root] {
        drop(std::fs::remove_dir_all(root.parent().expect("base")));
    }
}
