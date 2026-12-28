pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, CommandSpec};
use agiw_orchestrator_mcp::telemetry_records::TelemetryError;
use agiw_orchestrator_mcp::telemetry_router_owners::{
    legacy_liveness, router_owner_process, run_owners,
};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use suite_oracle::{corpus, Oracle, XorShift64Star};

const SCRIPT: &str = "/fixture/pipeline_router.py";
const T0: f64 = 1_705_276_800.0;
const RUN_UUID: &str = "01234567-89ab-4cde-8fab-0123456789ab";
const RUN_HEX: &str = "abcdefabcdefabcdefabcdefabcdefab";
const RUN_TOKEN: &str = "run-a";
const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct LockHold(Child);

impl Drop for LockHold {
    // telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn write_private(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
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

// telemetry.py: def _real_root(root: Path) -> Path
fn prepare(home: &Path, name: &str) -> PathBuf {
    let path = home.join(name);
    fs::create_dir_all(path.join("locks")).unwrap();
    let root = path.canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(root.join("locks"), fs::Permissions::from_mode(0o700)).unwrap();
    write_private(&root.join("owner.lock"), b"");
    root
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn stamp_at(extra: u32) -> String {
    let minute = extra / 60;
    let second = extra % 60;
    format!("Mon Jan 15 00:{minute:02}:{second:02} 2024")
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn epoch(extra: u32) -> f64 {
    T0 + f64::from(extra)
}

// telemetry.py: def _router_work_argv(args: list[str]) -> bool
fn command(interpreter: &str, mode: &str) -> String {
    format!("{interpreter} -I -B {SCRIPT} {mode}")
}

// telemetry.py: def _process_table(pids: list[int]) -> dict[int, tuple[float, list[str]]]
fn ps_line(pid: u64, extra: u32, cmd: &str) -> String {
    format!(" {pid} {} {cmd}\n", stamp_at(extra))
}

// telemetry.py: def _parse_lsof(listing: str) -> list[tuple[int, str, str]]
fn lsof_owner(root: &Path, rows: &[(u64, &str, bool)]) -> String {
    let owner = root.join("owner.lock").to_str().unwrap().to_string();
    let mut text = String::new();
    for (pid, access, locks) in rows {
        text.push_str(&format!("p{pid}\nf1\na{access}\nn{owner}\n"));
        if *locks {
            let name = root.join("locks").join(format!("{pid}.lock"));
            text.push_str(&format!("p{pid}\nf2\tau\nn{}\n", name.to_str().unwrap()));
        }
    }
    text
}

// telemetry.py: def _parse_lsof(listing: str) -> list[tuple[int, str, str]]
fn lsof_runs(root: &Path, rows: &[(u64, &str)]) -> String {
    let mut text = String::new();
    for (pid, run_id) in rows {
        let name = root.join("locks").join(format!("{run_id}.lock"));
        text.push_str(&format!("p{pid}\nf1\tau\nn{}\n", name.to_str().unwrap()));
    }
    text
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
        let (outcome, output) = &replies[index];
        index += 1;
        fake_outcome(outcome, output)
    }
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn same(python: &Value, rust: &Value, name: &str) {
    assert_eq!(
        json::dumps(python, json::DUMPS_COMPACT),
        json::dumps(rust, json::DUMPS_COMPACT),
        "{name}"
    );
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn owner_value(owner: Option<(agiw_orchestrator_mcp::py_int::PyInt, f64)>) -> Value {
    match owner {
        None => Value::Null,
        Some((pid, start)) => Value::Array(vec![
            Value::Integer(pid.lexeme().to_string()),
            Value::Float(start),
        ]),
    }
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn num_or_null(value: Option<f64>) -> Value {
    value.map_or(Value::Null, Value::Float)
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn ask_owner(
    oracle: &mut Oracle,
    root: &Path,
    blocked: bool,
    started: Option<f64>,
    replies: Vec<(String, String)>,
    name: &str,
) -> Value {
    let case = Value::object(vec![
        ("kind", Value::string("router_owner_process")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(blocked)),
        ("monitor", Value::Bool(false)),
        (
            "active",
            Value::string(root.join("active.json").to_str().unwrap()),
        ),
        ("started", num_or_null(started)),
        ("replies", reply_value(&replies)),
    ]);
    let python = oracle.ask(&case);
    let mut runner = scripted(replies);
    let rust = router_owner_process(&mut runner, root, SCRIPT, blocked, started)
        .map_or_else(|_| Value::string("unverified"), owner_value);
    same(&python, &rust, name);
    python
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn maybe_int(value: Option<i64>) -> Value {
    value.map_or(Value::Null, |number| Value::integer(i128::from(number)))
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn run_row(
    run_id: &str,
    live: bool,
    layout: &str,
    started: Option<f64>,
    since: Option<f64>,
    note_pid: Option<i64>,
    pid: Value,
) -> Value {
    let note = match since {
        None => Value::Null,
        Some(number) => Value::object(vec![("sinceUnix", Value::Float(number))]),
    };
    Value::object(vec![
        ("live", Value::Bool(live)),
        ("layout", Value::string(layout)),
        ("runId", Value::string(run_id)),
        ("startedUnix", num_or_null(started)),
        ("note", note),
        ("_notePid", maybe_int(note_pid)),
        ("pid", pid),
    ])
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn ask_runs(
    oracle: &mut Oracle,
    root: &Path,
    blocked: bool,
    rows: Vec<Value>,
    replies: Vec<(String, String)>,
    name: &str,
) -> Value {
    let case = Value::object(vec![
        ("kind", Value::string("run_owners")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(blocked)),
        ("monitor", Value::Bool(false)),
        (
            "active",
            Value::string(root.join("active.json").to_str().unwrap()),
        ),
        ("rows", Value::Array(rows.clone())),
        ("replies", reply_value(&replies)),
    ]);
    let python = oracle.ask(&case);
    let mut rows = rows;
    let mut runner = scripted(replies);
    run_owners(&mut runner, root, SCRIPT, blocked, &mut rows);
    same(&python, &Value::Array(rows), name);
    python
}

// telemetry.py: def _valid_active_route(active: dict[str, Any], *, per_run: bool = False) -> tuple[str, float, float] | None
fn record(run_id: &str, stage: &str, started: f64, recorded: Option<f64>) -> Value {
    let mut pairs = vec![
        ("schemaVersion", Value::integer(1)),
        ("runId", Value::string(run_id)),
        ("inputSha256", Value::string(SHA)),
        ("stage", Value::string(stage)),
        ("startedUnix", Value::Float(started)),
    ];
    if let Some(recorded) = recorded {
        pairs.push(("sequence", Value::integer(1)));
        pairs.push((
            "checkpoint",
            Value::object(vec![
                ("schemaVersion", Value::integer(1)),
                ("runId", Value::string(run_id)),
                ("inputSha256", Value::string(SHA)),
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

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn install(state: &str, in_progress: bool) -> Value {
    Value::object(vec![
        ("state", Value::string(state)),
        ("inProgress", Value::Bool(in_progress)),
    ])
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn legacy_row(active: Value) -> Value {
    Value::object(vec![
        ("_record", active),
        ("pid", Value::Null),
        ("stalled", Value::Bool(false)),
    ])
}

#[allow(clippy::too_many_arguments)]
// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn ask_legacy(
    oracle: &mut Oracle,
    root: &Path,
    uid: u32,
    row: Value,
    install: &Value,
    now: f64,
    blocked: bool,
    monitor: bool,
    replies: Vec<(String, String)>,
    name: &str,
) -> Value {
    let active = root.join("active.json");
    let case = Value::object(vec![
        ("kind", Value::string("legacy_liveness")),
        ("root", Value::string(root.to_str().unwrap())),
        ("script", Value::string(SCRIPT)),
        ("blocked", Value::Bool(blocked)),
        ("monitor", Value::Bool(monitor)),
        ("active", Value::string(active.to_str().unwrap())),
        ("row", row.clone()),
        ("install", install.clone()),
        ("now", Value::Float(now)),
        ("replies", reply_value(&replies)),
    ]);
    let python = oracle.ask(&case);
    let mut row = row;
    let mut runner = scripted(replies);
    let (verdict, evidence) = legacy_liveness(
        &mut runner,
        &mut row,
        root,
        SCRIPT,
        uid,
        &active,
        blocked,
        monitor,
        install,
        now,
    );
    let rust = Value::Array(vec![Value::string(verdict), Value::string(evidence), row]);
    same(&python, &rust, name);
    python
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn ok_pair(output: String) -> (String, String) {
    ("ok".to_string(), output)
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn err_reply(outcome: &str) -> (String, String) {
    (outcome.to_string(), String::new())
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn owner_scripts(lsof: &str, ps: Option<&str>, fail: Option<&str>) -> Vec<(String, String)> {
    let mut replies = vec![if let Some(outcome) = fail {
        err_reply(outcome)
    } else {
        ok_pair(lsof.to_string())
    }];
    if fail.is_none() {
        if let Some(ps) = ps {
            replies.push(ok_pair(ps.to_string()));
        }
    }
    replies
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn hit_owner(answer: &Value) -> bool {
    matches!(answer, Value::Array(items) if items.len() == 2)
}

#[test]
// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn router_owner_process_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_owners.pyfragment"));
    let home = oracle.home.clone();
    let mut saw = false;
    let work = command("/usr/bin/python3", "work");
    let root = prepare(&home, "blocked");
    let answer = ask_owner(&mut oracle, &root, true, None, vec![], "blocked");
    saw |= hit_owner(&answer);
    let root = prepare(&home, "lsof-timeout");
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts("", None, Some("TIMEOUTERROR")),
        "lsof-timeout",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "lsof-value");
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts("", None, Some("VALUEERROR")),
        "lsof-value",
    );
    let root = prepare(&home, "lsof-os");
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts("", None, Some("OSERROR")),
        "lsof-os",
    );
    let root = prepare(&home, "no-candidate");
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts("", None, None),
        "no-candidate",
    );
    let root = prepare(&home, "access");
    let listing = lsof_owner(&root, &[(41, "w", false)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, None, None),
        "access",
    );
    let root = prepare(&home, "locks-open");
    let listing = lsof_owner(&root, &[(41, "u", true)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, None, None),
        "locks-open",
    );
    let root = prepare(&home, "valid");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let ps = ps_line(41, 0, &work);
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        Some(epoch(10)),
        owner_scripts(&listing, Some(&ps), None),
        "valid",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "started-none");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, Some(&ps_line(41, 0, &work)), None),
        "started-none",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "after");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        Some(epoch(0)),
        owner_scripts(&listing, Some(&ps_line(41, 30, &work)), None),
        "after",
    );
    let root = prepare(&home, "too-early");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        Some(epoch(661)),
        owner_scripts(&listing, Some(&ps_line(41, 0, &work)), None),
        "too-early",
    );
    let root = prepare(&home, "edge-660");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        Some(epoch(660)),
        owner_scripts(&listing, Some(&ps_line(41, 0, &work)), None),
        "edge-660",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "seventeen");
    let rows: Vec<_> = (1..=17).map(|pid| (pid, "u", false)).collect();
    let listing = lsof_owner(&root, &rows);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, None, None),
        "seventeen",
    );
    let root = prepare(&home, "sixteen");
    let rows: Vec<_> = (1..=16).map(|pid| (pid, "u", false)).collect();
    let listing = lsof_owner(&root, &rows);
    let mut ps = ps_line(1, 0, &work);
    for pid in 2..=16 {
        ps.push_str(&ps_line(pid, 0, "/bin/true"));
    }
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, Some(&ps), None),
        "sixteen",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "two");
    let listing = lsof_owner(&root, &[(41, "u", false), (42, "u", false)]);
    let ps = format!("{}{}", ps_line(41, 0, &work), ps_line(42, 0, &work));
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, Some(&ps), None),
        "two",
    );
    let root = prepare(&home, "ps-fail");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let mut replies = owner_scripts(&listing, None, None);
    replies.push(err_reply("TIMEOUTERROR"));
    let _ = ask_owner(&mut oracle, &root, false, None, replies, "ps-fail");
    let root = prepare(&home, "ps-missing");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, Some(&ps_line(99, 0, &work)), None),
        "ps-missing",
    );
    let root = prepare(&home, "bad-argv");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let _ = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(&listing, Some(&ps_line(41, 0, "/bin/echo no")), None),
        "bad-argv",
    );
    let root = prepare(&home, "feedback");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(
            &listing,
            Some(&ps_line(41, 0, &command("/usr/bin/python3.13", "feedback"))),
            None,
        ),
        "feedback",
    );
    saw |= hit_owner(&answer);
    let root = prepare(&home, "framework");
    let listing = lsof_owner(&root, &[(41, "u", false)]);
    let framework =
        "/Library/Frameworks/Python.framework/Versions/3.13/Python.app/Contents/MacOS/Python";
    let answer = ask_owner(
        &mut oracle,
        &root,
        false,
        None,
        owner_scripts(
            &listing,
            Some(&ps_line(41, 0, &command(framework, "work"))),
            None,
        ),
        "framework",
    );
    saw |= hit_owner(&answer);
    let (mut rng, count) = corpus(64);
    for index in 0..count {
        fuzz_owner(&mut oracle, &home, &mut rng, index);
    }
    assert!(saw, "router_owner_process never named a process");
}

