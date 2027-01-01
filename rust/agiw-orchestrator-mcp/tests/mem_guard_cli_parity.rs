mod fuzz_support;
pub mod oracle_io;
#[path = "oracle_io/stderr.rs"]
mod oracle_stderr;
mod outside_checkout;
mod program_file;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::mem_guard::HOOK_MAX;
use agiw_orchestrator_mcp::mem_guard_cli::{self as cli, Context, Inputs};
use agiw_orchestrator_mcp::mem_guard_common::{Error, GIB};
use agiw_orchestrator_mcp::mem_guard_policy::{self as policy, CONFIG_MAX};
use agiw_orchestrator_mcp::mem_guard_registry::Registry;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::token_hex;
use fuzz_support::{soup, XorShift64Star};
use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SCRIPT: &str = r#"
import contextlib, io, json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import mem_guard as g

root = Path(sys.argv[2])
class HookInput(io.BytesIO):
    def read(self, size):
        if interrupt == "stdin":
            raise KeyboardInterrupt
        return super().read(size)

class Probes:
    def read(self, gpu=None):
        global index
        trace.append(["read", gpu])
        if interrupt == "read":
            raise KeyboardInterrupt
        state = states[min(index, len(states)-1)].copy()
        index += 1
        state["gpuAllocBytes"] = gpu
        return state

    def consumers(self, gpu_alloc_bytes=None):
        trace.append(["consumers", gpu_alloc_bytes])
        if interrupt == "consumers":
            raise KeyboardInterrupt
        return rows

def sleep(seconds):
    global now, sleeps
    trace.append(["sleep", seconds])
    sleeps += 1
    if sleeps == 8:
        raise KeyboardInterrupt
    now += seconds

def gpu():
    trace.append(["gpu"])
    if interrupt == "gpu":
        raise KeyboardInterrupt
    return allocation

def notice(title, body):
    trace.append(["notify", title, body])
    if interrupt == "notify":
        raise KeyboardInterrupt

for line in sys.stdin:
    request = json.loads(line)
    if isinstance(request, dict):
        if "error" in request:
            from unittest.mock import patch
            with patch.object(g.json, "loads", side_effect=ValueError(request["error"])):
                result = g.load_config(request["path"])
        else:
            result = g.load_config(request["path"])
        print(json.dumps(result), flush=True)
        continue
    args, columns, states, rows, allocation, cfg, interrupt = request
    os.environ["COLUMNS"] = columns
    now, index, sleeps = 1000.125, 0, 0
    trace = []
    out, err = io.StringIO(), io.StringIO()
    clock = lambda: now
    registry = g.Registry(root, clock=clock, pid=999999, runner=lambda *a, **k: None, kill=lambda *a: sys.exit(99))
    ctx = g.Context(state_root=root, registry=registry, config_path=root.parent/"mem-guard.json",
                    cfg=cfg, probes=Probes(), clock=clock,
                    sleep=sleep, gpu=gpu, notifier=notice,
                    stdin=HookInput((root.parent/"input").read_bytes()), stdout=out, stderr=err)
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = g.main(args, ctx)
        except SystemExit as e:
            code = e.code
        except OverflowError as e:
            code = 1
            print("Traceback (most recent call last):", file=err)
            print(f"{type(e).__name__}: {e}", file=err)
    print(json.dumps([code, out.getvalue(), err.getvalue(), trace]), flush=True)
"#;

struct Temp(PathBuf);

impl Temp {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mem-guard-cli-{}", token_hex(12).unwrap()));
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }
}

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// mem_guard.py: def main(argv=None, ctx=None)
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository")
}

