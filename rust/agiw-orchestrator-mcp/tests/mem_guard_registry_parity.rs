#![cfg(target_os = "linux")]
pub mod oracle_io;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common as common;
use agiw_orchestrator_mcp::mem_guard_registry::Registry;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use oracle_io::Oracle;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

const ORACLE: &str = r#"
clock = [1765800000.12345]
out = []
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

// mem_guard.py: def main(argv=None, ctx=None)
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

// mem_guard.py: def _identities_ps(self, wanted)
fn ps(pid: u32, field: &str) -> String {
    let output = Command::new("/bin/ps")
        .env_clear()
        .args(["-o", field, "-p", &pid.to_string()])
        .output()
        .expect("inspect fixture process");
    assert!(output.status.success(), "fixture process {pid} missing");
    String::from_utf8(output.stdout)
        .expect("ps output")
        .trim()
        .to_owned()
}

// mem_guard.py: def _stop_member(self, member, root_pid, tree)
fn states(watched: &[u32]) -> Value {
    std::thread::sleep(std::time::Duration::from_millis(200));
    Value::Array(
        watched
            .iter()
            .map(|pid| Value::string(&ps(*pid, "stat=")[..1]))
            .collect(),
    )
}

struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

// CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
fn sleep(home: &Path) -> ChildGuard {
    ChildGuard(
        Command::new("/bin/sleep")
            .arg("1000")
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep"),
    )
}

struct LeafGroup {
    leader: ChildGuard,
}

impl LeafGroup {
    // mem_guard.py: def _signal(self, pid, sig)
    fn signal(&self, sig: i32) -> std::io::Result<()> {
        let group = i32::try_from(self.leader.0.id()).expect("owned leader pid");
        assert!(group > 1, "invalid leaf group");
        agiw_posix_sys::kill(-group, sig)
    }
}

impl Drop for LeafGroup {
    // CPython 3.13, Lib/subprocess.py: def kill(self)
    fn drop(&mut self) {
        self.signal(agiw_posix_sys::SIGKILL)
            .expect("stop owned leaf group before reaping leader");
    }
}

struct Tree {
    launcher: Oracle,
    leaves: [(u32, LeafGroup); 2],
    _guard: ChildGuard,
    home: Home,
    source: Registry,
    roles: BTreeMap<u32, &'static str>,
    guard: u32,
    job: u32,
    child: u32,
    watched: Vec<u32>,
}

thread_local! {
    static ACTIVE: RefCell<Weak<Tree>> = const { RefCell::new(Weak::new()) };
}

// mem_guard.py: def _signal(self, pid, sig)
fn active() -> Rc<Tree> {
    ACTIVE.with_borrow(|tree| {
        tree.upgrade()
            .expect("registry called without an owned tree")
    })
}

impl Tree {
    // mem_guard.py: def _signal(self, pid, sig)
    fn signal(&self, pid: i32, sig: i32) -> std::io::Result<()> {
        assert!(pid > 1, "invalid registry member {pid}");
        assert!(
            matches!(sig, agiw_posix_sys::SIGSTOP | agiw_posix_sys::SIGCONT),
            "unexpected registry signal {sig}"
        );
        let target = u32::try_from(pid).expect("positive member pid");
        if target == self.launcher.id() {
            return agiw_posix_sys::kill(i32::try_from(self.launcher.id()).expect("job pid"), sig);
        }
        let (_, group) = self
            .leaves
            .iter()
            .find(|(leaf, _)| *leaf == target)
            .unwrap_or_else(|| panic!("refusing to signal unowned registry member {pid}"));
        group.signal(sig)
    }

    // mem_guard.py: def __init__(self, root=None, *, runner=None, kill=None, uid=None, pid=None, clock=None, procs=None)
    fn registry(&self, now: fn() -> f64) -> Registry {
        Registry::new(
            self.source.root.clone(),
            agiw_posix_sys::getuid(),
            i128::from(self.guard),
            now,
        )
        .with_processes(
            || active().source.tree(),
            |wanted| active().source.identities(wanted.iter().copied()),
            |pid, sig| active().signal(pid, sig),
        )
    }

