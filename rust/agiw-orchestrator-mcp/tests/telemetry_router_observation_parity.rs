pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, CommandSpec, RouterRecordCache};
use agiw_orchestrator_mcp::telemetry_records::TelemetryError;
use agiw_orchestrator_mcp::telemetry_router_listed::{
    last_router_observation, LastRouterObservation,
};
use agiw_orchestrator_mcp::telemetry_router_observation::{observe_router, ObservationContext};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};
use suite_oracle::{corpus, Oracle, XorShift64Star};

const SCRIPT: &str = "/fixture/pipeline_router.py";
const T0: f64 = 1_705_276_800.0;
const NOW: f64 = 1_705_276_810.0;
const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const RUN_A: &str = "01234567-89ab-4cde-8fab-0123456789ab";
const RUN_B: &str = "01234567-89ab-4cde-8fab-0123456789ac";
const RUN_C: &str = "01234567-89ab-4cde-8fab-0123456789ad";
const RUN_D: &str = "01234567-89ab-4cde-8fab-0123456789ae";
const RUN_E: &str = "01234567-89ab-4cde-8fab-0123456789af";
const RUN_F: &str = "01234567-89ab-4cde-8fab-0123456789b0";

struct LockHold(Child);

impl Drop for LockHold {
    // telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

struct Flags {
    absent: bool,
    per_run: bool,
    legacy: bool,
    mixed: bool,
    running: bool,
    waiting: bool,
    admitting: bool,
    unverified: bool,
    unreadable: bool,
    unresolved: bool,
    archived: bool,
    collisions: bool,
    truncated: bool,
    error: bool,
    primary: bool,
    read_false: bool,
    states: BTreeSet<String>,
}

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn write_private(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn hold(path: &Path) -> LockHold {
    write_private(path, b"");
    let mut child = Command::new("python3")
        .arg("-c")
        .arg("import fcntl,os,sys; fd=os.open(sys.argv[1], os.O_RDWR); fcntl.flock(fd, fcntl.LOCK_EX); print('held', flush=True); sys.stdin.read()")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    loop {
        let mut byte = [0u8; 1];
        assert_eq!(stdout.read(&mut byte).unwrap(), 1);
        if byte[0] == b'\n' {
            break;
        }
        line.push(char::from(byte[0]));
    }
    assert_eq!(line, "held");
    LockHold(child)
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn make_root(home: &Path, name: &str) -> PathBuf {
    let path = home.join(name);
    fs::create_dir_all(path.join("active")).unwrap();
    fs::create_dir_all(path.join("notes")).unwrap();
    fs::create_dir_all(path.join("locks")).unwrap();
    fs::create_dir_all(path.join("archive")).unwrap();
    let root = path.canonicalize().unwrap();
    for dir in [
        root.as_path(),
        &root.join("active"),
        &root.join("notes"),
        &root.join("locks"),
        &root.join("archive"),
    ] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn set_mtime(path: &Path, secs: u64) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False) -> tuple[str, float, float] | None
fn record(
    run_id: &str,
    sha: &str,
    stage: &str,
    started: f64,
    recorded: Option<f64>,
    lock: Option<(u64, u64)>,
) -> Value {
    let mut pairs = vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(sha)),
        ("stage", Value::string(stage)),
        ("startedUnix", Value::Float(started)),
    ];
    if let Some((dev, ino)) = lock {
        pairs.push((
            "runLock",
            Value::object(vec![
                ("dev", Value::integer(i128::from(dev))),
                ("ino", Value::integer(i128::from(ino))),
            ]),
        ));
    }
    if let Some(recorded) = recorded {
        pairs.push(("sequence", Value::integer(1)));
        pairs.push((
            "checkpoint",
            Value::object(vec![
                ("schemaVersion", Value::integer(1)),
                ("runId", Value::string(run_id)),
                ("inputSha256", Value::string(sha)),
                ("sequence", Value::integer(1)),
                ("stage", Value::string(stage)),
                ("evidence", Value::object(vec![])),
                ("recordedUnix", Value::Float(recorded)),
            ]),
        ));
    } else {
        pairs.push(("checkpoint", Value::Null));
    }
    Value::object(pairs)
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False) -> tuple[str, float, float] | None
fn write_json(path: &Path, value: &Value) {
    write_private(path, json::dumps(value, json::DUMPS_COMPACT).as_bytes());
}

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn lock_identity(path: &Path) -> (u64, u64) {
    let meta = fs::metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn free_lock(root: &Path, run_id: &str) -> (u64, u64) {
    let path = root.join("locks").join(format!("{run_id}.lock"));
    write_private(&path, b"");
    lock_identity(&path)
}

// telemetry.py: def _router_note(root: Path, run_id: str) -> dict[str, Any] | None
fn specialize(template: &Value, run_id: &str, sha: &str, phase: &str) -> Value {
    let mut note = template.clone();
    note.set("runId", Value::string(run_id));
    note.set("inputSha256", Value::string(sha));
    note.set("phase", Value::string(phase));
    note
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn fake_outcome(outcome: &str, output: &str) -> CommandOutcome {
    match outcome {
        "ok" => CommandOutcome::Exited {
            code: Some(0),
            stdout: output.as_bytes().to_vec(),
        },
        "TIMEOUTERROR" => CommandOutcome::TimedOut,
        "FILENOTFOUNDERROR" => CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR")),
        "PERMISSIONERROR" => CommandOutcome::NotStarted(TelemetryError("PERMISSIONERROR")),
        "OSERROR" => CommandOutcome::Exited {
            code: Some(3),
            stdout: output.as_bytes().to_vec(),
        },
        "VALUEERROR" => CommandOutcome::Oversized,
        "RUNTIMEERROR" => CommandOutcome::NotStarted(TelemetryError("RUNTIMEERROR")),
        other => panic!("unknown fake outcome {other}"),
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn reply_value(replies: &[(String, String)]) -> Value {
    Value::Array(
        replies
            .iter()
            .map(|(outcome, output)| {
                Value::object(vec![
                    ("outcome", Value::string(outcome.clone())),
                    ("output", Value::string(output.clone())),
                ])
            })
            .collect(),
    )
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn scripted(replies: Vec<(String, String)>) -> impl FnMut(&CommandSpec) -> CommandOutcome {
    let mut index = 0;
    move |_spec: &CommandSpec| {
        if index >= replies.len() {
            return CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR"));
        }
        let (outcome, output) = &replies[index];
        index += 1;
        fake_outcome(outcome, output)
    }
}

// telemetry.py: def _router_work_argv(args: list[str]) -> bool
fn command(interpreter: &str, mode: &str) -> String {
    format!("{interpreter} -I -B {SCRIPT} {mode}")
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn stamp_at(extra: u32) -> String {
    let minute = extra / 60;
    let second = extra % 60;
    format!("Mon Jan 15 00:{minute:02}:{second:02} 2024")
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn ps_line(pid: u64, extra: u32, cmd: &str) -> String {
    format!(" {pid} {} {cmd}\n", stamp_at(extra))
}

// telemetry.py: def _parse_lsof(listing: str) -> list[tuple[int, str, str]]
fn lsof_owner(root: &Path) -> String {
    let owner = root.join("owner.lock");
    format!("p41\nf1\nau\nn{}\n", owner.to_str().unwrap())
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn owner_replies(root: &Path) -> Vec<(String, String)> {
    let listing = lsof_owner(root);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let mut replies = Vec::new();
    for _ in 0..4 {
        replies.push(("ok".to_string(), listing.clone()));
        replies.push(("ok".to_string(), ps.clone()));
    }
    replies
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn dumps(value: &Value) -> String {
    json::dumps(value, json::DUMPS_COMPACT)
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn py_text(key: &agiw_orchestrator_mcp::json::PyStr) -> Option<&str> {
    key.as_str()
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn drop_key(value: &mut Value, key: &str) {
    if let Value::Object(pairs) = value {
        pairs.retain(|(name, _)| py_text(name) != Some(key));
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn underscore_keys(value: &Value, names: &mut Vec<String>) {
    if let Value::Object(pairs) = value {
        for (key, _) in pairs {
            if let Some(text) = py_text(key) {
                if text.starts_with('_') && !names.iter().any(|item| item == text) {
                    names.push(text.to_string());
                }
            }
        }
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn align_object(python: &mut Value, rust: &mut Value) {
    let mut names = Vec::new();
    underscore_keys(python, &mut names);
    underscore_keys(rust, &mut names);
    for key in &names {
        let left = python.contains_key(key.as_str());
        let right = rust.contains_key(key.as_str());
        if left && !right {
            drop_key(python, key);
        } else if right && !left {
            drop_key(rust, key);
        }
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn align_field(python: &mut Value, rust: &mut Value, key: &str) {
    match (python.get(key).cloned(), rust.get(key).cloned()) {
        (Some(Value::Array(ref mut left)), Some(Value::Array(ref mut right))) => {
            let count = left.len().min(right.len());
            for index in 0..count {
                align_object(&mut left[index], &mut right[index]);
            }
            python.set(key, Value::Array(std::mem::take(left)));
            rust.set(key, Value::Array(std::mem::take(right)));
        }
        (Some(mut left), Some(mut right)) => {
            align_object(&mut left, &mut right);
            python.set(key, left);
            rust.set(key, right);
        }
        _ => {}
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn align(python: &Value, rust: &Value) -> (Value, Value) {
    let mut python = python.clone();
    let mut rust = rust.clone();
    align_field(&mut python, &mut rust, "rows");
    align_field(&mut python, &mut rust, "primary");
    (python, rust)
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn note_flags(obs: &Value, flags: &mut Flags) {
    match text_of(obs.get("layout").unwrap_or(&Value::Null)) {
        "absent" => flags.absent = true,
        "per-run" => flags.per_run = true,
        "legacy" => flags.legacy = true,
        "mixed" => flags.mixed = true,
        _ => {}
    }
    if !matches!(obs.get("error"), Some(Value::Null) | None) {
        flags.error = true;
    }
    if obs.get("truncated") == Some(&Value::Bool(true)) {
        flags.truncated = true;
    }
    if let Some(Value::Array(items)) = obs.get("collisions") {
        if !items.is_empty() {
            flags.collisions = true;
        }
    }
    if !matches!(obs.get("primary"), Some(Value::Null) | None) {
        flags.primary = true;
    }
    if let Some(Value::Array(items)) = obs.get("rows") {
        for row in items {
            if row.get("read") == Some(&Value::Bool(false)) {
                flags.read_false = true;
            }
            let state = text_of(row.get("state").unwrap_or(const { &Value::Null }));
            if !state.is_empty() {
                flags.states.insert(state.to_string());
            }
            match state {
                "running" => flags.running = true,
                "waiting" => flags.waiting = true,
                "admitting" => flags.admitting = true,
                "unverified" => flags.unverified = true,
                "unreadable" => flags.unreadable = true,
                "unresolved" => flags.unresolved = true,
                "archived-uncleared" => flags.archived = true,
                _ => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn ask(
    oracle: &mut Oracle,
    root: &Path,
    uid: u32,
    blocked: bool,
    monitor: bool,
    replies: Vec<(String, String)>,
    name: &str,
    flags: &mut Flags,
) -> Value {
    let active = root.join("active.json");
    let case = Value::object(vec![
        ("kind", Value::string("observe")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(blocked)),
        ("monitor", Value::Bool(monitor)),
        ("active", Value::string(active.to_str().unwrap())),
        ("now", Value::Float(NOW)),
        ("replies", reply_value(&replies)),
    ]);
    let python = oracle.ask(&case);
    assert!(
        matches!(python, Value::Object(_)),
        "{name} oracle {python:?}"
    );
    let mut cache = RouterRecordCache::default();
    let last = LastRouterObservation::new();
    let mut sleeper = |_seconds: f64| {};
    let mut runner = scripted(replies);
    let mut context = ObservationContext {
        runner: &mut runner,
        root,
        router_script: SCRIPT,
        uid,
        active_path: &active,
        reader_blocked: blocked,
        monitor_holds: monitor,
        cache: &mut cache,
        sleeper: &mut sleeper,
        last: &last,
    };
    let rust = observe_router(&mut context, NOW);
    let cached = last_router_observation(&last, NOW, 5.0).expect(name);
    assert_eq!(dumps(&rust), dumps(&cached), "{name} last");
    let (left, right) = align(&python, &rust);
    assert_eq!(dumps(&left), dumps(&right), "{name}");
    note_flags(&python, flags);
    python
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn calibrated_replies(oracle: &mut Oracle, root: &Path, name: &str) -> Vec<(String, String)> {
    let active = root.join("active.json");
    let answer = oracle.ask(&Value::object(vec![
        ("kind", Value::string("owner-replies")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("active", Value::string(active.to_str().unwrap())),
        ("started", Value::Float(T0)),
    ]));
    let Some(Value::Array(items)) = answer.get("replies") else {
        panic!("{name} owner calibration {answer:?}");
    };
    let once: Vec<(String, String)> = items
        .iter()
        .map(|item| {
            (
                text_of(item.get("outcome").unwrap_or(&Value::Null)).to_string(),
                text_of(item.get("output").unwrap_or(&Value::Null)).to_string(),
            )
        })
        .collect();
    assert!(!once.is_empty(), "{name} owner calibration empty");
    let mut replies = Vec::new();
    for _ in 0..4 {
        replies.extend(once.iter().cloned());
    }
    replies
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn ask_flip(
    oracle: &mut Oracle,
    root: &Path,
    uid: u32,
    replies: Vec<(String, String)>,
    name: &str,
    flags: &mut Flags,
) -> Value {
    let active = root.join("active.json");
    let original = fs::read(&active).unwrap();
    set_mtime(&active, 1_700_000_400);
    let case = Value::object(vec![
        ("kind", Value::string("observe")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(false)),
        ("monitor", Value::Bool(false)),
        ("active", Value::string(active.to_str().unwrap())),
        ("now", Value::Float(NOW)),
        ("replies", reply_value(&replies)),
        ("flipActive", Value::Bool(true)),
    ]);
    let python = oracle.ask(&case);
    assert!(
        matches!(python, Value::Object(_)),
        "{name} oracle {python:?}"
    );
    write_private(&active, &original);
    set_mtime(&active, 1_700_000_400);
    let mut cache = RouterRecordCache::default();
    let last = LastRouterObservation::new();
    let mut sleeper = |_seconds: f64| {};
    let mut index = 0;
    let mut flipped = false;
    let active_flip = active.clone();
    let mut runner = move |_spec: &CommandSpec| {
        if !flipped {
            flipped = true;
            write_private(&active_flip, b"{\"changed\":true}");
        }
        if index >= replies.len() {
            return CommandOutcome::NotStarted(TelemetryError("FILENOTFOUNDERROR"));
        }
        let (outcome, output) = &replies[index];
        index += 1;
        fake_outcome(outcome, output)
    };
    let mut context = ObservationContext {
        runner: &mut runner,
        root,
        router_script: SCRIPT,
        uid,
        active_path: &active,
        reader_blocked: false,
        monitor_holds: false,
        cache: &mut cache,
        sleeper: &mut sleeper,
        last: &last,
    };
    let rust = observe_router(&mut context, NOW);
    let cached = last_router_observation(&last, NOW, 5.0).expect(name);
    assert_eq!(dumps(&rust), dumps(&cached), "{name} last");
    let (left, right) = align(&python, &rust);
    assert_eq!(dumps(&left), dumps(&right), "{name}");
    note_flags(&python, flags);
    python
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn bound_held(root: &Path, run_id: &str) -> (LockHold, Option<(u64, u64)>) {
    let path = root.join("locks").join(format!("{run_id}.lock"));
    write_private(&path, b"");
    let identity = lock_identity(&path);
    let held = hold(&path);
    (held, Some(identity))
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn write_run(
    root: &Path,
    run_id: &str,
    sha: &str,
    stage: &str,
    body: &[u8],
    lock: Option<(u64, u64)>,
    secs: u64,
) {
    let path = root.join("active").join(format!("{run_id}.json"));
    if body.is_empty() {
        let value = record(run_id, sha, stage, T0, Some(T0), lock);
        write_json(&path, &value);
    } else {
        write_private(&path, body);
    }
    set_mtime(&path, secs);
}

// telemetry.py: def _router_policy(root: Path, install: dict[str, Any]) -> dict[str, Any]
fn write_policy(root: &Path, schema: &Value, multi: bool) {
    let key = if multi { "policyMulti" } else { "policySingle" };
    if let Some(policy) = schema.get(key) {
        write_json(&root.join("policy.json"), policy);
    }
    if let Some(fence) = schema.get("fence") {
        if !matches!(fence, Value::Null) {
            write_json(&root.join("install-fence.json"), fence);
        }
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn phase_of(schema: &Value, want: &str) -> Option<String> {
    let Value::Array(items) = schema.get("phases")? else {
        return None;
    };
    items.iter().find_map(|item| {
        item.as_str()
            .filter(|text| *text == want)
            .map(str::to_owned)
    })
}

// telemetry.py: def _router_observation(now: float) -> dict[str, Any]
fn schema_count(schema: &Value, key: &str) -> u64 {
    schema
        .get(key)
        .map(dumps)
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| panic!("schema {key}"))
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn rows(obs: &Value) -> &[Value] {
    match obs.get("rows") {
        Some(Value::Array(items)) => items,
        _ => &[],
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn fully_read(obs: &Value) -> usize {
    rows(obs)
        .iter()
        .filter(|row| row.get("read") != Some(&Value::Bool(false)))
        .count()
}

#[test]
// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn observe_router_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_observation.pyfragment"));
    let home = oracle.home.clone();
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let schema = oracle.ask(&Value::object(vec![("kind", Value::string("schema"))]));
    assert!(matches!(schema, Value::Object(_)), "schema {schema:?}");
    let mut flags = Flags {
        absent: false,
        per_run: false,
        legacy: false,
        mixed: false,
        running: false,
        waiting: false,
        admitting: false,
        unverified: false,
        unreadable: false,
        unresolved: false,
        archived: false,
        collisions: false,
        truncated: false,
        error: false,
        primary: false,
        read_false: false,
        states: BTreeSet::new(),
    };
    let missing = home.join("missing-root");
    ask(
        &mut oracle,
        &missing,
        uid,
        true,
        false,
        vec![],
        "missing",
        &mut flags,
    );
    let root = make_root(&home, "empty");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "empty",
        &mut flags,
    );
    let root = make_root(&home, "active-unsafe");
    fs::set_permissions(root.join("active"), fs::Permissions::from_mode(0o755)).unwrap();
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "active-unsafe",
        &mut flags,
    );
    let root = make_root(&home, "locks-unsafe");
    write_run(&root, RUN_A, SHA, "started", b"", None, 1_700_000_100);
    fs::set_permissions(root.join("locks"), fs::Permissions::from_mode(0o755)).unwrap();
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "locks-unsafe",
        &mut flags,
    );
    let root = make_root(&home, "live-note");
    let (hold_a, bound) = bound_held(&root, RUN_A);
    write_run(&root, RUN_A, SHA, "started", b"", bound, 1_700_000_110);
    if let Some(template) = schema
        .get("note")
        .filter(|item| !matches!(item, Value::Null))
    {
        let phase = phase_of(&schema, "running").unwrap_or_else(|| "running".to_string());
        write_json(
            &root.join("notes").join(format!("{RUN_A}.json")),
            &specialize(template, RUN_A, SHA, &phase),
        );
    }
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "live-note",
        &mut flags,
    );
    drop(hold_a);
    let root = make_root(&home, "live-bare");
    let (hold_a, bound) = bound_held(&root, RUN_A);
    write_run(&root, RUN_A, SHA, "started", b"", bound, 1_700_000_120);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "live-bare",
        &mut flags,
    );
    drop(hold_a);
    let root = make_root(&home, "note-foreign");
    let (hold_a, bound) = bound_held(&root, RUN_A);
    write_run(&root, RUN_A, SHA, "started", b"", bound, 1_700_000_130);
    if let Some(template) = schema
        .get("note")
        .filter(|item| !matches!(item, Value::Null))
    {
        write_json(
            &root.join("notes").join(format!("{RUN_A}.json")),
            &specialize(template, RUN_A, SHA_B, "running"),
        );
    }
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "note-foreign",
        &mut flags,
    );
    drop(hold_a);
    let root = make_root(&home, "incomplete");
    let (hold_a, bound) = bound_held(&root, RUN_A);
    write_run(&root, RUN_A, SHA, "incomplete", b"", bound, 1_700_000_140);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "incomplete",
        &mut flags,
    );
    drop(hold_a);
    let root = make_root(&home, "archived");
    let bound = free_lock(&root, RUN_A);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_150,
    );
    write_private(&root.join("archive").join(format!("{RUN_A}.json")), b"{}");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "archived",
        &mut flags,
    );
    let root = make_root(&home, "unresolved");
    let bound = free_lock(&root, RUN_B);
    write_run(
        &root,
        RUN_B,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_160,
    );
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "unresolved",
        &mut flags,
    );
    let root = make_root(&home, "unreadable-free");
    write_private(&root.join("locks").join(format!("{RUN_A}.lock")), b"");
    write_run(&root, RUN_A, SHA, "started", b"{", None, 1_700_000_170);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "unreadable-free",
        &mut flags,
    );
    let root = make_root(&home, "lock-missing");
    let lock_path = root.join("locks").join(format!("{RUN_A}.lock"));
    write_private(&lock_path, b"");
    let bound = lock_identity(&lock_path);
    fs::remove_file(&lock_path).unwrap();
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_180,
    );
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "lock-missing",
        &mut flags,
    );
    let root = make_root(&home, "lock-replaced");
    let lock_path = root.join("locks").join(format!("{RUN_A}.lock"));
    write_private(&lock_path, b"old");
    let old = lock_identity(&lock_path);
    fs::remove_file(&lock_path).unwrap();
    write_private(&lock_path, b"new");
    write_run(&root, RUN_A, SHA, "started", b"", Some(old), 1_700_000_190);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "lock-replaced",
        &mut flags,
    );
    let root = make_root(&home, "held-unbound");
    let held = hold(&root.join("locks").join(format!("{RUN_A}.lock")));
    write_run(&root, RUN_A, SHA, "started", b"{", None, 1_700_000_195);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "held-unbound",
        &mut flags,
    );
    drop(held);
    let root = make_root(&home, "note-held");
    let held = hold(&root.join("locks").join(format!("{RUN_C}.lock")));
    if let Some(template) = schema
        .get("note")
        .filter(|item| !matches!(item, Value::Null))
    {
        let phase = phase_of(&schema, "waiting").unwrap_or_else(|| "admitting".to_string());
        write_json(
            &root.join("notes").join(format!("{RUN_C}.json")),
            &specialize(template, RUN_C, SHA, &phase),
        );
    } else {
        write_private(&root.join("notes").join(format!("{RUN_C}.json")), b"{}");
    }
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "note-held",
        &mut flags,
    );
    drop(held);
    let root = make_root(&home, "note-free");
    write_private(&root.join("locks").join(format!("{RUN_C}.lock")), b"");
    write_private(&root.join("notes").join(format!("{RUN_C}.json")), b"{}");
    let free = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "note-free",
        &mut flags,
    );
    if let Some(Value::Array(items)) = free.get("rows") {
        assert!(items
            .iter()
            .all(|row| row.get("runId").and_then(Value::as_str) != Some(RUN_C)));
    }
    let root = make_root(&home, "budget");
    let mut budget_holds = Vec::new();
    let ids = [RUN_A, RUN_B, RUN_C, RUN_D, RUN_E, RUN_F];
    for (index, run_id) in ids.iter().enumerate() {
        let lock = if index == 0 {
            let (held, bound) = bound_held(&root, run_id);
            budget_holds.push(held);
            bound
        } else {
            Some(free_lock(&root, run_id))
        };
        write_run(
            &root,
            run_id,
            SHA,
            "started",
            b"",
            lock,
            1_700_000_200 + index as u64,
        );
    }
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "budget",
        &mut flags,
    );
    drop(budget_holds);
    let root = make_root(&home, "record-and-archive");
    let bound = free_lock(&root, RUN_A);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_210,
    );
    write_private(&root.join("archive").join(format!("{RUN_A}.json")), b"{}");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "record-and-archive",
        &mut flags,
    );
    let root = make_root(&home, "legacy-live");
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    let owner = hold(&root.join("owner.lock"));
    let replies = owner_replies(&root);
    ask(
        &mut oracle,
        &root,
        uid,
        false,
        false,
        replies,
        "legacy-live",
        &mut flags,
    );
    let lock = root.join("locks").join(format!("{RUN_A}.lock"));
    write_private(&lock, b"");
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(lock_identity(&lock)),
        10,
    );
    for pass in [0, 2] {
        let mut replies = owner_replies(&root);
        replies[pass] = ("TIMEOUTERROR".into(), String::new());
        let observation = ask(
            &mut oracle,
            &root,
            uid,
            false,
            false,
            replies,
            "lookup-timeout",
            &mut flags,
        );
        assert_eq!(rows(&observation).len(), 2);
        assert_eq!(
            observation
                .get("primary")
                .and_then(|row| row.get("state"))
                .and_then(Value::as_str),
            Some("unverified")
        );
        assert!(rows(&observation)
            .iter()
            .any(
                |row| row.get("layout").and_then(Value::as_str) == Some("legacy")
                    && row.get("state").and_then(Value::as_str) == Some("unverified")
                    && row.get("collision") == Some(&Value::Bool(true))
            ));
    }
    drop(owner);
    let root = make_root(&home, "legacy-dead");
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    write_private(&root.join("owner.lock"), b"");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "legacy-dead",
        &mut flags,
    );
    let root = make_root(&home, "legacy-invalid");
    write_private(&root.join("active.json"), b"{");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "legacy-invalid",
        &mut flags,
    );
    let root = make_root(&home, "merge-sha");
    let bound = free_lock(&root, RUN_A);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_220,
    );
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    write_private(&root.join("owner.lock"), b"");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "merge-sha",
        &mut flags,
    );
    let root = make_root(&home, "collision-sha");
    let bound = free_lock(&root, RUN_A);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_230,
    );
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA_B, "started", T0, Some(T0), None),
    );
    write_private(&root.join("owner.lock"), b"");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "collision-sha",
        &mut flags,
    );
    let root = make_root(&home, "collision-live");
    let bound = free_lock(&root, RUN_A);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_240,
    );
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    let owner = hold(&root.join("owner.lock"));
    let replies = owner_replies(&root);
    ask(
        &mut oracle,
        &root,
        uid,
        false,
        false,
        replies,
        "collision-live",
        &mut flags,
    );
    drop(owner);
    let root = make_root(&home, "truncated");
    for index in 0..65 {
        let run_id = format!("01234567-89ab-4cde-8fab-01234567{index:04x}");
        write_private(&root.join("active").join(format!("{run_id}.json")), b"{}");
    }
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "truncated",
        &mut flags,
    );
    let root = make_root(&home, "mixed");
    let bound = free_lock(&root, RUN_B);
    write_run(
        &root,
        RUN_B,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_250,
    );
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    write_private(&root.join("owner.lock"), b"");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "mixed",
        &mut flags,
    );
    let root = make_root(&home, "blocked");
    let (hold_a, bound) = bound_held(&root, RUN_A);
    write_run(&root, RUN_A, SHA, "started", b"", bound, 1_700_000_260);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "blocked",
        &mut flags,
    );
    drop(hold_a);
    let root = make_root(&home, "policy-multi");
    write_policy(&root, &schema, true);
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "policy-multi",
        &mut flags,
    );
    let root = make_root(&home, "policy-single");
    write_policy(&root, &schema, false);
    write_private(&root.join("owner.lock"), b"");
    ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "policy-single",
        &mut flags,
    );
    let root = make_root(&home, "lock-unknown");
    let lock_path = root.join("locks").join(format!("{RUN_A}.lock"));
    write_private(&lock_path, b"");
    let bound = lock_identity(&lock_path);
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o000)).unwrap();
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound),
        1_700_000_270,
    );
    let unknown = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "lock-unknown",
        &mut flags,
    );
    let probe = oracle.ask(&Value::object(vec![
        ("kind", Value::string("probe-lock")),
        ("path", Value::string(lock_path.to_str().unwrap())),
        ("boundIno", Value::integer(i128::from(bound.1))),
    ]));
    assert_eq!(
        dumps(&probe),
        dumps(&Value::object(vec![("probe", Value::string("unknown"))])),
        "lock-unknown probe {probe:?}"
    );
    assert!(
        rows(&unknown).iter().any(|row| {
            row.get("runId").and_then(Value::as_str) == Some(RUN_A)
                && row.get("state").and_then(Value::as_str) == Some("unverified")
        }),
        "lock-unknown unverified {unknown:?}"
    );
    let root = make_root(&home, "held-unread");
    let full_reads = schema_count(&schema, "fullReads");
    let attributed = schema_count(&schema, "attributed");
    let mut unread_holds = Vec::new();
    for index in 0..=(full_reads + attributed) {
        let run_id = format!("01234567-89ab-4cde-8fab-01234567{index:04x}");
        let (held, bound) = bound_held(&root, &run_id);
        unread_holds.push(held);
        write_run(
            &root,
            &run_id,
            SHA,
            "started",
            b"",
            bound,
            1_700_000_280 + index,
        );
    }
    let unbound = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "held-unread",
        &mut flags,
    );
    assert!(
        rows(&unbound).iter().any(|row| {
            row.get("lockHeld") == Some(&Value::Bool(true))
                && row.get("lockBound") == Some(&Value::Bool(false))
                && row.get("state").and_then(Value::as_str) == Some("unverified")
        }),
        "held-unread {unbound:?}"
    );
    drop(unread_holds);
    let root = make_root(&home, "legacy-verdict-invalid");
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), Some((1, 1))),
    );
    let invalid = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "legacy-verdict-invalid",
        &mut flags,
    );
    assert_eq!(
        text_of(invalid.get("layout").unwrap_or(&Value::Null)),
        "legacy",
        "legacy-verdict-invalid layout {invalid:?}"
    );
    assert!(
        rows(&invalid).iter().any(|row| {
            row.get("_verdict").and_then(Value::as_str) == Some("invalid")
                && row.get("state").and_then(Value::as_str) == Some("unreadable")
        }),
        "legacy-verdict-invalid {invalid:?}"
    );
    let root = make_root(&home, "legacy-changing");
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    let owner = hold(&root.join("owner.lock"));
    let replies = calibrated_replies(&mut oracle, &root, "legacy-changing");
    let changing = ask_flip(
        &mut oracle,
        &root,
        uid,
        replies,
        "legacy-changing",
        &mut flags,
    );
    assert!(
        rows(&changing)
            .iter()
            .any(|row| row.get("state").and_then(Value::as_str) == Some("changing")),
        "legacy-changing {changing:?}"
    );
    drop(owner);
    let root = make_root(&home, "legacy-archived");
    write_json(
        &root.join("active.json"),
        &record(RUN_A, SHA, "started", T0, Some(T0), None),
    );
    write_private(&root.join("owner.lock"), b"");
    write_private(&root.join("archive").join(format!("{RUN_A}.json")), b"{}");
    let archived = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "legacy-archived",
        &mut flags,
    );
    assert_eq!(
        text_of(archived.get("layout").unwrap_or(&Value::Null)),
        "legacy",
        "legacy-archived layout {archived:?}"
    );
    assert!(
        rows(&archived)
            .iter()
            .any(|row| row.get("state").and_then(Value::as_str) == Some("archived-uncleared")),
        "legacy-archived {archived:?}"
    );
    let root = make_root(&home, "cache-prune");
    let bound_a = free_lock(&root, RUN_A);
    let bound_b = free_lock(&root, RUN_B);
    write_run(
        &root,
        RUN_A,
        SHA,
        "started",
        b"",
        Some(bound_a),
        1_700_000_290,
    );
    write_run(
        &root,
        RUN_B,
        SHA,
        "started",
        b"",
        Some(bound_b),
        1_700_000_291,
    );
    let gone = root.join("active").join(format!("{RUN_B}.json"));
    let active = root.join("active.json");
    let mut cache = RouterRecordCache::default();
    let last = LastRouterObservation::new();
    let mut sleeper = |_seconds: f64| {};
    let mut runner = scripted(vec![]);
    let mut context = ObservationContext {
        runner: &mut runner,
        root: &root,
        router_script: SCRIPT,
        uid,
        active_path: &active,
        reader_blocked: true,
        monitor_holds: false,
        cache: &mut cache,
        sleeper: &mut sleeper,
        last: &last,
    };
    let _first = observe_router(&mut context, NOW);
    fs::remove_file(&gone).unwrap();
    let mut runner = scripted(vec![]);
    let mut context = ObservationContext {
        runner: &mut runner,
        root: &root,
        router_script: SCRIPT,
        uid,
        active_path: &active,
        reader_blocked: true,
        monitor_holds: false,
        cache: &mut cache,
        sleeper: &mut sleeper,
        last: &last,
    };
    let second = observe_router(&mut context, NOW);
    let read_n = fully_read(&second);
    assert_eq!(cache.len(), read_n, "cache-prune rust {}", cache.len());
    assert!(!cache.is_empty(), "cache-prune empty");
    write_run(
        &root,
        RUN_B,
        SHA,
        "started",
        b"",
        Some(bound_b),
        1_700_000_291,
    );
    let python = oracle.ask(&Value::object(vec![
        ("kind", Value::string("cache-twice")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(true)),
        ("monitor", Value::Bool(false)),
        ("active", Value::string(active.to_str().unwrap())),
        ("now", Value::Float(NOW)),
        ("replies", reply_value(&[])),
        (
            "delete",
            Value::Array(vec![Value::string(gone.to_str().unwrap())]),
        ),
    ]));
    assert_eq!(
        dumps(python.get("cacheLen").expect("cacheLen")),
        dumps(&Value::integer(i128::try_from(cache.len()).unwrap())),
        "cache-prune python {python:?} rust {}",
        cache.len()
    );
    assert_eq!(
        python.get("first").map(|obs| rows(obs).len()),
        Some(2),
        "cache-prune first {python:?}"
    );
    assert_eq!(
        python.get("second").map(|obs| rows(obs).len()),
        Some(1),
        "cache-prune second {python:?}"
    );
    if let Some(first_obs) = python.get("first") {
        note_flags(first_obs, &mut flags);
    }
    if let Some(second_obs) = python.get("second") {
        note_flags(second_obs, &mut flags);
        let (left, right) = align(second_obs, &second);
        assert_eq!(dumps(&left), dumps(&right), "cache-prune parity");
    }
    let root = make_root(&home, "shared-holders");
    let mut holder_locks = Vec::new();
    for index in 0..9 {
        let run_id = format!("01234567-89ab-4cde-8fab-0123456789{index:02x}");
        holder_locks.push(hold(&root.join("locks").join(format!("{run_id}.lock"))));
        write_private(&root.join("notes").join(format!("{run_id}.json")), b"{}");
    }
    let shared = ask(
        &mut oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        "shared-holders",
        &mut flags,
    );
    let holders = shared
        .get("admission")
        .and_then(|item| item.get("sharedHolders"))
        .and_then(|item| match item {
            Value::Array(entries) => Some(entries.len()),
            _ => None,
        });
    let live = rows(&shared)
        .iter()
        .filter(|row| row.get("lockHeld") == Some(&Value::Bool(true)))
        .count();
    assert_eq!(holders, Some(8), "shared-holders {shared:?}");
    assert_eq!(live, 9, "shared-holders live {shared:?}");
    drop(holder_locks);
    assert!(flags.absent, "absent; states={:?}", flags.states);
    assert!(flags.per_run, "per-run; states={:?}", flags.states);
    assert!(flags.legacy, "legacy; states={:?}", flags.states);
    assert!(flags.mixed, "mixed; states={:?}", flags.states);
    assert!(flags.running, "running; states={:?}", flags.states);
    assert!(
        flags.waiting || flags.admitting,
        "waiting|admitting; states={:?}",
        flags.states
    );
    assert!(flags.unverified, "unverified; states={:?}", flags.states);
    assert!(flags.unreadable, "unreadable; states={:?}", flags.states);
    assert!(flags.unresolved, "unresolved; states={:?}", flags.states);
    assert!(flags.archived, "archived; states={:?}", flags.states);
    assert!(flags.collisions, "collisions; states={:?}", flags.states);
    assert!(flags.truncated, "truncated; states={:?}", flags.states);
    assert!(flags.error, "error; states={:?}", flags.states);
    assert!(flags.primary, "primary; states={:?}", flags.states);
    assert!(flags.read_false, "read_false; states={:?}", flags.states);
    let (mut rng, count) = corpus(64);
    for index in 0..count {
        fuzz_one(&mut oracle, &home, uid, &mut rng, index, &mut flags);
    }
}