// telemetry.py: def _router_owner_process(started: float | None = None) -> tuple[int, float] | None
fn fuzz_owner(oracle: &mut Oracle, home: &Path, rng: &mut XorShift64Star, index: usize) {
    let root = prepare(home, &format!("fuzz-owner-{index}"));
    let blocked = rng.below(5) == 0;
    let count = rng.below(18);
    let access = if rng.below(4) == 0 { "r" } else { "u" };
    let extra = u32::try_from(rng.below(3000)).unwrap();
    let started = if rng.below(4) == 0 {
        None
    } else {
        Some(epoch(u32::try_from(rng.below(3000)).unwrap()))
    };
    let mode = ["work", "feedback", "other"][rng.below(3)];
    let interp = ["/usr/bin/python3", "/bin/sh"][rng.below(2)];
    let mut listing = String::new();
    let mut ps = String::new();
    let owner = root.join("owner.lock").to_str().unwrap().to_string();
    for pid in 1..=count {
        listing.push_str(&format!("p{pid}\nf1\na{access}\nn{owner}\n"));
        ps.push_str(&ps_line(
            u64::try_from(pid).unwrap(),
            extra,
            &command(interp, mode),
        ));
    }
    let mut replies = Vec::new();
    if !blocked {
        replies.push(ok_pair(listing));
        if access == "u" && (1..=16).contains(&count) {
            replies.push(ok_pair(ps));
        }
    }
    let _ = ask_owner(oracle, &root, blocked, started, replies, "fuzz-owner");
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn pid_set(answer: &Value) -> bool {
    let Value::Array(rows) = answer else {
        return false;
    };
    rows.iter()
        .any(|row| matches!(row.get("pid"), Some(Value::Integer(_))))
}

#[test]
// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn run_owners_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_owners.pyfragment"));
    let home = oracle.home.clone();
    let sentinel = Value::integer(7);
    let mut saw = false;
    let root = prepare(&home, "no-live");
    let rows = vec![run_row(
        "run-a",
        false,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let answer = ask_runs(&mut oracle, &root, false, rows, vec![], "no-live");
    saw |= pid_set(&answer);
    let root = prepare(&home, "blocked");
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(&mut oracle, &root, true, rows, vec![], "blocked");
    let root = prepare(&home, "empty-id");
    let rows = vec![run_row(
        "",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(&mut oracle, &root, false, rows, vec![], "empty-id");
    let root = prepare(&home, "legacy-skip");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![
        run_row(
            "run-a",
            true,
            "legacy",
            Some(epoch(0)),
            None,
            None,
            sentinel.clone(),
        ),
        run_row(
            "run-a",
            true,
            "per-run",
            Some(epoch(0)),
            None,
            None,
            sentinel.clone(),
        ),
    ];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "legacy-skip",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "nine");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let mut rows = vec![run_row(
        "run-a",
        true,
        "legacy",
        Some(epoch(0)),
        None,
        None,
        Value::integer(5),
    )];
    for _ in 0..8 {
        rows.push(run_row(
            "run-a",
            true,
            "per-run",
            Some(epoch(0)),
            None,
            None,
            Value::Null,
        ));
    }
    rows.push(run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        Value::integer(99),
    ));
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "nine",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "openers-empty");
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(String::new())],
        "openers-empty",
    );
    let root = prepare(&home, "openers-fail");
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![err_reply("FILENOTFOUNDERROR")],
        "openers-fail",
    );
    let root = prepare(&home, "unrelated");
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair("p9\nf1\tau\nn/tmp/other\n".to_string())],
        "unrelated",
    );
    let root = prepare(&home, "ps-fail");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), err_reply("PERMISSIONERROR")],
        "ps-fail",
    );
    let root = prepare(&home, "note-match");
    let listing = lsof_runs(&root, &[(41, "run-a"), (42, "run-a")]);
    let ps = format!(
        "{}{}",
        ps_line(41, 0, &command("/usr/bin/python3", "work")),
        ps_line(42, 0, &command("/usr/bin/python3", "work"))
    );
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        Some(epoch(0)),
        Some(41),
        sentinel.clone(),
    )];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "note-match",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "note-miss");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        Some(99),
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "note-miss",
    );
    let root = prepare(&home, "from-started");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        Some(epoch(2000)),
        None,
        sentinel.clone(),
    )];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "from-started",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "from-note");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "feedback"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        None,
        Some(epoch(0)),
        None,
        sentinel.clone(),
    )];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "from-note",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "no-reference");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 120, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        None,
        None,
        None,
        sentinel.clone(),
    )];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "no-reference",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "edge-661");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(660)),
        None,
        None,
        sentinel.clone(),
    )];
    let answer = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "edge-661",
    );
    saw |= pid_set(&answer);
    let root = prepare(&home, "outside-661");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(661)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "outside-661",
    );
    let root = prepare(&home, "outside-low");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 2, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel.clone(),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "outside-low",
    );
    let root = prepare(&home, "two-match");
    let listing = lsof_runs(&root, &[(41, "run-a"), (42, "run-a")]);
    let ps = format!(
        "{}{}",
        ps_line(41, 0, &command("/usr/bin/python3", "work")),
        ps_line(42, 0, &command("/usr/bin/python3", "work"))
    );
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        None,
        None,
        None,
        Value::integer(7),
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "two-match",
    );
    let root = prepare(&home, "blocked-twin");
    let listing = lsof_runs(&root, &[(41, "run-a")]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let rows = vec![run_row(
        "run-a",
        true,
        "per-run",
        Some(epoch(0)),
        None,
        None,
        sentinel,
    )];
    let _ = ask_runs(
        &mut oracle,
        &root,
        true,
        rows.clone(),
        vec![],
        "blocked-twin-on",
    );
    let open = ask_runs(
        &mut oracle,
        &root,
        false,
        rows,
        vec![ok_pair(listing), ok_pair(ps)],
        "blocked-twin-off",
    );
    saw |= pid_set(&open);
    assert!(pid_set(&open), "blocked-off twin did not set a pid");
    let (mut rng, count) = corpus(64);
    for index in 0..count {
        fuzz_runs(&mut oracle, &home, &mut rng, index);
    }
    assert!(saw, "run_owners never set a pid");
}