    // mem_guard.py: def _signal(self, pid, sig)
    fn oracle(&self, script: &str, extra: &[&str]) -> Value {
        let watched: Vec<String> = self.watched.iter().map(u32::to_string).collect();
        let mut oracle = Oracle::new(
            python(&self.home.0)
                .arg(format!(
                    "{}\n{script}",
                    include_str!("mem_guard_registry.pyfragment")
                ))
                .arg(repository_root())
                .arg(&self.source.root)
                .arg(self.guard.to_string())
                .arg(self.job.to_string())
                .arg(self.child.to_string())
                .arg(watched.join(","))
                .args(extra),
        );
        let mut line = oracle.read();
        while let Some(request) = line.strip_prefix("signal ") {
            let (pid, sig) = request
                .trim()
                .split_once(' ')
                .expect("registry signal request");
            self.signal(
                pid.parse().expect("member pid"),
                sig.parse().expect("signal"),
            )
            .expect("deliver owned registry signal");
            line = oracle.ask("ok");
        }
        oracle.finish();
        parse(line.trim())
    }
}

// CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
fn python(home: &Path) -> Command {
    let mut command = Command::new(oracle_io::python());
    command
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", "/bin:/usr/bin")
        .current_dir(home)
        .args(["-IB", "-c"]);
    command
}