// telemetry.py: def observe_router(now: float) -> dict[str, Any]
fn fuzz_one(
    oracle: &mut Oracle,
    home: &Path,
    uid: u32,
    rng: &mut XorShift64Star,
    index: usize,
    flags: &mut Flags,
) {
    let root = make_root(home, &format!("fuzz-{index}"));
    let mut holds = Vec::new();
    let runs = rng.below(7);
    for slot in 0..runs {
        let run_id = format!("01234567-89ab-4cde-8fab-{index:04x}{slot:08x}");
        let sha = if rng.below(2) == 0 { SHA } else { SHA_B };
        let stage = if rng.below(5) == 0 {
            "incomplete"
        } else {
            "started"
        };
        let mode = rng.below(6);
        let lock = if mode == 0 {
            let (held, bound) = bound_held(&root, &run_id);
            holds.push(held);
            bound
        } else if mode == 1 {
            let path = root.join("locks").join(format!("{run_id}.lock"));
            write_private(&path, b"old");
            let old = lock_identity(&path);
            fs::remove_file(&path).unwrap();
            write_private(&path, b"new");
            Some(old)
        } else if mode == 2 {
            None
        } else {
            Some(free_lock(&root, &run_id))
        };
        if rng.below(8) == 0 {
            write_run(
                &root,
                &run_id,
                sha,
                stage,
                b"{",
                lock,
                1_700_000_300 + slot as u64,
            );
        } else if rng.below(7) == 0 {
            write_run(
                &root,
                &run_id,
                sha,
                stage,
                b"{\"schemaVersion\":1}",
                lock,
                1_700_000_300 + slot as u64,
            );
        } else {
            write_run(
                &root,
                &run_id,
                sha,
                stage,
                b"",
                lock,
                1_700_000_300 + slot as u64,
            );
        }
        if rng.below(3) == 0 {
            write_private(&root.join("archive").join(format!("{run_id}.json")), b"{}");
        }
        if rng.below(3) == 0 {
            write_private(&root.join("notes").join(format!("{run_id}.json")), b"{}");
        }
    }
    if rng.below(5) == 0 {
        fs::set_permissions(root.join("active"), fs::Permissions::from_mode(0o755)).unwrap();
    } else if rng.below(5) == 0 {
        fs::set_permissions(root.join("locks"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    if rng.below(4) == 0 {
        write_private(&root.join("active.json"), b"{");
    }
    ask(
        oracle,
        &root,
        uid,
        true,
        false,
        vec![],
        &format!("fuzz-{index}"),
        flags,
    );
    drop(holds);
}
