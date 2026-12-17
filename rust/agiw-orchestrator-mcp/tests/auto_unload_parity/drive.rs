use super::*;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};

struct Fixture {
    mono: f64,
    wall: f64,
    step: Value,
    trace: Vec<Value>,
    current: std::sync::Weak<AutoUnloader>,
}

type Shared = Arc<Mutex<Fixture>>;

// auto_unload.py: def _attempt(self, target, mono, wall, memory)
fn callback(shared: &Shared, name: &str, model: Option<&str>) -> au::Reply {
    let mut fixture = shared.lock().unwrap();
    let mut trace = vec![Value::string(name)];
    trace.extend(model.map(Value::string));
    if fixture.step.get("inspect").is_some_and(Value::truthy) {
        let current = fixture.current.upgrade().expect("caller");
        drop(fixture);
        trace.push(current.state());
        fixture = shared.lock().unwrap();
    }
    fixture.trace.push(Value::Array(trace));
    let step = &fixture.step;
    if name == "status" {
        if let Some(raw) = step.get("rawStatus") {
            return Ok(json(text(raw)));
        }
    }
    let Some(value) = step
        .get(name)
        .or_else(|| (name == "route").then(|| step.get("snapshot").unwrap()))
    else {
        return Ok(Value::Null);
    };
    if let Some(class) = value.get("throw") {
        return Err(match (value.get("status"), value.get("message")) {
            (Some(Value::Integer(n)), Some(Value::String(msg))) => au::CallbackError::Refused {
                status: agiw_orchestrator_mcp::py_int::PyInt::from_digits(
                    n.starts_with('-'),
                    n.trim_start_matches('-'),
                ),
                message: msg.as_str().unwrap().to_owned(),
            },
            _ => au::CallbackError::Exception(text(class).to_owned()),
        });
    }
    Ok(value.clone())
}

// test_auto_unload.py: def make(self, *, default_enabled=True, **options)
fn make(root: &Path, shared: &Shared, case: &Value) -> Arc<AutoUnloader> {
    let unload = shared.clone();
    let mut options = Options::new(root, move |id| callback(&unload, "unload", Some(id)));
    let clock = |name: &'static str| -> au::Clock {
        let shared = shared.clone();
        Box::new(move || {
            let fixture = shared.lock().unwrap();
            if fixture.step.get("clockError").map(text) == Some(name) {
                return Err(Error {
                    code: "RUNTIMEERROR",
                    message: name.into(),
                });
            }
            Ok(if name == "clock" {
                fixture.mono
            } else {
                fixture.wall
            })
        })
    };
    options.clock = clock("clock");
    options.now = clock("now");
    options.config_path = root.join("config");
    options.journal_path = root.join("state/journal");
    let bad = root.join("state/bad\0name");
    match case.get("badPath").map(text) {
        Some("config") => options.config_path = bad,
        Some("journal") => options.journal_path = bad,
        Some("lock") => options.lock_path = Some(bad),
        _ => (),
    }
    options.journal_cap = case.get("cap").map_or(au::JOURNAL_CAP_BYTES, int);
    let probe = |key, name: &'static str| -> Option<au::Probe> {
        let fixture = shared.clone();
        if case.get(key) == Some(&Value::Bool(true)) {
            None
        } else {
            Some(Box::new(move || callback(&fixture, name, None)))
        }
    };
    options.busy_fn = probe("noBusy", "busy");
    options.status_fn = probe("noStatus", "status");
    options.route_check_fn = probe("noRoute", "route");
    Arc::new(AutoUnloader::new(options))
}

// test_auto_unload.py: def write_config(self, value, mode=0o600)
fn config(path: &Path, value: &Value) {
    if value == &Value::Null {
        if path.exists() {
            fs::remove_file(path).unwrap();
        }
    } else {
        let data = match value {
            Value::String(s) => s.as_str().unwrap().to_owned(),
            _ => json::dumps(value, json::DUMPS_COMPACT),
        };
        let temp = path.with_extension("edit");
        fs::write(&temp, data).unwrap();
        fs::rename(temp, path).unwrap();
    }
}

// test_auto_unload.py: def journal_rows(self)
fn contents(path: &Path) -> Value {
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Value::Null
        }
        Err(error) => panic!("{error}"),
    };
    let bytes = if info.is_file() {
        Value::string(fs::read_to_string(path).unwrap())
    } else {
        Value::Null
    };
    Value::Array(vec![Value::integer(info.mode().into()), bytes])
}

