use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, CommandSpec, RouterRecordCache};
use agiw_orchestrator_mcp::telemetry_router_listed::LastRouterObservation;
use agiw_orchestrator_mcp::telemetry_router_observation::ObservationContext;
use agiw_orchestrator_mcp::telemetry_router_projection::ProjectionError;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

pub const NOW: f64 = 1_700_000_000.0;
type Runner = fn(&CommandSpec) -> CommandOutcome;

// telemetry.py: def _router_observation(now)
pub fn sample<T>(
    home: &Path,
    sleeper: &mut dyn FnMut(f64),
    run: impl FnOnce(&mut ObservationContext<'_, Runner>) -> T,
) -> T {
    let root = home.join(".local/state/codemode-router");
    let script = home.join("pipeline_router.py");
    let mut runner: Runner = |_| CommandOutcome::TimedOut;
    run(&mut ObservationContext {
        runner: &mut runner,
        root: &root,
        router_script: script.to_str().unwrap(),
        uid: home.metadata().unwrap().uid(),
        active_path: &root.join("active.json"),
        reader_blocked: false,
        monitor_holds: false,
        cache: &mut RouterRecordCache::default(),
        sleeper,
        last: &LastRouterObservation::new(),
    })
}

// telemetry.py: def _router_namespace_initialized()
pub fn initialize(home: &Path) {
    let root = home.join(".local/state/codemode-router");
    for dir in [&root, &root.join("archive"), &root.join("checkpoints")] {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    write(&root.join("owner.lock"), "");
}

// telemetry.py: def _safe_file(path, limit)
pub fn write(path: &Path, data: &str) {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

// telemetry.py: def _router_observation(now)
pub fn router(primary: Value, rows: Vec<Value>) -> Value {
    Value::object(vec![
        ("primary", primary),
        ("rows", Array(rows)),
        ("lanes", Array(vec![])),
        ("error", Null),
        ("truncated", Bool(false)),
        ("admission", Null),
        (
            "install",
            Value::object(vec![("state", s("installed")), ("inProgress", Bool(false))]),
        ),
    ])
}

// telemetry.py: def _router_observation(now)
pub fn row(state: &str, live: bool) -> Value {
    Value::object(vec![
        ("runId", s("run.A")),
        ("state", s(state)),
        ("layout", s("per-run")),
        ("live", Bool(live)),
        ("lock", s(if live { "held" } else { "free" })),
        ("lockHeld", Bool(live)),
        ("lockBound", Bool(live)),
        ("pid", Null),
        ("stage", s("checks")),
        ("client", s("editor")),
        ("host", Null),
        (
            "note",
            Value::object(vec![
                ("resource", s("mac-pair")),
                ("untilUnix", Float(NOW + 12.75)),
            ]),
        ),
        ("collision", Bool(false)),
        ("recoveryRequired", Bool(false)),
        ("startedUnix", Float(NOW - 12.0)),
        ("recordedUnix", Null),
        ("_record", Null),
        ("readable", Bool(true)),
        ("valid", Bool(true)),
    ])
}

// telemetry.py: def _router_observation(now)
pub fn without(mut row: Value, key: &str) -> Value {
    if let Object(fields) = &mut row {
        fields.retain(|(name, _)| name != key);
    }
    row
}

// telemetry.py: def _router_observation(now)
pub fn compare(case: &Value, actual: Result<Value, ProjectionError>, expected: &Value) {
    let result = match actual {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(err) => Value::object(vec![("raised", s(err.code.to_ascii_uppercase()))]),
    };
    assert_eq!(
        json::dumps(&result, json::DUMPS_COMPACT_SORTED),
        json::dumps(expected, json::DUMPS_COMPACT_SORTED),
        "{case:?}"
    );
}
