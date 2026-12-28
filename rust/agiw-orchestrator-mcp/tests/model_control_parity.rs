#[path = "model_control/auto_unload.rs"]
mod auto_unload;
#[path = "model_control/cli.rs"]
mod cli;
mod fuzz_support;
#[path = "model_control/inventory.rs"]
mod inventory;
#[path = "model_control/journal.rs"]
mod journal;
mod oracle_batch;

use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Temp(PathBuf);

impl Temp {
    // model_control.py: def _find_lms()
    fn new() -> Self {
        Self(mkdtemp("model-control-").expect("mkdtemp"))
    }
}

impl Drop for Temp {
    // model_control.py: def _find_lms()
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove fixture home");
    }
}

// model_control.py: def request(self, action, model_id, *, action_guard=None, speculative=None)
fn compare(script: &str, home: &Path, input: &str, expected: &str) {
    let script = format!("import sys\nassert sys.version_info[:3] == (3, 13, 18)\n{script}");
    let output = oracle_batch::run(
        Command::new(oracle_batch::python())
            .args([
                "-I",
                "-B",
                "-c",
                &script,
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .arg(home)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .current_dir(home)
            .env("HOME", home)
            .env("TMPDIR", home),
        input,
    );
    for (index, (actual, python)) in expected.lines().zip(output.lines()).enumerate() {
        assert_eq!(
            actual,
            python,
            "case {}: {:.1800}",
            index,
            input.lines().nth(index).unwrap_or("")
        );
    }
    assert_eq!(output.lines().count(), expected.lines().count());
    assert_eq!(output.len(), expected.len());
}

use agiw_orchestrator_mcp::eci_fast_check::values::{get, s, text};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_policy;
use agiw_orchestrator_mcp::model_control::journal::{DurableModelJournal, Identity};
use agiw_orchestrator_mcp::model_control::{
    ActionGuard, Cli, ControlError, ModelControl, Options, Outcome, Runner,
};
use fuzz_support::{soup, XorShift64Star};
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCRIPT: &str = r#"
import contextlib, json, os, sys, time, types
from pathlib import Path
sys.path.insert(0,sys.argv[1])
import model_control as m

m.time = types.SimpleNamespace(time=lambda:100.5 if mode.endswith("_integer") else 100.0, monotonic=time.monotonic)
def outcome(call):
    try:
        return call()
    except Exception as error:
        return [type(error).__name__,type(error).__name__.upper(),getattr(error,"status",None),str(error)]

class Store:
    def read(self):
        global reads
        reads += 1
        if mode.startswith("recovery") or reads >= 3:
            return d["after"]
        return d["before" if reads == 1 else "during"]

def plain(a,b):
    trace.append([a,b])
    if mode == "os":
        raise PermissionError("denied")
    if mode == "error":
        raise m.ControlError(502,"bad output")
    if mode == "unexpected":
        raise RuntimeError("opaque")
    if mode == "finish_fault":
        lock.unlink()

def draft(a,b,fields):
    trace.append([a,b,fields])
    if mode == "fallback":
        raise RuntimeError("no draft")

@contextlib.contextmanager
def guard():
    current = control.read()["operationId"]
    trace.extend([control.read(),control.join(0),outcome(lambda:control.request(action,model)),
                  outcome(lambda:control.reconcile(current))])
    if mode == "guard_error":
        raise m.ControlError(409,"held")
    if mode == "cancel":
        trace.append(control.cancel(current))
    try:
        yield
    finally:
        if mode == "late_cancel":
            trace.append(control.cancel())
        trace.append("exit")

for index,line in enumerate(sys.stdin):
    d = json.loads(line)
    mode,action,model = d["mode"],d["action"],d["id"]
    home = Path(sys.argv[2]) / ("p"+str(index))
    home.mkdir(mode=0o700)
    os.environ["HOME"] = str(home)
    journal = home/"journal" if d["durable"] else None
    lock = home/"journal.lock"
    m.uuid = types.SimpleNamespace(uuid4=lambda:types.SimpleNamespace(hex=d["uuid"]))
    m.VERIFY_TIMEOUT = 0.0 if mode == "timeout" else 2.0
    if journal and mode != "missing":
        j = m.DurableModelJournal(journal)
        j.provision_new()
        if mode.startswith("recovery"):
            args = dict(operation_id=d["uuid"],action=action,model_id=model,model_key=model)
            j.begin(**args,started_at=98.0)
            if mode != "recovery_pending":
                j.finish(**args,generation=1,finished_at=99.0,cleanup_confirmed=True)
    if mode.startswith("cli"):
        exe = home/".lmstudio/bin/lms"
        exe.parent.mkdir(parents=True)
        exe.write_text(d["script"])
        exe.chmod(0o700)
    reads,trace = 0,[]
    control = m.ModelControl(Store(),runner=m._run_cli if mode.startswith("cli") else plain,
        memory_config=m.mem_guard.default_config,journal_path=journal)
    if mode != "no_draft":
        control.dflash_runner = draft
    if mode in ("admit_fault","recovery_fault"):
        lock.unlink()
    results = [control.read(),control.join(0),outcome(lambda:control.cancel("wrong")),
               outcome(lambda:control.join(0,operation_id="wrong")),outcome(lambda:control.reconcile(""))]
    results.append(outcome(lambda:control.request(action,model,action_guard=guard,speculative=d["spec"])))
    if mode == "cli_cancel":
        limit = time.monotonic()+3
        try:
            while not (home/"running").exists() and time.monotonic()<limit:
                time.sleep(0.002)
        finally:
            control.cancel()
            control.join(4)
        assert (home/"running").exists()
    results.extend([control.join(4),control.read(),control.cancel(),trace])
    if control.read()["settlement"] == "unconfirmed":
        results.append(outcome(lambda:control.request(action,model)))
    results.extend([outcome(lambda:control.reconcile(d["uuid"])),control.read(),reads])
    if journal and journal.exists():
        results.append(journal.read_text())
    print(json.dumps(results,sort_keys=True,separators=(",",":")))
"#;

// model_control.py: def __init__(self, status, message)
fn outcome(result: Outcome<Value>) -> Value {
    result.unwrap_or_else(|error| {
        Value::Array(vec![
            s(error.class),
            s(error.code()),
            error
                .status
                .map_or(Value::Null, |n| Value::integer(n.into())),
            s(&error.message),
        ])
    })
}

// model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
fn fixture(action: &str, mode: &str, model: &str) -> Value {
    let unloaded = |stamp| {
        Value::object(vec![
            ("sampledAt", Value::Float(stamp)),
            (
                "sources",
                Value::Array(
                    ["lmstudio-api", "lms-ps"]
                        .map(|source| Value::object(vec![("id", s(source)), ("state", s("live"))]))
                        .to_vec(),
                ),
            ),
            (
                "models",
                Value::Array(vec![Value::object(vec![
                    ("id", s(model)),
                    ("host", s("mac")),
                    ("ageSeconds", Value::integer(0)),
                    ("source", s("lmstudio-api")),
                    ("modelKey", s(model)),
                    ("state", s("unloaded")),
                    ("loaded", Value::Bool(false)),
                    ("loadedInstanceIds", Value::Array(vec![])),
                ])]),
            ),
            (
                "memory",
                Value::object(vec![
                    ("pressure", Value::integer(1)),
                    ("availablePercent", Value::integer(60)),
                    ("ramBytes", Value::integer(64 << 30)),
                    ("swapUsedBytes", Value::integer(0)),
                    ("swapTotalBytes", Value::integer(0)),
                    ("compressedBytes", Value::integer(0)),
                    ("wiredBytes", Value::integer(5 << 30)),
                    ("vmFreeBytes", Value::integer(30 << 30)),
                    ("sampledAt", Value::Float(stamp)),
                ]),
            ),
        ])
    };
    let loaded = |stamp| {
        let mut state = unloaded(stamp);
        state.set(
            "models",
            Value::Array(vec![Value::object(vec![
                ("id", s(model)),
                ("host", s("mac")),
                ("ageSeconds", Value::integer(0)),
                ("source", s("lms-ps")),
                ("modelKey", s(model)),
                ("instanceId", s(model)),
                ("state", s("idle")),
                ("loaded", Value::Bool(true)),
                ("loadedInstanceIds", Value::Array(vec![s(model)])),
                ("queued", Value::integer(0)),
            ])]),
        );
        state
    };
    let (mut before, mut after) = if action == "load" {
        (unloaded(100.0), loaded(100.25))
    } else {
        (loaded(100.0), unloaded(100.25))
    };
    let mut during = before.clone();
    match mode {
        "identity" => {
            let Value::Array(rows) = get(&during, "models") else {
                unreachable!()
            };
            let mut rows = rows.clone();
            rows[0].set("modelKey", s("other"));
            during.set("models", Value::Array(rows));
        }
        "pressure" => during.set("memory", Value::Null),
        "stale" => during.set("sampledAt", Value::Float(91.0)),
        "invalid" => before.set("models", Value::Null),
        "cli_integer" | "recovery_integer" => after.set("sampledAt", Value::integer(101)),
        "cli_overlay" | "recovery_overlay" => after.set("fullSampledAt", Value::Float(100.125)),
        "recovery_old_overlay" => after.set("fullSampledAt", Value::Float(99.5)),
        "recovery_stale" => after.set("sampledAt", Value::Float(99.5)),
        "recovery_malformed" => after.set("models", Value::Null),
        "recovery_unknown" => after.set("sources", Value::Null),
        "recovery_old" => after.set("sampledAt", Value::Float(98.0)),
        _ => (),
    }
    let durable = mode.starts_with("recovery")
        || matches!(
            mode,
            "missing"
                | "admit_fault"
                | "finish_fault"
                | "durable"
                | "cli_ok"
                | "cli_overlay"
                | "cli_error"
                | "cli_integer"
        );
    let spec = if matches!(mode, "draft" | "simple" | "fallback" | "no_draft") {
        Value::object(vec![
            ("enabled", Value::Bool(true)),
            ("backend", s("lmstudio-dflash")),
            (
                "type",
                s(if mode == "simple" {
                    "draft-simple"
                } else {
                    "draft-dflash"
                }),
            ),
            ("modelPath", s("draft-file")),
            ("modelKey", s("draft")),
        ])
    } else {
        Value::Null
    };
    let script = match mode {
        "cli_error" => "#!/bin/sh\nprintf 'no' >&2\nexit 7\n",
        "cli_cancel" => "#!/bin/sh\n: > \"$HOME/running\"\nexec /bin/sleep 8\n",
        _ => "#!/bin/sh\nexit 0\n",
    };
    Value::object(vec![
        ("mode", s(mode)),
        ("action", s(action)),
        ("id", s(model)),
        ("durable", Value::Bool(durable)),
        ("before", before),
        ("during", during),
        ("after", after),
        ("spec", spec),
        ("script", s(script)),
    ])
}

// model_control.py: def __init__(self, store, *, runner=_run_cli, memory_config=_memory_config, journal_path=None)
fn prepare(home: &Path, case: &Value, id: &str) -> Option<PathBuf> {
    let mode = text(get(case, "mode"));
    let model = text(get(case, "id"));
    if mode.starts_with("cli") {
        let path = home.join(".lmstudio/bin/lms");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text(get(case, "script"))).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    if !get(case, "durable").truthy() {
        return None;
    }
    let path = home.join("journal");
    if mode != "missing" {
        let journal = DurableModelJournal::new(&path).unwrap();
        journal.provision_new().unwrap();
        if mode.starts_with("recovery") {
            let identity = Identity {
                operation_id: id,
                action: text(get(case, "action")),
                model_id: model,
                model_key: model,
            };
            journal.begin(identity, 98.0).unwrap();
            if mode != "recovery_pending" {
                journal.finish(identity, 1, 99.0, true, None).unwrap();
            }
        }
    }
    Some(path)
}

type Trace = Arc<Mutex<Vec<Value>>>;

// model_control.py: def run_plain_load(a, m)
fn runner(mode: &str, home: &Path, trace: Trace) -> Runner {
    if mode.starts_with("cli") {
        let root = home.to_owned();
        return Runner::Cli(Cli::new(root.clone(), move |exe| {
            assert_eq!(exe, root.join(".lmstudio/bin/lms"));
            let mut cmd = Command::new(exe);
            cmd.env_clear().env("HOME", &root);
            cmd
        }));
    }
    let lock = home.join("journal.lock");
    let mode = mode.to_owned();
    Runner::Injected(Box::new(move |a, b| {
        trace.lock().unwrap().push(Value::Array(vec![s(a), s(b)]));
        match mode.as_str() {
            "os" => Err(ControlError::exception("PermissionError", "denied")),
            "error" => Err(ControlError::new(502, "bad output")),
            "unexpected" => Err(ControlError::exception("RuntimeError", "opaque")),
            "finish_fault" => {
                fs::remove_file(&lock).unwrap();
                Ok(())
            }
            _ => Ok(()),
        }
    }))
}

// model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
fn guard(control: ModelControl, mode: &str, trace: Trace) -> ActionGuard {
    let mode = mode.to_owned();
    Box::new(move || {
        let status = control.read();
        let current = get(&status, "operationId").clone();
        let mut events = trace.lock().unwrap();
        events.extend([
            status,
            Value::Bool(control.join(&Value::integer(0), None)?),
            outcome(control.request(&Value::Null, &Value::Null, None, None)),
            outcome(control.reconcile(&current)),
        ]);
        if mode == "guard_error" {
            return Err(ControlError::new(409, "held"));
        }
        if mode == "cancel" {
            events.push(control.cancel(Some(text(&current)))?);
        }
        drop(events);
        Ok(Box::new(move || {
            if mode == "late_cancel" {
                trace.lock().unwrap().push(control.cancel(None)?);
            }
            trace.lock().unwrap().push(s("exit"));
            Ok(())
        }))
    })
}

// model_control.py: def request(self, action, model_id, *, action_guard=None, speculative=None)
fn scenario(case: &mut Value, home: &Path) -> Value {
    fs::create_dir(home).unwrap();
    fs::set_permissions(home, fs::Permissions::from_mode(0o700)).unwrap();
    let mode = text(get(case, "mode"));
    let id = "0123456789abcdef0123456789abcdef";
    let journal_path = prepare(home, case, id);
    let trace = Trace::default();
    let reads = Arc::new(AtomicUsize::new(0));
    let index = reads.clone();
    let states = ["before", "during", "after"].map(|name| get(case, name).clone());
    let recovery = mode.starts_with("recovery");
    let store = move || {
        let i = index.fetch_add(1, Ordering::Relaxed);
        Ok(states[if recovery { 2 } else { i.min(2) }].clone())
    };
    let mut options = Options::new(store, runner(mode, home, trace.clone()));
    options.journal_path = journal_path.clone();
    let now = if mode.ends_with("_integer") {
        100.5
    } else {
        100.0
    };
    options.now = Box::new(move || now);
    options.verify_timeout = if mode == "timeout" {
        Duration::ZERO
    } else {
        Duration::from_secs(2)
    };
    options.memory_config = Box::new(|| Some(mem_guard_policy::default_config()));
    if mode != "no_draft" {
        let fallback = mode == "fallback";
        let log = trace.clone();
        options.dflash_runner = Some(Box::new(move |a, b, fields| {
            log.lock()
                .unwrap()
                .push(Value::Array(vec![s(a), s(b), fields.clone()]));
            if fallback {
                Err(ControlError::exception("RuntimeError", "no draft"))
            } else {
                Ok(())
            }
        }));
    }
    let control = ModelControl::new(options).unwrap();
    if matches!(mode, "admit_fault" | "recovery_fault") {
        fs::remove_file(home.join("journal.lock")).unwrap();
    }
    let mut results = vec![
        control.read(),
        Value::Bool(control.join(&Value::integer(0), None).unwrap()),
        outcome(control.cancel(Some("wrong"))),
        outcome(
            control
                .join(&Value::integer(0), Some("wrong"))
                .map(Value::Bool),
        ),
        outcome(control.reconcile(&s(""))),
    ];
    let action = get(case, "action");
    let model = get(case, "id");
    let accepted = outcome(control.request(
        action,
        model,
        Some(guard(control.clone(), mode, trace.clone())),
        Some(get(case, "spec").clone()),
    ));
    let uuid = accepted
        .get("operationId")
        .cloned()
        .unwrap_or_else(|| s(id));
    if accepted.contains_key("operationId") {
        assert_eq!(text(&uuid).len(), 32);
        assert_eq!(&text(&uuid)[12..13], "4");
        assert!(matches!(&text(&uuid)[16..17], "8" | "9" | "a" | "b"));
    }
    results.push(accepted);
    if mode == "cli_cancel" {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !home.join("running").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        control.cancel(None).unwrap();
        assert!(control.join(&Value::integer(4), None).unwrap());
        assert!(home.join("running").exists());
    }
    assert!(control.join(&Value::integer(4), None).unwrap());
    results.extend([
        Value::Bool(true),
        control.read(),
        control.cancel(None).unwrap(),
        Value::Array(trace.lock().unwrap().clone()),
    ]);
    if get(&control.read(), "settlement") == &s("unconfirmed") {
        results.push(outcome(control.request(action, model, None, None)));
    }
    results.extend([
        outcome(control.reconcile(&uuid)),
        control.read(),
        Value::integer(reads.load(Ordering::Relaxed) as i128),
    ]);
    if let Some(path) = journal_path.filter(|p| p.exists()) {
        results.push(Value::string(fs::read_to_string(path).unwrap()));
    }
    case.set("uuid", uuid);
    Value::Array(results)
}

#[test]
// model_control.py: def _work(self, action, model_id, model_key, started, action_guard=None, operation=None, speculative=None)
fn controller() {
    let modes = [
        "plain",
        "guard_error",
        "cancel",
        "late_cancel",
        "error",
        "os",
        "unexpected",
        "draft",
        "simple",
        "fallback",
        "no_draft",
        "timeout",
        "identity",
        "pressure",
        "stale",
        "invalid",
        "missing",
        "admit_fault",
        "finish_fault",
        "durable",
        "recovery",
        "recovery_pending",
        "recovery_fault",
        "recovery_stale",
        "recovery_malformed",
        "recovery_unknown",
        "recovery_old",
        "recovery_old_overlay",
        "recovery_overlay",
        "cli_overlay",
        "cli_ok",
        "cli_integer",
        "recovery_integer",
        "cli_error",
        "cli_cancel",
    ];
    let mut cases = Vec::new();
    for action in ["load", "unload"] {
        for mode in modes {
            cases.push(fixture(action, mode, "publisher/model"));
        }
    }
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xA68D5, |s| s.parse().expect("seed"));
    let n = std::env::var("AGIW_FUZZ_CASES").map_or(128, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..n {
        let model = if rng.below(4) == 0 {
            soup(&mut rng, 8)
        } else {
            format!("model+{}", rng.next_u64())
        };
        let mut case = fixture(
            rng.choice(&["load", "unload"]),
            rng.choice(&modes[..16]),
            &model,
        );
        if rng.below(3) == 0 {
            case.set(
                "spec",
                Value::object(vec![
                    ("backend", s("lmstudio-dflash")),
                    ("enabled", Value::Bool(rng.below(4) != 0)),
                    ("modelPath", s(soup(&mut rng, 9))),
                ]),
            );
        }
        cases.push(case);
    }
    let temp = Temp::new();
    let mut input = String::new();
    let mut answers = String::new();
    for (i, case) in cases.iter_mut().enumerate() {
        let result = scenario(case, &temp.0.join(format!("r{i}")));
        writeln!(input, "{}", json::dumps(case, DUMPS_COMPACT_SORTED)).unwrap();
        writeln!(answers, "{}", json::dumps(&result, DUMPS_COMPACT_SORTED)).unwrap();
    }
    compare(SCRIPT, &temp.0, &input, &answers);
}

#[test]
// model_control.py: def join(self, timeout, *, operation_id=None)
fn invalid_timeout_and_selection() {
    let home = Temp::new();
    let control = ModelControl::new(Options::new(
        || panic!("no store read"),
        Runner::Injected(Box::new(|_, _| panic!("no dispatch"))),
    ))
    .unwrap();
    let mut input = String::new();
    let mut expected = String::new();
    for value in [
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Array(vec![]),
        Value::Object(vec![]),
        Value::integer(-1),
        Value::Float(-0.5),
        Value::Float(0.0),
        Value::integer(1),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Integer("1".to_owned() + &"0".repeat(350)),
        s(""),
        s("1"),
        s("stale"),
        json::loads_with_message(r#""\ud800""#).unwrap(),
    ] {
        let result = Value::Array(vec![
            outcome(control.join(&value, None).map(Value::Bool)),
            outcome(control.reconcile(&value)),
        ]);
        writeln!(input, "{}", json::dumps(&value, DUMPS_COMPACT_SORTED)).unwrap();
        writeln!(expected, "{}", json::dumps(&result, DUMPS_COMPACT_SORTED)).unwrap();
    }
    compare(
        r#"
import json,sys
sys.path.insert(0,sys.argv[1])
import model_control as m
controller = m.ModelControl(None,runner=None)
def invoke(fn,v):
    try:
        return fn(v)
    except Exception as e:
        return [type(e).__name__,type(e).__name__.upper(),getattr(e,'status',None),str(e)]
for line in sys.stdin:
    v = json.loads(line)
    print(json.dumps([invoke(fn,v) for fn in (controller.join,controller.reconcile)],sort_keys=True,separators=(',',':')))
"#,
        &home.0,
        &input,
        &expected,
    )
}

#[test]
fn panic_in_runner_exits_guard_and_fails_unconfirmed() {
    let case = fixture("unload", "plain", "publisher/model");
    let snapshot = get(&case, "before").clone();
    let mut options = Options::new(
        move || Ok(snapshot.clone()),
        Runner::Injected(Box::new(|_, _| panic!("runner"))),
    );
    options.now = Box::new(|| 100.);
    let control = ModelControl::new(options).unwrap();
    let trace = Trace::default();
    control
        .request(
            &s("unload"),
            get(&case, "id"),
            Some(guard(control.clone(), "plain", trace.clone())),
            None,
        )
        .unwrap();
    assert!(control.join(&Value::integer(4), None).unwrap());
    let status = control.read();
    assert_eq!(get(&status, "status"), &s("failed"));
    assert_eq!(get(&status, "settlement"), &s("unconfirmed"));
    assert_eq!(trace.lock().unwrap().last(), Some(&s("exit")));
}