// telemetry.py: def _run_owners(root: Path, rows: list[dict[str, Any]]) -> None
fn fuzz_runs(oracle: &mut Oracle, home: &Path, rng: &mut XorShift64Star, index: usize) {
    let root = prepare(home, &format!("fuzz-runs-{index}"));
    let n = rng.below(4) + 1;
    let mut rows = Vec::new();
    let mut pairs = Vec::new();
    let mut ps = String::new();
    let mut any_live = false;
    let mode = ["work", "feedback", "other"][rng.below(3)];
    for slot in 0..n {
        let live = rng.below(3) != 0;
        let legacy = rng.below(4) == 0;
        let run_id = format!("r{slot}");
        let extra = u32::try_from(rng.below(1000)).unwrap();
        let pid = 100 + u64::try_from(slot).unwrap();
        if live && !legacy {
            any_live = true;
        }
        let started = if rng.below(3) == 0 {
            None
        } else {
            Some(epoch(extra))
        };
        rows.push(run_row(
            &run_id,
            live,
            if legacy { "legacy" } else { "per-run" },
            started,
            None,
            None,
            Value::integer(7),
        ));
        pairs.push((pid, run_id));
        ps.push_str(&ps_line(pid, extra, &command("/usr/bin/python3", mode)));
    }
    let blocked = rng.below(5) == 0;
    let mut replies = Vec::new();
    if any_live && !blocked {
        let named: Vec<_> = pairs
            .iter()
            .map(|(pid, run_id)| (*pid, run_id.as_str()))
            .collect();
        replies.push(ok_pair(lsof_runs(&root, &named)));
        replies.push(ok_pair(ps));
    }
    let _ = ask_runs(oracle, &root, blocked, rows, replies, "fuzz-runs");
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn verdict_is(answer: &Value, name: &str) -> bool {
    matches!(answer, Value::Array(items) if items.first().and_then(Value::as_str) == Some(name))
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn owner_replies(root: &Path, times: usize) -> Vec<(String, String)> {
    let listing = lsof_owner(root, &[(41, "u", false)]);
    let ps = ps_line(41, 0, &command("/usr/bin/python3", "work"));
    let mut replies = Vec::new();
    for _ in 0..times {
        replies.push(ok_pair(listing.clone()));
        replies.push(ok_pair(ps.clone()));
    }
    replies
}

// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn note(flags: &mut (bool, bool), answer: &Value) {
    flags.0 |= verdict_is(answer, "processing");
    flags.1 |= verdict_is(answer, "unknown");
}

#[test]
// telemetry.py: def _legacy_liveness(row, root, install, now)
fn reread_route_equality() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_owners.pyfragment"));
    let root = prepare(&oracle.home, "reread");
    let uid = fs::metadata(&root).unwrap().uid();
    let _owner = hold(&root.join("owner.lock"));
    let route = |value| {
        let mut active = record(RUN_UUID, "started", T0, Some(T0));
        let mut checkpoint = active.get("checkpoint").unwrap().clone();
        checkpoint.set(
            "evidence",
            Value::object(vec![("items", Value::Array(vec![value]))]),
        );
        active.set("checkpoint", checkpoint);
        active
    };
    let nested = |value| (0..512).fold(value, |item, _| Value::Array(vec![item]));
    for (name, original, value, format, expected) in [
        (
            "order",
            Value::integer(1),
            Value::integer(1),
            json::DUMPS_COMPACT_SORTED,
            "processing",
        ),
        (
            "boolean",
            Value::integer(1),
            Value::Bool(true),
            json::DUMPS_COMPACT,
            "processing",
        ),
        (
            "float",
            nested(Value::integer(1)),
            nested(Value::Float(1.)),
            json::DUMPS_COMPACT,
            "processing",
        ),
        (
            "rounded",
            Value::integer(9_007_199_254_740_993),
            Value::Float(9_007_199_254_740_992.0),
            json::DUMPS_COMPACT,
            "unknown",
        ),
        (
            "different",
            Value::integer(1),
            Value::integer(2),
            json::DUMPS_COMPACT,
            "unknown",
        ),
        (
            "array order",
            Value::Array(vec![Value::integer(1), Value::integer(2)]),
            Value::Array(vec![Value::integer(2), Value::integer(1)]),
            json::DUMPS_COMPACT,
            "unknown",
        ),
    ] {
        write_private(
            &root.join("active.json"),
            json::dumps(&route(value), format).as_bytes(),
        );
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            legacy_row(route(original)),
            &install("installed", false),
            T0,
            false,
            false,
            owner_replies(&root, 2),
            name,
        );
        assert!(verdict_is(&answer, expected));
    }
}