// test_auto_unload.py: def drive(self, unloader, seconds, make_snapshot, step=5.0)
pub(super) fn run(root: &Path, case: &Value) -> Vec<Value> {
    let shared = Arc::new(Mutex::new(Fixture {
        mono: 100.0,
        wall: 1_700_000_000.0,
        step: Value::Null,
        trace: Vec::new(),
        current: std::sync::Weak::new(),
    }));
    let cfg = root.join("config");
    let journal = root.join("state/journal");
    let mut current = make(root, &shared, case);
    if case.contains_key("collision") {
        fs::File::create_new(
            journal.with_file_name(format!(".journal.{}.compact.tmp", std::process::id())),
        )
        .unwrap();
    }
    let mut other = None;
    let mut results = Vec::new();
    for step in array(case.get("steps").unwrap()) {
        let delta = |key| mem_guard_common::number(step.get(key)).unwrap_or(0.0);
        for _ in 0..step.get("repeat").map_or(1, int) {
            let wall = {
                let mut fixture = shared.lock().unwrap();
                fixture.current = Arc::downgrade(&current);
                fixture.step = step.clone();
                fixture.mono = mem_guard_common::number(step.get("mono"))
                    .unwrap_or_else(|| fixture.mono + delta("dt"));
                fixture.wall += delta("dt");
                fixture.wall += delta("wallDelta");
                fixture.wall
            };
            if let Some(value) = step.get("config") {
                config(&cfg, value);
            }
            if let Some(value) = step.get("obstruct") {
                let held = journal.with_extension("held");
                if value.truthy() {
                    fs::rename(&journal, held).unwrap();
                    fs::create_dir(&journal).unwrap();
                } else {
                    fs::remove_dir(&journal).unwrap();
                    fs::rename(held, &journal).unwrap();
                }
            }
            let result = match step.get("action").map_or("tick", text) {
                "tick" => {
                    let mut sample = step.get("snapshot").unwrap().clone();
                    if matches!(sample, Value::Object(_))
                        && step.get("literal") != Some(&Value::Bool(true))
                    {
                        sample.set("sampledAt", Value::Float(wall - delta("age")));
                    }
                    Ok(current.tick(&sample))
                }
                "enable" => current.set_enabled(step.get("value").unwrap()),
                action => {
                    match action {
                        "close" => current.close(),
                        "restart" => {
                            current.close();
                            current = make(root, &shared, case);
                        }
                        "second" => {
                            other = Some(current);
                            current = make(root, &shared, case);
                        }
                        "switch" => std::mem::swap(&mut current, other.as_mut().unwrap()),
                        "state" => (),
                        _ => panic!("action {action}"),
                    }
                    Ok(current.state())
                }
            };
            let trace = std::mem::take(&mut shared.lock().unwrap().trace);
            results.push(Value::Array(vec![
                response(result),
                Value::Array(trace),
                contents(&cfg),
                contents(&journal),
            ]));
        }
    }
    results.push(Value::Array(vec![
        contents(&root.join("state")),
        contents(&root.join("state").join(au::LOCK_NAME)),
    ]));
    current.close();
    if let Some(other) = other {
        other.close();
    }
    results
}

// auto_unload.py: def _flush_unwritten(self)
pub(super) fn failures() -> Vec<Value> {
    let sample = scenarios::snapshot(vec![scenarios::row("x"), scenarios::row("y")]);
    let one = || scenarios::drive(&sample, 1);
    let mut cases = Vec::new();
    for (key, kinds) in [
        (
            "journal",
            &["fifo", "link", "symlink", "directory", "shared"][..],
        ),
        ("lock", &["fifo", "link", "symlink", "directory", "shared"]),
        ("unsafeConfig", &["fifo", "symlink", "directory", "shared"]),
        ("dir", &["symlink", "shared", "file"]),
    ] {
        for kind in kinds {
            cases.push(Value::object(vec![
                (key, Value::string(kind)),
                (
                    "steps",
                    Value::Array(vec![
                        json(r#"{"action":"state"}"#),
                        scenarios::drive(&sample, 7),
                    ]),
                ),
            ]));
        }
    }
    cases.push(Value::object(vec![
        ("collision", Value::Bool(true)),
        ("cap", Value::integer(1024)),
        ("seed", Value::string("x".repeat(1024))),
        ("steps", Value::Array(vec![scenarios::drive(&sample, 8)])),
    ]));
    let mut invalid = one();
    invalid.set("wallDelta", Value::Float(f64::NAN));
    let mut literal = sample.clone();
    literal.set("sampledAt", Value::Float(1_700_000_310.0));
    invalid.set("snapshot", literal);
    invalid.set("literal", Value::Bool(true));
    let mut normal = sample.clone();
    normal.set("memory", json(r#"{"level":"ok"}"#));
    cases.push(Value::object(vec![(
        "steps",
        Value::Array(vec![scenarios::drive(&normal, 30), invalid, one()]),
    )]));
    let mut failed = one();
    failed.set("clockError", Value::string("clock"));
    let mut unavailable = one();
    unavailable.set("clockError", Value::string("now"));
    cases.push(Value::object(vec![(
        "steps",
        Value::Array(vec![
            one(),
            failed,
            unavailable,
            json(r#"{"action":"restart","clockError":"clock"}"#),
            one(),
        ]),
    )]));
    let mut pending = one();
    pending.set("inspect", Value::Bool(true));
    pending.set("unload", json(r#"{"operationId":"op"}"#));
    let mut block = one();
    block.set("inspect", Value::Bool(true));
    block.set("obstruct", Value::Bool(true));
    block.set(
        "status",
        json(r#"{"operationId":"op","status":"succeeded"}"#),
    );
    let mut retry = one();
    retry.set("obstruct", Value::Bool(false));
    cases.push(Value::object(vec![(
        "steps",
        Value::Array(vec![
            scenarios::drive(&sample, 6),
            pending,
            block,
            one(),
            retry,
            json(r#"{"action":"restart"}"#),
        ]),
    )]));
    cases
}