// mem_guard.py: def main(argv=None, ctx=None)
fn isolated(exe: &str, home: &Path) -> Command {
    let mut cmd = if exe == "python3" {
        Command::new(oracle_io::python())
    } else {
        Command::new(exe)
    };
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("COLUMNS", "80")
        .current_dir(home);
    cmd
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
fn parse(text: &str) -> Value {
    let Parsed::Value(value) = json::loads(text, json::LOADS) else {
        panic!("invalid JSON {text:?}");
    };
    value
}

thread_local! {
    static NOW: Cell<f64> = const { Cell::new(1000.125) };
    static NOTIFIED: Cell<bool> = const { Cell::new(false) };
    static TRACE: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

// mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
fn clock() -> f64 {
    NOW.get()
}

// mem_guard.py: def main(argv=None, ctx=None)
fn trace(call: Vec<Value>) {
    TRACE.with_borrow_mut(|events| events.push(Value::Array(call)));
}

// mem_guard.py: def _notify(self, body)
fn notify(title: &str, body: &str) {
    NOTIFIED.set(true);
    trace(vec![
        Value::string("notify"),
        Value::string(title),
        Value::string(body),
    ]);
}

struct Fixture {
    states: Vec<Value>,
    rows: Vec<Value>,
    gpu: Value,
    cfg: Value,
    index: Cell<usize>,
    sleeps: Cell<usize>,
    interrupt: &'static str,
    stage: Cell<&'static str>,
}

impl Inputs for Fixture {
    // mem_guard.py: def cfg(self)
    fn cfg(&self) -> Result<&Value, Error> {
        Ok(&self.cfg)
    }

    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu: Option<&Value>) -> Result<Value, Error> {
        self.stage.set("read");
        let gpu = gpu.cloned().unwrap_or(Value::Null);
        trace(vec![Value::string("read"), gpu.clone()]);
        let i = self.index.get();
        self.index.set(i + 1);
        let mut state = self.states[i.min(self.states.len() - 1)].clone();
        state.set("gpuAllocBytes", gpu);
        Ok(state)
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(&self, gpu: Option<&Value>) -> Vec<Value> {
        self.stage.set("consumers");
        trace(vec![
            Value::string("consumers"),
            gpu.cloned().unwrap_or(Value::Null),
        ]);
        self.rows.clone()
    }

    // mem_guard.py: def _default_gpu()
    fn gpu(&self) -> Option<Value> {
        self.stage.set("gpu");
        trace(vec![Value::string("gpu")]);
        Some(self.gpu.clone()).filter(|v| *v != Value::Null)
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn sleep(&self, seconds: f64) {
        trace(vec![Value::string("sleep"), Value::Float(seconds)]);
        self.sleeps.set(self.sleeps.get() + 1);
        assert!(self.sleeps.get() <= 8, "watch did not stop");
        if !self.interrupted() {
            NOW.set(clock() + seconds);
        }
    }

    // mem_guard.py: def notifier(self)
    fn notifier(&self) -> Option<fn(&str, &str)> {
        Some(notify)
    }

    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn interrupted(&self) -> bool {
        self.sleeps.get() == 8
            || self.stage.get() == self.interrupt
            || (self.interrupt == "notify" && NOTIFIED.get())
    }
}

struct Case {
    args: Vec<String>,
    columns: String,
    input: Vec<u8>,
    registry: &'static str,
    fixture: Fixture,
}

// mem_guard.py: def _read_and_publish(ctx, gpu=None)
fn sample(pressure: i128, available: i128) -> Value {
    Value::object(vec![
        ("levelSource", Value::string("sysctl")),
        ("pressure", Value::integer(pressure)),
        ("availablePercent", Value::integer(available)),
        ("ramBytes", Value::integer(32 * GIB)),
        ("swapUsedBytes", Value::integer(0)),
        ("swapTotalBytes", Value::integer(16 * GIB)),
        ("vmFreeBytes", Value::integer(64 * GIB)),
        ("sampledAt", Value::Float(1000.125)),
    ])
}

// mem_guard.py: def main(argv=None, ctx=None)
fn case(args: &[&str]) -> Case {
    Case {
        args: args.iter().map(|s| s.to_string()).collect(),
        columns: "80".into(),
        input: Vec::new(),
        registry: "empty",
        fixture: Fixture {
            states: vec![sample(1, 80)],
            rows: vec![parse(
                r#"{"group":"ios-simulator","label":"Sim é","residentBytes":3221225472,"processCount":3}"#,
            )],
            gpu: Value::integer(GIB),
            cfg: Value::object(Vec::new()),
            index: Cell::new(0),
            sleeps: Cell::new(0),
            interrupt: "",
            stage: Cell::new("stdin"),
        },
    }
}

// mem_guard.py: def _read_paused(self)
fn prepare(root: &Path, registry: &str) {
    if root.exists() {
        fs::remove_dir_all(root).expect("reset fixture");
    }
    if registry == "empty" {
        return;
    }
    fs::create_dir(root).expect("registry");
    if registry == "registered" {
        fs::create_dir(root.join("pausable")).expect("entries");
        fs::write(root.join("pausable/42.json"), "{}").expect("entry");
        return;
    }
    if registry == "broken" {
        fs::create_dir(root.join(".lock")).expect("refuse locking");
    }
    let jobs = match registry {
        "overdue" | "broken" | "overflow" => vec![900],
        "paused" => vec![1100],
        "mixed" => vec![900, 950, 1100],
        "huge-pauser" => vec![99999999999],
        _ => panic!("unknown registry"),
    };
    let jobs = jobs
        .into_iter()
        .enumerate()
        .map(|(i, deadline)| {
            let mut fields = vec![
                ("pid", Value::integer(42 + i as i128)),
                ("startTime", Value::string("fixture")),
                ("comm", Value::string("job")),
                ("label", Value::string(format!("job {i} é"))),
                ("pausedAt", Value::Float(850.0)),
                ("resumeBy", Value::integer(deadline)),
                ("members", Value::Array(Vec::new())),
            ];
            if registry == "huge-pauser" {
                let digits = format!("1{}", "0".repeat(400));
                let big =
                    agiw_orchestrator_mcp::py_int::PyInt::from_digits(false, &digits).lexeme();
                fields.push((
                    "pauser",
                    Value::object(vec![
                        ("pid", Value::Integer(big)),
                        ("startTime", Value::string("fixture")),
                    ]),
                ));
            }
            if registry == "overflow" {
                fields.push(("noRepauseUntil", Value::Integer("9".repeat(400))));
            }
            Value::object(fields)
        })
        .collect();
    let record = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("jobs", Value::Array(jobs)),
    ]);
    fs::write(
        root.join("paused.json"),
        json::dumps(&record, json::DUMPS_COMPACT),
    )
    .expect("paused");
}

// mem_guard.py: def _read_and_publish(ctx, gpu=None)
fn files(root: &Path, pid: u32) -> Vec<Option<String>> {
    [
        "events.jsonl",
        "paused.json",
        "pausable/42.json",
        "level.json",
    ]
    .iter()
    .map(|name| {
        let path = root.join(name);
        if !path.exists() {
            return None;
        }
        let text = fs::read_to_string(path).expect("fixture");
        if *name == "level.json" {
            assert_eq!(parse(&text).get("pid"), Some(&Value::integer(pid.into())));
            return Some(text.replace(&format!("\"pid\": {pid}"), "\"pid\": 0"));
        }
        Some(text)
    })
    .collect()
}

struct Suite {
    pipe: oracle_io::Oracle,
    home: Temp,
}

impl Suite {
    // mem_guard.py: def main(argv=None, ctx=None)
    fn new() -> Self {
        python_version::require_python();
        let home = Temp::new();
        let pipe = oracle_io::Oracle::new(
            isolated("python3", &home.0)
                .args(["-I", "-B", "-c", SCRIPT])
                .arg(repository())
                .arg(home.0.join("state")),
        );
        Self { pipe, home }
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn oracle(&mut self, request: &str) -> Value {
        parse(&self.pipe.ask(request))
    }

    // mem_guard_policy.py: def load_config(path=None, *, uid=None)
    fn check_config(&mut self, path: &Path, error: Option<&str>) {
        let mut request = Value::object(vec![(
            "path",
            Value::string(agiw_orchestrator_mcp::python_str::fsdecode(
                path.as_os_str(),
            )),
        )]);
        if let Some(why) = error {
            request.set("error", Value::string(why));
        }
        let expected = self.oracle(&json::dumps(&request, json::DUMPS_COMPACT));
        let actual = match error {
            Some(why) => policy::config_read_error(why),
            None => policy::load_config_file(path, agiw_posix_sys::getuid()).unwrap(),
        };
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(&expected, json::DUMPS_COMPACT_SORTED),
            "{request:?}"
        );
    }

    // mem_guard.py: def main(argv=None, ctx=None)
    fn check(&mut self, mut case: Case) {
        let path = self.home.0.join("mem-guard.json");
        let config = if case.fixture.cfg == Value::Null {
            case.fixture.cfg = policy::load_config_file(&path, agiw_posix_sys::getuid()).unwrap();
            Value::Null
        } else {
            case.fixture.cfg = policy::cfg(Some(&case.fixture.cfg));
            case.fixture.cfg.clone()
        };
        let root = self.home.0.join("state");
        let fixture = &case.fixture;
        let request = Value::Array(vec![
            Value::Array(case.args.iter().map(Value::string).collect()),
            Value::string(case.columns.clone()),
            Value::Array(fixture.states.clone()),
            Value::Array(fixture.rows.clone()),
            fixture.gpu.clone(),
            config,
            Value::string(fixture.interrupt),
        ]);
        let request = json::dumps(&request, json::DUMPS_COMPACT);
        prepare(&root, case.registry);
        fs::write(self.home.0.join("input"), &case.input).expect("stdin");
        let expected = self.oracle(&request);
        let expected_files = files(&root, self.pipe.id());
        prepare(&root, case.registry);
        NOW.set(1000.125);
        NOTIFIED.set(false);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let ctx = Context {
            state_root: root.clone(),
            clock,
            registry: Registry::new(root.clone(), agiw_posix_sys::getuid(), 999999, clock),
            stdout: &mut out,
            stderr: &mut err,
        };
        let code = cli::main(
            &case.args,
            ctx,
            fixture,
            case.input.as_slice(),
            Some(&case.columns),
        );
        if !fixture.interrupt.is_empty() {
            assert!(fixture.interrupted());
            assert_eq!(code, if case.args[0] == "watch" { 0 } else { 2 });
            if fixture.interrupt != "notify" {
                assert_eq!(fixture.stage.get(), fixture.interrupt);
            }
        }
        let actual = Value::Array(vec![
            Value::integer(code.into()),
            Value::string(String::from_utf8(out).expect("stdout")),
            Value::string(String::from_utf8(err).expect("stderr")),
            Value::Array(TRACE.take()),
        ]);
        assert_eq!(actual, expected, "{request}, registry {}", case.registry);
        assert_eq!(
            files(&root, std::process::id()),
            expected_files,
            "{request}, registry {}",
            case.registry
        );
    }

    // CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
    fn finish(mut self) {
        self.pipe.finish();
    }
}

// mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
fn swap(at: f64, outs: i128) -> Value {
    let mut state = sample(1, 80);
    state.set("swapUsedBytes", Value::integer(9 * GIB));
    state.set("vmStatSampledAt", Value::Float(at));
    state.set("swapInBytes", Value::integer(0));
    state.set("swapOutBytes", Value::integer(outs));
    state
}

#[test]
// mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
fn admission_retries_and_swap_evidence_match_python() {
    let mut suite = Suite::new();
    for (wait, states) in [
        ("0", vec![sample(4, 2)]),
        ("4.25", vec![sample(2, 15)]),
        ("3", vec![sample(4, 1), sample(1, 20), sample(1, 90)]),
        ("0", vec![swap(0.0, 0), swap(5.1, 0)]),
        ("0", vec![swap(0.0, 0), swap(5.1, 1)]),
        ("1.5", vec![swap(0.0, 0), swap(0.0, 0)]),
        ("7", vec![swap(0.0, 0), swap(5.1, 1), sample(1, 75)]),
        (
            "2",
            vec![parse(
                r#"{"levelSource":"level-file","levelAgeSeconds":2.5,"availablePercent":9}"#,
            )],
        ),
    ] {
        let mut c = case(&[
            "admit",
            "--need-gb",
            "3",
            "--kind",
            "light",
            "--wait",
            wait,
            "--label",
            " job\n\t  é  ",
        ]);
        c.fixture.states = states;
        c.registry = "mixed";
        suite.check(c);
    }
    for need in [
        "1e-20", "0", "-0", "4096", "4096.1", "inf", "nan", "-1", "0x1", "١.٢٥",
    ] {
        let mut c = case(&["admit", "--need-gb", need]);
        c.fixture.states = vec![sample(4, 9)];
        c.registry = "overdue";
        suite.check(c);
    }
    for wait in ["-0.5", "nan", "inf", "86400.01", "86400", ""] {
        suite.check(case(&["admit", "--need-gb=0", "--wait", wait]));
    }
    suite.finish();
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watchdog_events_and_interrupts_match_python() {
    let mut suite = Suite::new();
    for (interval, ticks) in [
        ("0", "6"),
        ("nan", "2"),
        ("5000", "6"),
        ("-3", "2"),
        ("0.75", "0"),
        ("inf", "-1"),
        ("1", "999999999999999999999"),
    ] {
        let mut c = case(&["watch", "--interval", interval, "--ticks", ticks]);
        c.registry = "mixed";
        c.fixture.states = vec![
            sample(1, 80),
            sample(2, 24),
            sample(4, 5),
            sample(4, 4),
            sample(1, 30),
            sample(1, 70),
        ];
        suite.check(c);
    }
    suite.check(case(&["watch"]));
    suite.finish();
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn interrupted_tick(stage: &'static str) {
    let mut suite = Suite::new();
    let mut c = case(&["watch", "--ticks", "1"]);
    c.fixture.interrupt = stage;
    c.fixture.states = vec![sample(4, 1)];
    suite.check(c);
    suite.finish();
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_interrupt_during_read_skips_publication() {
    interrupted_tick("read");
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_interrupt_during_gpu_skips_consumers() {
    interrupted_tick("gpu");
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn watch_interrupt_during_notification_skips_unfinished_tick() {
    interrupted_tick("notify");
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn hook_interrupt_stages_match_python() {
    let mut suite = Suite::new();
    for stage in ["stdin", "read", "gpu", "consumers"] {
        let mut c = case(&["hook"]);
        c.registry = "overdue";
        c.input = br#"{"tool_name":"Agent"}"#.to_vec();
        c.fixture.interrupt = stage;
        c.fixture.states = vec![sample(4, 1)];
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn hook_boundaries_and_recovery_match_python() {
    let mut suite = Suite::new();
    for raw in [
        "",
        "[]",
        "{}",
        "null",
        "{",
        r#"{"tool_name":false}"#,
        r#"{"tool_name":""}"#,
        r#"{"tool_name":"Bash"}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"   "}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"docker run 'broken"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"echo 'broken"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"xcodebuild build"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"docker run test"}}"#,
        r#"{"tool_name":"mcp__Claude_Code_iOS_Simulator__control","tool_input":{"action":"launch"}}"#,
        r#"{"tool_name":"mcp__Claude_Code_iOS_Simulator__build"}"#,
        r#"{"tool_name":"Read"}"#,
        r#"{"tool_name":"Agent"}"#,
        r#"{"tool_name":"Workflow"}"#,
    ] {
        let mut c = case(&["hook", "--help", "--extra"]);
        c.input = raw.as_bytes().to_vec();
        c.registry = "overdue";
        c.fixture.states = vec![sample(4, 1)];
        suite.check(c);
    }
    for tool in ["Agent", "Read"] {
        let mut c = case(&["hook"]);
        c.registry = "broken";
        c.input = format!(r#"{{"tool_name":"{tool}"}}"#).into_bytes();
        suite.check(c);
    }
    for size in [HOOK_MAX, HOOK_MAX + 1] {
        let mut c = case(&["hook"]);
        c.input = br#"{"tool_name":"Read"}"#.to_vec();
        c.input.resize(size, b' ');
        suite.check(c);
    }
    let mut c = case(&["hook"]);
    c.input = vec![0xff, 0xfe];
    suite.check(c);
    suite.finish();
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn dispatch_recovery_and_usage_match_python() {
    let mut suite = Suite::new();
    for args in [
        &[][..],
        &["-h"],
        &["--help"],
        &["bad"],
        &["--json"],
        &["--", "status"],
        &["status", "--json=no"],
        &["admit"],
        &["admit", "--kind", "medium"],
        &["admit", "--need-gb", "--wait"],
        &["watch", "--ticks", "1.25"],
        &["register", "--pid", "1", "--label", "A", "--json"],
        &["register", "--pid", "999999", "--label", "A"],
        &["unregister", "--pid", "-1"],
    ] {
        suite.check(case(args));
    }
    for command in [
        "status",
        "admit",
        "watch",
        "register",
        "unregister",
        "resume-all",
        "resume-overdue",
    ] {
        for columns in ["12", "55", "80", "165"] {
            let mut c = case(&[command, "--help"]);
            c.columns = columns.into();
            suite.check(c);
        }
    }
    for registry in ["empty", "paused", "overdue", "mixed", "broken"] {
        for args in [
            &["resume-overdue"][..],
            &["resume-all"],
            &["status"],
            &["status", "--json"],
            &["unregister", "--pid", "42"],
        ] {
            let mut c = case(args);
            c.registry = registry;
            c.fixture.states = vec![sample(2, 17)];
            suite.check(c);
        }
    }
    let mut c = case(&["unregister", "--pid=42"]);
    c.registry = "registered";
    suite.check(c);
    suite.finish();
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_parent_loop_matches_python() {
    let mut suite = Suite::new();
    let parent = suite.home.0.join("agiw");
    std::os::unix::fs::symlink("agiw", &parent).expect("parent loop");
    suite.check_config(&parent.join("mem-guard.json"), None);
    suite.finish();
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_long_name_matches_python() {
    let mut suite = Suite::new();
    let parent = suite.home.0.join("regular");
    fs::write(&parent, b"").expect("non-directory");
    use std::os::unix::ffi::OsStrExt;
    suite.check_config(
        &parent.join(std::ffi::OsStr::from_bytes(b"name-\xff.json")),
        None,
    );
    suite.check_config(&parent.join(format!("a  b\t{}.json", "é".repeat(85))), None);
    suite.finish();
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_missing_filename_matches_python() {
    let mut suite = Suite::new();
    suite.check_config(Path::new("/"), None);
    let path = suite.home.0.join("regular");
    fs::write(&path, b"").expect("non-directory");
    suite.check_config(&path.join(".."), None);
    suite.finish();
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_read_error_fallback_matches_python() {
    let mut suite = Suite::new();
    let path = suite.home.0.join("mem-guard.json");
    fs::write(&path, b"{}").expect("readable config");
    for why in ["", " \n\t", "error\n  details", &"x".repeat(90)] {
        suite.check_config(&path, Some(why));
    }
    suite.finish();
}

#[test]
// mem_guard.py: def _cmd_status(ctx, as_json)
fn status_reports_config_diagnostics_like_python() {
    let mut suite = Suite::new();
    let config = suite.home.0.join("mem-guard.json");
    let check = |suite: &mut Suite| {
        let mut c = case(&["status", "--json"]);
        c.fixture.cfg = Value::Null;
        suite.check(c);
    };
    check(&mut suite);
    fs::create_dir(&config).expect("nonregular config");
    check(&mut suite);
    fs::remove_dir(&config).expect("remove directory");
    std::os::unix::fs::symlink("missing", &config).expect("symlink");
    check(&mut suite);
    fs::remove_file(&config).expect("remove symlink");
    for bytes in [
        br#"{"critical_available_percent":95,"notifications":"yes","floor_gib":-1}"#.as_slice(),
        b"[]",
        b"not JSON",
        b"{\n ",
        b"{} {}",
        br#"{"x" true}"#,
        br#"{"x":1,}"#,
        br#"{"x":-}"#,
        br#"{"x":2"#,
        br#"[1, ]"#,
        br#"["text"#,
        br#"["\p"]"#,
        br#"["\u00xx"]"#,
        b"\"bad\ttext\"",
        b"\xff",
        b"\xef\xbb\xbf{}",
        &vec![b'9'; 5000],
        &vec![b' '; CONFIG_MAX + 1],
    ] {
        fs::write(&config, bytes).expect("fixture config");
        check(&mut suite);
    }
    suite.finish();
}

// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn reading(rng: &mut XorShift64Star) -> Value {
    let mut state = sample(*rng.choice(&[1, 1, 2, 4]), rng.below(101) as i128);
    let source = *rng.choice(&[
        "sysctl",
        "sysctl",
        "level-file",
        "memory_pressure",
        "unknown",
    ]);
    state.set("levelSource", Value::string(source));
    for (key, limit) in [
        ("compressedBytes", 20),
        ("wiredBytes", 15),
        ("swapUsedBytes", 21),
        ("vmFreeBytes", 60),
    ] {
        let value = if rng.below(5) == 0 {
            Value::Null
        } else {
            Value::integer(rng.below(limit) as i128 * GIB / 2)
        };
        state.set(key, value);
    }
    if source == "level-file" {
        state.set("levelAgeSeconds", Value::Float(rng.below(11) as f64 / 2.0));
    }
    if source == "unknown" || source == "memory_pressure" || rng.below(8) == 0 {
        state.set("pressure", Value::Null);
    }
    if source == "unknown" || rng.below(8) == 0 {
        state.set("availablePercent", Value::Null);
    }
    if rng.below(6) == 0 {
        state.set("ramBytes", Value::Null);
    }
    state
}

// mem_guard.py: def main(argv=None, ctx=None)
fn fuzz(command: &str, rng: &mut XorShift64Star) -> Case {
    let arg = soup(rng, 5);
    let mut c = match command {
        "status" => match rng.below(4) {
            0 => case(&[command]),
            1 => case(&[command, "--j"]),
            2 => case(&[command, "--json"]),
            _ => case(&[command, &arg]),
        },
        "admit" => {
            let need = *rng.choice(&[
                "1.25", "0", "3", "1e-10", "1_0", "４", "2.0", "-0.2", "nan", &arg,
            ]);
            let wait = *rng.choice(&["0", "1", "2.75", "4.5", "NaN", "9e9"]);
            let mut c = case(&[command, "--need", need, "--wait", wait, "--label", &arg]);
            if rng.below(3) != 0 {
                c.args.push(format!(
                    "--kind={}",
                    rng.choice(&["heavy", "light", "heavy", "small"])
                ));
            }
            c
        }
        "watch" => {
            let ticks = rng.below(7).to_string();
            let interval = *rng.choice(&["0.1", "-1", "1.5", "10", "3601", "nan", "bad"]);
            case(&[command, "--tick", &ticks, "--int", interval])
        }
        "hook" => {
            let mut c = case(&[command, &arg]);
            let tool = *rng.choice(&["Agent", "Workflow", "Read", "Bash", "Bash", "Bash", ""]);
            let shell = format!(
                "{} {arg}",
                rng.choice(&[
                    "docker run",
                    "echo",
                    "xcodebuild build",
                    "open -a Simulator"
                ])
            );
            c.input = format!(
                r#"{{"tool_name":"{tool}","tool_input":{{"command":{}}}}}"#,
                json::dumps(&Value::string(shell), json::DUMPS_COMPACT)
            )
            .into_bytes();
            if rng.below(6) == 0 {
                c.input.truncate(rng.below(c.input.len()));
            }
            c
        }
        "register" => {
            let pid = *rng.choice(&["1", "-2", "0", "999999", "9.5", "2147483648", "abc", "١"]);
            let mut c = case(&[command, "--pid", pid, "--label", &arg]);
            if rng.below(2) == 0 {
                c.args.push("--json".into());
            }
            c
        }
        "unregister" => case(&[
            command,
            "--pid",
            rng.choice(&["1", "42", "-1", "0", "999999", "x", "3.2", "４２"]),
        ]),
        "resume-all" | "resume-overdue" => {
            if rng.below(3) == 0 {
                case(&[command, &arg])
            } else {
                case(&[command])
            }
        }
        _ => case(&[
            rng.choice(&["--bad", "-h", "--help", "--", "invalid", &arg]),
            &arg,
        ]),
    };
    c.columns = rng
        .choice(&["1", "38", "60", "80", "123", "bad"])
        .to_string();
    c.registry = rng.choice(&["empty", "empty", "overdue", "paused", "mixed"]);
    c.fixture.states = (0..if command == "watch" { 7 } else { 3 })
        .map(|_| reading(rng))
        .collect();
    c.fixture.gpu = if rng.below(3) == 0 {
        Value::Null
    } else {
        Value::integer(rng.below(24) as i128 * GIB)
    };
    if rng.below(2) == 0 {
        c.fixture.rows.clear();
    }
    c.fixture.cfg = Value::object(vec![
        ("notifications", Value::Bool(rng.below(2) == 0)),
        ("floor_gib", Value::Float(rng.below(10) as f64)),
        (
            "notify_cooldown_seconds",
            Value::Float(rng.below(10) as f64),
        ),
    ]);
    c
}

// mem_guard.py: def main(argv=None, ctx=None)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

#[test]
// mem_guard.py: def _cmd_admit(ctx, need_gb, kind, wait, label)
fn fuzzed_swap_confirmation_matches_python() {
    let (mut rng, count) = corpus();
    let mut suite = Suite::new();
    for _ in 0..count {
        let mut c = fuzz("admit", &mut rng);
        let need = rng.choice(&["2", "3.5", "8", "32"]);
        c.args = vec!["admit".into(), format!("--need-gb={need}")];
        let at = rng.below(1000) as f64;
        let ins = rng.below(10000) as i128;
        let outs = rng.below(10000) as i128;
        let mut first = swap(at, outs);
        first.set("swapInBytes", Value::integer(ins));
        let at = at + rng.choice(&[0.0, 5.1, 5.1, 6.0]);
        let mut second = swap(at, outs + rng.choice(&[0, 0, 0, 1]));
        let delta = rng.choice(&[0, 1, 1 << 20, (1 << 20) + 1]);
        second.set("swapInBytes", Value::integer(ins + delta));
        c.fixture.states = vec![first, second];
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn fuzzed_file_configs_match_python() {
    let (mut rng, count) = corpus();
    let mut suite = Suite::new();
    let config = suite.home.0.join("mem-guard.json");
    for i in 0..count {
        let mut c = fuzz("status", &mut rng);
        c.args = vec!["status".into(), "--json".into()];
        let mut cfg = std::mem::replace(&mut c.fixture.cfg, Value::Null);
        let mut bytes = match i % 4 {
            0 => soup(&mut rng, 10).into_bytes(),
            1 => {
                cfg.set("notifications", Value::string(soup(&mut rng, 3)));
                cfg.set("floor_gib", Value::integer(rng.below(2050) as i128 - 1));
                json::dumps(&cfg, json::DUMPS_COMPACT).into_bytes()
            }
            _ => json::dumps(&cfg, json::DUMPS_COMPACT).into_bytes(),
        };
        if i % 4 == 2 {
            bytes.truncate(rng.below(bytes.len()));
        }
        fs::write(&config, bytes).expect("fuzz config");
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn fuzzed_hook_shapes_and_sizes_match_python() {
    let (mut rng, count) = corpus();
    let mut suite = Suite::new();
    for i in 0..count {
        let mut c = fuzz("hook", &mut rng);
        let (tool, input) = match i % 8 {
            0 => (
                "Bash",
                parse(rng.choice(&["null", "true", "[]", "42", r#""text""#])),
            ),
            1 => (
                "Bash",
                Value::object(vec![(
                    "command",
                    parse(rng.choice(&["null", "true", "[]", "{}", "42"])),
                )]),
            ),
            2 => (
                "mcp__Claude_Code_iOS_Simulator__control",
                Value::object(vec![(
                    "action",
                    Value::string(rng.choice(&["launch", "stop", "launch"])),
                )]),
            ),
            3 => ("mcp__Claude_Code_iOS_Simulator__build", Value::Null),
            _ => (
                *rng.choice(&["Read", "Workflow", "Agent"]),
                Value::string(soup(&mut rng, 3)),
            ),
        };
        let payload = Value::object(vec![
            ("tool_name", Value::string(tool)),
            ("tool_input", input),
        ]);
        c.input = json::dumps(&payload, json::DUMPS_COMPACT).into_bytes();
        if (4..=6).contains(&(i % 8)) {
            c.input.resize(HOOK_MAX - 1 + (i % 8 - 4), b' ');
        }
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard.py: def _parser()
fn fuzzed_admit_options_match_python() {
    let (mut rng, count) = corpus();
    let mut suite = Suite::new();
    for i in 0..count {
        let mut c = fuzz("admit", &mut rng);
        match i % 6 {
            0 => {
                c.args.drain(1..3);
            }
            1 => {
                c.args.drain(3..5);
            }
            2 => c.args.push(format!("--need-gb={}", rng.below(10))),
            3 => c.args.push(format!("--wait={}", rng.below(5))),
            4 => c.args.push(format!("--label={}", soup(&mut rng, 4))),
            _ => c
                .args
                .extend(["--kind=heavy".into(), "--kind=light".into()]),
        }
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn fuzzed_commands_and_probes_match_python() {
    let (mut rng, count) = corpus();
    let mut suite = Suite::new();
    for command in [
        "status",
        "admit",
        "watch",
        "hook",
        "register",
        "unregister",
        "resume-all",
        "resume-overdue",
        "invalid",
    ] {
        for _ in 0..count {
            suite.check(fuzz(command, &mut rng));
        }
    }
    suite.finish();
}

#[derive(Debug, PartialEq)]
struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

// mem_guard.py: def main(argv=None, ctx=None)
fn binary(python: bool, argv: &[&str], input: &[u8]) -> Output {
    run_binary(python, argv, input, "empty", false)
}

// mem_guard.py: def main(argv=None, ctx=None)
fn run_binary(
    python: bool,
    argv: &[&str],
    input: &[u8],
    registry: &str,
    interrupt: bool,
) -> Output {
    let home = Temp::new();
    let root = home.0.join(".local/state/agiw/mem-guard");
    fs::create_dir_all(root.parent().expect("state parent")).expect("fixture");
    prepare(&root, registry);
    let mut command = if interrupt {
        let mut driver = isolated("python3", &home.0);
        driver.args([
            "-I",
            "-c",
            r#"
import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.execvp(sys.argv[1], sys.argv[1:])
"#,
        ]);
        if python {
            driver
                .args(["python3", "-u"])
                .arg(repository().join("mem_guard.py"));
        } else {
            driver.arg(env!("CARGO_BIN_EXE_mem-guard"));
        }
        driver
    } else if python {
        let mut python = isolated("python3", &home.0);
        python
            .env("PYTHONUNBUFFERED", "1")
            .arg(repository().join("mem_guard.py"));
        python
    } else {
        isolated(env!("CARGO_BIN_EXE_mem-guard"), &home.0)
    };
    let config = home.0.join(".config/agiw");
    fs::create_dir_all(&config).expect("temporary config");
    fs::write(config.join("mem-guard.json"), r#"{"notifications":false}"#)
        .expect("disable notifications");
    let stdin = home.0.join("in");
    let stdout = home.0.join("out");
    let stderr = home.0.join("err");
    fs::write(&stdin, input).expect("input");
    let mut child = ChildGuard(
        command
            .args(argv)
            .stdin(File::open(stdin).expect("stdin"))
            .stdout(File::create(&stdout).expect("stdout"))
            .stderr(File::create(&stderr).expect("stderr"))
            .spawn()
            .expect("start CLI"),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut sent = false;
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll CLI") {
            break status;
        }
        if interrupt
            && !sent
            && fs::read(&stdout)
                .unwrap_or_else(|e| {
                    panic!(
                        "watch output: {e}, status: {:?}, stderr: {:?}",
                        child.0.try_wait(),
                        fs::read_to_string(&stderr)
                    )
                })
                .contains(&b'\n')
        {
            let seed = home.0.join("seed");
            prepare(&seed, "paused");
            fs::create_dir_all(&root).expect("registry");
            fs::rename(seed.join("paused.json"), root.join("paused.json")).expect("paused fixture");
            let pid = i32::try_from(child.0.id()).expect("child pid");
            agiw_posix_sys::kill(pid, agiw_posix_sys::SIGINT).expect("interrupt watch");
            sent = true;
        }
        assert!(Instant::now() < deadline, "CLI timed out {argv:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    if interrupt {
        assert!(
            sent && !root.join("paused.json").exists(),
            "watch shutdown recovery"
        );
    }
    let err = oracle_stderr::read(&stderr, status);
    Output {
        code: status.code().unwrap_or_else(|| panic!("{status}: {err}")),
        stdout: fs::read_to_string(stdout)
            .unwrap_or_else(|e| panic!("{status}: read stdout: {e}\n{err}")),
        stderr: err,
    }
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn binaries_match_python() {
    python_version::require_python();
    for (args, input) in [
        (&[][..], ""),
        (&["--help"], ""),
        (&["no-such-command"], ""),
        (&["status", "--help"], ""),
        (&["status", "--bad"], ""),
        (&["admit", "--need-gb", "nan"], ""),
        (&["admit", "--need-gb", "4097"], ""),
        (&["admit", "--wait"], ""),
        (&["register", "--pid", "1", "--label", "job", "--json"], ""),
        (&["unregister", "--pid", "42"], ""),
        (&["resume-all"], ""),
        (&["resume-overdue"], ""),
        (&["watch", "--help"], ""),
        (&["watch", "--ticks", "-"], ""),
        (&["hook"], "{}"),
        (&["hook", "--bogus"], r#"{"tool_name":"Read"}"#),
        (
            &["hook", "--help"],
            r#"{"tool_name":"Bash","tool_input":{"command":"echo ok"}}"#,
        ),
    ] {
        assert_eq!(
            binary(false, args, input.as_bytes()),
            binary(true, args, input.as_bytes()),
            "{args:?}"
        );
    }
}

#[test]
// mem_guard.py: def _cmd_hook(ctx)
fn binary_hook_input_limits_match_python() {
    python_version::require_python();
    let mut exact = br#"{"tool_name":"Read"}"#.to_vec();
    exact.resize(HOOK_MAX, b' ');
    let mut large = exact.clone();
    large.push(b' ');
    for input in [vec![0xff], exact, large, vec![b'['; 10001]] {
        assert_eq!(
            binary(false, &["hook"], &input),
            binary(true, &["hook"], &input)
        );
    }
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn check_watch_interrupt(argv: &[&str]) {
    python_version::require_python();
    let watch = |python| {
        let output = run_binary(python, argv, b"", "empty", true);
        assert_eq!((output.code, output.stderr), (0, String::new()));
        let event = output.stdout.lines().last().expect("shutdown event");
        assert_eq!(parse(event).get("why"), Some(&Value::string("shutdown")));
        event.to_string()
    };
    let expected = watch(true);
    assert_eq!(watch(false), expected);
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn interrupt_resumes_jobs_before_watch_exits() {
    check_watch_interrupt(&["watch", "--interval", "3600"]);
}

#[test]
// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn separator_watch_interrupt_resumes_jobs() {
    check_watch_interrupt(&["--", "watch", "--interval", "3600"]);
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn registry_fixtures_match_through_both_binaries() {
    python_version::require_python();
    for (args, registry, stdin) in [
        (&["unregister", "--pid", "42"][..], "registered", ""),
        (&["resume-overdue"], "mixed", ""),
        (&["resume-all"], "overdue", ""),
        (&["hook"], "broken", r#"{"tool_name":"Agent"}"#),
        (&["hook", "--bad"], "broken", r#"{"tool_name":"Read"}"#),
    ] {
        let run = |python| run_binary(python, args, stdin.as_bytes(), registry, false);
        assert_eq!(run(false), run(true), "{args:?}");
    }
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn live_samples_obey_the_cli_contract() {
    python_version::require_python();
    for python in [true, false] {
        let status = binary(python, &["status", "--json"], b"");
        assert_eq!(status.stderr, "");
        let block = parse(&status.stdout);
        let Some(Value::String(level)) = block.get("level") else {
            panic!("missing level")
        };
        assert_eq!(
            status.code,
            agiw_orchestrator_mcp::mem_guard::status_exit(level.as_str().unwrap())
        );
        assert!(matches!(block.get("sampledAt"), Some(Value::Float(_))));
        let admit = binary(python, &["admit", "--need-gb", "0"], b"");
        assert_eq!(admit.stderr, "");
        assert!(match admit.code {
            0 => admit.stdout.starts_with("admitted: "),
            75 => admit.stdout.starts_with("refused: "),
            _ => false,
        });
        let watch = binary(python, &["watch", "--ticks", "1"], b"");
        assert_eq!(watch.code, 0);
        assert_eq!(watch.stderr, "");
        let first = parse(watch.stdout.lines().next().expect("startup tick"));
        assert_eq!(first.get("type"), Some(&Value::string("level")));
        assert_eq!(first.get("from"), Some(&Value::Null));
    }
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn outside_checkout_matches_python() {
    check_rootless_commands(outside_checkout::Location::Detached);
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn original_binary_rootless_commands_match_python() {
    check_rootless_commands(outside_checkout::Location::Original);
}

// mem_guard.py: def main(argv=None, ctx=None)
fn check_rootless_commands(location: outside_checkout::Location) {
    outside_checkout::compare(
        location,
        env!("CARGO_BIN_EXE_mem-guard"),
        || {
            let mut python = Command::new(oracle_io::python());
            python.arg("-B").arg(repository().join("mem_guard.py"));
            python
        },
        &[
            &["--help"],
            &["status", "--help"],
            &["no-such-command"],
            &["resume-overdue"],
        ],
        b"",
    );
}

#[test]
// mem_guard.py: def main(argv=None, ctx=None)
fn pauser_pid_beyond_machine_integers_matches_python() {
    python_version::require_python();
    let rust = run_binary(false, &["resume-overdue"], b"", "huge-pauser", false);
    let python = run_binary(true, &["resume-overdue"], b"", "huge-pauser", false);
    assert_eq!(rust, python);
    assert_eq!(rust.code, 0);
    assert!(rust.stdout.contains("resumed 1"));
}

// mem_guard.py: def main(argv=None, ctx=None)
fn compare_integer_overflow(scenario: &str) {
    python_version::require_python();
    let home = Temp::new();
    let output = isolated("python3", &home.0)
        .args(["-IB", "-c", include_str!("mem_guard_overflow.pyfragment")])
        .arg(repository())
        .arg(env!("CARGO_BIN_EXE_mem-guard"))
        .arg(scenario)
        .output()
        .expect("overflow oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
// mem_guard_policy.py: def load_config(path=None, *, uid=None)
fn config_integer_overflow_matches_python() {
    compare_integer_overflow("config");
}

#[test]
// mem_guard.py: def _read_paused(self)
fn paused_integer_overflow_matches_python() {
    compare_integer_overflow("paused");
}

#[test]
// mem_guard.py: def register(self, pid, label)
fn registration_integer_overflow_matches_python() {
    compare_integer_overflow("registration");
}

#[test]
// mem_guard.py: def _resume_overdue(ctx, *, strict=False)
fn commands_after_registry_overflow_match_python() {
    let mut suite = Suite::new();
    for args in [
        &["admit", "--need-gb", "1"][..],
        &["status"],
        &["watch", "--ticks", "1"],
        &["hook"],
    ] {
        let mut c = case(args);
        c.input = br#"{"tool_name":"Agent"}"#.to_vec();
        c.registry = "overflow";
        suite.check(c);
    }
    suite.finish();
}

#[test]
// mem_guard_policy.py: def classify(state, cfg=None, *, swap_evidence=None)
fn probe_integer_overflow_matches_python() {
    let mut suite = Suite::new();
    for args in [
        &["status"][..],
        &["admit", "--need-gb", "0"],
        &["admit", "--need-gb", "4"],
        &["hook"],
        &["watch", "--ticks", "1"],
    ] {
        for key in ["availablePercent", "levelAgeSeconds", "vmStatSampledAt"] {
            let mut c = case(args);
            c.input = br#"{"tool_name":"Agent"}"#.to_vec();
            let mut state = swap(1000.0, 0);
            if key == "levelAgeSeconds" {
                state.set("levelSource", Value::string("level-file"));
            }
            state.set(key, Value::Integer("9".repeat(400)));
            c.fixture.states = vec![state];
            suite.check(c);
        }
    }
    suite.finish();
}