#[test]
// telemetry.py: def _legacy_liveness(row: dict[str, Any], root: Path, install: dict[str, Any], now: float) -> tuple[str, str]
fn legacy_liveness_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_owners.pyfragment"));
    let home = oracle.home.clone();
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let mut flags = (false, false);
    let ready = install("installed", false);
    let root = prepare(&home, "invalid-type");
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        legacy_row(Value::string("nope")),
        &ready,
        epoch(0),
        false,
        false,
        vec![],
        "invalid-type",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "invalid-object");
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        legacy_row(Value::object(vec![])),
        &ready,
        epoch(0),
        false,
        false,
        vec![],
        "invalid-object",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "bad-timing");
    let row = legacy_row(record(RUN_UUID, "started", -1.0, None));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0),
        false,
        false,
        vec![],
        "bad-timing",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "bad-recorded");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), Some(epoch(0) + 5.0)));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0),
        false,
        false,
        vec![],
        "bad-recorded",
    );
    note(&mut flags, &answer);
    let now = epoch(0);
    for (name, recorded) in [
        ("timing-now-plus-1", now + 1.0),
        ("timing-now-plus-1-5", now + 1.5),
        ("timing-now-plus-2", now + 2.0),
    ] {
        let root = prepare(&home, name);
        let row = legacy_row(record(RUN_UUID, "started", now, Some(recorded)));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &install("missing", false),
            now,
            false,
            false,
            vec![],
            name,
        );
        note(&mut flags, &answer);
    }
    for (name, quiet) in [("q300", 300.0), ("q3005", 300.5), ("q1234", 1234.5)] {
        let root = prepare(&home, name);
        let now = epoch(0) + quiet;
        let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &install("missing", false),
            now,
            false,
            false,
            vec![],
            name,
        );
        note(&mut flags, &answer);
    }
    let root = prepare(&home, "incomplete-fresh");
    let row = legacy_row(record(RUN_UUID, "incomplete", epoch(0), Some(epoch(0))));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0),
        false,
        false,
        vec![],
        "incomplete-fresh",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "incomplete-stale");
    let row = legacy_row(record(RUN_UUID, "incomplete", epoch(0), Some(epoch(0))));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0) + 300.5,
        false,
        false,
        vec![],
        "incomplete-stale",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "in-progress");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &install("installed", true),
        epoch(0),
        false,
        false,
        vec![],
        "in-progress",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "monitor");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0),
        false,
        true,
        vec![],
        "monitor",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "lock-free");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    let answer = ask_legacy(
        &mut oracle,
        &root,
        uid,
        row,
        &ready,
        epoch(0) + 300.5,
        false,
        false,
        vec![],
        "lock-free",
    );
    note(&mut flags, &answer);
    let root = prepare(&home, "run-lock");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    {
        let _owner = hold(&root.join("owner.lock"));
        let _run = hold(&root.join("locks").join("x.lock"));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &ready,
            epoch(0),
            false,
            false,
            vec![],
            "run-lock",
        );
        note(&mut flags, &answer);
    }
    let root = prepare(&home, "unverified-blocked");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    {
        let _owner = hold(&root.join("owner.lock"));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &ready,
            epoch(0) + 1234.5,
            true,
            false,
            vec![],
            "unverified-blocked",
        );
        note(&mut flags, &answer);
    }
    let root = prepare(&home, "unverified-lsof");
    let row = legacy_row(record(RUN_UUID, "started", epoch(0), None));
    {
        let _owner = hold(&root.join("owner.lock"));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &ready,
            epoch(0),
            false,
            false,
            vec![err_reply("TIMEOUTERROR")],
            "unverified-lsof",
        );
        note(&mut flags, &answer);
    }
    for run_id in [RUN_UUID, RUN_HEX, RUN_TOKEN] {
        let root = prepare(&home, &format!("differ-{run_id}"));
        let active = record(run_id, "started", epoch(0), None);
        write_private(&root.join("active.json"), b"{\"other\":1}");
        let row = legacy_row(active);
        {
            let _owner = hold(&root.join("owner.lock"));
            let answer = ask_legacy(
                &mut oracle,
                &root,
                uid,
                row,
                &ready,
                epoch(0),
                false,
                false,
                owner_replies(&root, 1),
                "differ",
            );
            note(&mut flags, &answer);
        }
        let root = prepare(&home, &format!("fresh-{run_id}"));
        let active = record(run_id, "started", epoch(0), None);
        write_private(
            &root.join("active.json"),
            json::dumps(&active, json::DUMPS_COMPACT).as_bytes(),
        );
        let row = legacy_row(active);
        {
            let _owner = hold(&root.join("owner.lock"));
            let answer = ask_legacy(
                &mut oracle,
                &root,
                uid,
                row,
                &ready,
                epoch(10),
                false,
                false,
                owner_replies(&root, 2),
                "fresh",
            );
            note(&mut flags, &answer);
        }
        let root = prepare(&home, &format!("stalled-{run_id}"));
        let active = record(run_id, "started", epoch(0), Some(epoch(0)));
        write_private(
            &root.join("active.json"),
            json::dumps(&active, json::DUMPS_COMPACT).as_bytes(),
        );
        let row = legacy_row(active);
        {
            let _owner = hold(&root.join("owner.lock"));
            let answer = ask_legacy(
                &mut oracle,
                &root,
                uid,
                row,
                &ready,
                epoch(0) + 300.5,
                false,
                false,
                owner_replies(&root, 2),
                "stalled",
            );
            note(&mut flags, &answer);
        }
    }
    let root = prepare(&home, "owner-changed");
    let active = record(RUN_UUID, "started", epoch(0), None);
    write_private(
        &root.join("active.json"),
        json::dumps(&active, json::DUMPS_COMPACT).as_bytes(),
    );
    let mut replies = owner_replies(&root, 1);
    replies.push(ok_pair(lsof_owner(&root, &[(42, "u", false)])));
    replies.push(ok_pair(ps_line(
        42,
        0,
        &command("/usr/bin/python3", "work"),
    )));
    let row = legacy_row(active);
    {
        let _owner = hold(&root.join("owner.lock"));
        let answer = ask_legacy(
            &mut oracle,
            &root,
            uid,
            row,
            &ready,
            epoch(0),
            false,
            false,
            replies,
            "owner-changed",
        );
        note(&mut flags, &answer);
    }
    let mut off_processing = true;
    for (name, state, progress, monitor) in [
        ("only-monitor", "installed", false, true),
        ("only-progress", "installed", true, false),
        ("only-state", "missing", false, false),
    ] {
        let root = prepare(&home, &format!("{name}-on"));
        let active = record(RUN_UUID, "started", epoch(0), None);
        write_private(
            &root.join("active.json"),
            json::dumps(&active, json::DUMPS_COMPACT).as_bytes(),
        );
        let row = legacy_row(active);
        {
            let _owner = hold(&root.join("owner.lock"));
            let answer = ask_legacy(
                &mut oracle,
                &root,
                uid,
                row,
                &install(state, progress),
                epoch(10),
                false,
                monitor,
                owner_replies(&root, 2),
                &format!("{name}-on"),
            );
            note(&mut flags, &answer);
        }
        let root = prepare(&home, &format!("{name}-off"));
        let active = record(RUN_UUID, "started", epoch(0), None);
        write_private(
            &root.join("active.json"),
            json::dumps(&active, json::DUMPS_COMPACT).as_bytes(),
        );
        let row = legacy_row(active);
        {
            let _owner = hold(&root.join("owner.lock"));
            let answer = ask_legacy(
                &mut oracle,
                &root,
                uid,
                row,
                &ready,
                epoch(10),
                false,
                false,
                owner_replies(&root, 2),
                &format!("{name}-off"),
            );
            note(&mut flags, &answer);
            off_processing &= verdict_is(&answer, "processing");
        }
    }
    assert!(off_processing, "flag-off twin did not answer processing");
    assert!(flags.0, "legacy_liveness never answered processing");
    assert!(flags.1, "legacy_liveness never answered unknown");
}