// mem_guard.py: def tree(self)
fn spawn_tree() -> Rc<Tree> {
    python_version::require_python();
    let home = Home(mkdtemp("agiw-registry-parity-").expect("mkdtemp"));
    let guard_process = sleep(&home.0);
    let guard = guard_process.0.id();
    assert_ne!(guard, 0, "guard never became sleep");
    assert_eq!(ps(guard, "comm="), "sleep");
    let groups = [(); 2].map(|_| LeafGroup {
        leader: sleep(&home.0),
    });
    let mut launcher = Oracle::new(
        python(&home.0)
            .arg(include_str!("mem_guard_registry_job.pyfragment"))
            .args(
                groups
                    .each_ref()
                    .map(|group| group.leader.0.id().to_string()),
            ),
    );
    let job = launcher.id();
    let line = launcher.read();
    let mut pids = line
        .split_whitespace()
        .map(|pid| pid.parse::<u32>().expect("leaf pid"));
    let mut leaves = groups.map(|group| (pids.next().expect("missing leaf"), group));
    assert!(pids.next().is_none(), "extra leaf");
    leaves.sort_by_key(|(pid, _)| *pid);
    assert!(
        leaves
            .iter()
            .all(|(pid, group)| ps(*pid, "comm=") == "sleep"
                && ps(*pid, "ppid=") == job.to_string()
                && ps(*pid, "pgid=") == group.leader.0.id().to_string()),
        "leaves never became sleep"
    );
    let child = leaves[0].0;
    let sibling = leaves[1].0;
    let roles = BTreeMap::from([
        (std::process::id(), "S"),
        (guard, "G"),
        (job, "J"),
        (child, "c0"),
        (sibling, "c1"),
    ]);
    let source = Registry::new(
        home.0.join("state"),
        agiw_posix_sys::getuid(),
        i128::from(guard),
        clock,
    );
    let tree = Rc::new(Tree {
        launcher,
        leaves,
        _guard: guard_process,
        home,
        source,
        roles,
        guard,
        job,
        child,
        watched: vec![job, child, sibling],
    });
    ACTIVE.with_borrow_mut(|active| {
        assert!(
            active.upgrade().is_none(),
            "another live tree on this thread"
        );
        *active = Rc::downgrade(&tree);
    });
    tree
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

// mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
fn python_run(tree: &Tree) -> Vec<Value> {
    match tree.oracle(ORACLE, &[]) {
        Value::Array(ref mut steps) => std::mem::take(steps),
        ref value => panic!("oracle output: {value:?}"),
    }
}

// mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
fn rust_run(tree: &Tree) -> Vec<Value> {
    CLOCK.store(1_765_800_000.123_45_f64.to_bits(), Ordering::SeqCst);
    let reg = tree.registry(clock);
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
    step(reg.list_pausable().map(list));
    step(reg.pause_all(&[], None).map(list));
    step(reg.paused().map(list));
    step(reg.pause_all(&[], None).map(list));
    step(reg.resume_overdue().map(list));
    CLOCK.store((clock() + 100_000.0).to_bits(), Ordering::SeqCst);
    step(reg.resume_overdue().map(list));
    step(reg.hold(&[(job.clone(), start(&reg))], 60.0).map(unit));
    step(reg.list_pausable().map(list));
    step(reg.pause_all(&[], None).map(list));
    step(reg.paused_jobs().map(list));
    step(
        reg.resume(Some(&std::collections::BTreeSet::from([child])), 2.0)
            .map(list),
    );
    step(reg.pause_all(&[], Some(120.0)).map(list));
    step(reg.resume(None, 2.0).map(list));
    step(reg.unregister(&job).map(Value::Bool));
    step(reg.unregister(&job).map(Value::Bool));
    step(reg.list_pausable().map(list));
    step(Ok(Value::Bool(reg.has_entries())));
    reg.stop_pausing(2.0);
    step(Ok(Value::Null));
    step(reg.pause_all(&[], None).map(list));
    out
}

#[test]
// mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
fn registry_matches_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python = python_run(&python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust = rust_run(&rust_tree);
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
}

const WATCH_ORACLE: &str = r#"
plan = json.loads(sys.argv[7])
clock = [1765800000.0]
notes = []
reg.register(job, "job")
reg.register(child, "child")
dog = g.Watchdog(clock=lambda: clock[0], notifier=lambda title, body: notes.append([title, body]), registry=reg, cfg=plan["cfg"])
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

// mem_guard.py: def tick(self, state=None)
fn python_watch(tree: &Tree) -> Value {
    tree.oracle(WATCH_ORACLE, &[WATCH_PLAN])
}

// mem_guard.py: def tick(self, state=None)
fn rust_watch(root: &Path, tree: &Tree) -> Value {
    use agiw_orchestrator_mcp::mem_guard_watchdog::LiveWatchdog;
    WATCH_CLOCK.store(1_765_800_000.0_f64.to_bits(), Ordering::SeqCst);
    let plan = parse(WATCH_PLAN);
    let reg = tree.registry(watch_clock);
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
// mem_guard.py: def tick(self, state=None)
fn watchdog_matches_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python = python_watch(&python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust = rust_watch(&rust_tree.source.root, &rust_tree);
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
}

const CLI_ORACLE: &str = r#"
clock = [1765800000.0]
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
    let registry = tree.registry(cli_clock);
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
fn python_cli(tree: &Tree) -> Value {
    tree.oracle(CLI_ORACLE, &[])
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
// mem_guard.py: def main(argv=None, ctx=None)
fn cli_commands_match_python_on_live_process_trees() {
    let python_tree = spawn_tree();
    let python = python_cli(&python_tree);
    let python_roles = python_tree.roles.clone();
    drop(python_tree);

    let rust_tree = spawn_tree();
    let rust = rust_cli(&rust_tree.source.root, &rust_tree);
    let rust_roles = rust_tree.roles.clone();
    drop(rust_tree);

    let expected = shown_cli(&python, &python_roles);
    let actual = shown_cli(&rust, &rust_roles);
    assert_eq!(expected, actual);
    assert!(expected
        .iter()
        .any(|line| line.contains("resumed 2 paused jobs")));
}
