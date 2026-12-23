pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_live::{CommandOutcome, CommandSpec};
use agiw_orchestrator_mcp::telemetry_windows_probe::{windows_worker_probe_locked, ProbeSignal};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use suite_oracle::{corpus, Oracle, XorShift64Star};

const SCOPE: &str = "heartbeat_inventory_only_not_inference_or_native_parity";

struct Paths {
    missing: String,
    exec: String,
    noexec: String,
    gwrite: String,
    owrite: String,
    dir: String,
    link: String,
}

enum Reply {
    Timeout,
    Oserror,
    Oversized,
    Exit { code: i32, stdout: String },
}

struct Case {
    command: String,
    blocked: bool,
    last_stuck: Option<i64>,
    reply: Reply,
    wall: f64,
    uid_offset: i32,
}

struct Flags {
    advertised: bool,
    degraded: bool,
    stopped: bool,
    paused_int: bool,
    paused_null: bool,
    type_error: bool,
    lanes: bool,
    code2: bool,
}

// telemetry.py: def _windows_worker_probe_locked()
fn write_mode(path: &Path, mode: u32) {
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

// telemetry.py: def _windows_worker_probe_locked()
fn install_commands(home: &Path) -> Paths {
    let root = home.join("cmds");
    fs::create_dir(&root).unwrap();
    let exec = root.join("exec");
    write_mode(&exec, 0o700);
    let noexec = root.join("noexec");
    write_mode(&noexec, 0o600);
    let gwrite = root.join("gwrite");
    write_mode(&gwrite, 0o720);
    let owrite = root.join("owrite");
    write_mode(&owrite, 0o702);
    let dir = root.join("dir");
    fs::create_dir(&dir).unwrap();
    let link = root.join("link");
    symlink(&exec, &link).unwrap();
    Paths {
        missing: root.join("missing").to_str().unwrap().to_owned(),
        exec: exec.to_str().unwrap().to_owned(),
        noexec: noexec.to_str().unwrap().to_owned(),
        gwrite: gwrite.to_str().unwrap().to_owned(),
        owrite: owrite.to_str().unwrap().to_owned(),
        dir: dir.to_str().unwrap().to_owned(),
        link: link.to_str().unwrap().to_owned(),
    }
}

// telemetry.py: def _windows_worker_probe_locked()
fn models_json(n: usize) -> String {
    let parts = (0..n)
        .map(|i| format!("\"m{i}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{parts}]")
}

// telemetry.py: def _windows_worker_probe_locked()
fn record(body: &str) -> String {
    format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",{body}}}")
}

// telemetry.py: def _windows_worker_probe_locked()
fn exact_stdout(target: usize) -> String {
    let head = format!(
        "{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"M\"],\"pad\":\""
    );
    let pad = target - head.len() - 2;
    let text = format!("{head}{}\"}}", "x".repeat(pad));
    assert_eq!(text.len(), target);
    text
}

// telemetry.py: def _windows_worker_probe_locked()
fn case_value(case: &Case) -> Value {
    let reply = match &case.reply {
        Reply::Timeout => Value::string("timeout"),
        Reply::Oserror => Value::string("oserror"),
        Reply::Oversized => Value::string("oversized"),
        Reply::Exit { code, stdout } => Value::object(vec![
            ("outcome", Value::string("exit")),
            ("code", Value::integer(i128::from(*code))),
            ("stdout", Value::string(stdout)),
        ]),
    };
    let stuck = match case.last_stuck {
        Some(value) => Value::integer(i128::from(value)),
        None => Value::Null,
    };
    Value::object(vec![
        ("command", Value::string(&case.command)),
        ("blocked", Value::Bool(case.blocked)),
        ("last_stuck", stuck),
        ("reply", reply),
        ("wall", Value::Float(case.wall)),
        ("uid_offset", Value::integer(i128::from(case.uid_offset))),
    ])
}

// telemetry.py: def _windows_worker_probe_locked()
fn call_value(spec: &CommandSpec<OsString>) -> Value {
    Value::Array(vec![
        Value::Array(
            spec.arguments
                .iter()
                .map(|arg| Value::string(agiw_orchestrator_mcp::python_str::fsdecode(arg)))
                .collect(),
        ),
        Value::integer(i128::try_from(spec.limit).unwrap()),
        Value::Float(spec.timeout.as_secs_f64()),
        Value::Array(
            spec.ok_codes
                .iter()
                .map(|code| Value::integer(i128::from(*code)))
                .collect(),
        ),
    ])
}

// telemetry.py: def _windows_worker_probe_locked()
fn rust_answer(case: &Case, uid: u32) -> Value {
    let mut called = None;
    let mut runner = |spec: &CommandSpec<OsString>| {
        called = Some(spec.clone());
        match &case.reply {
            Reply::Timeout => CommandOutcome::TimedOut,
            Reply::Oserror => CommandOutcome::Exited {
                code: Some(1),
                stdout: Vec::new(),
            },
            Reply::Oversized => CommandOutcome::Oversized,
            Reply::Exit { code, stdout } => CommandOutcome::Exited {
                code: Some(*code),
                stdout: stdout.as_bytes().to_vec(),
            },
        }
    };
    let mut wall = || case.wall;
    let signal = windows_worker_probe_locked(
        &mut runner,
        Path::new(&case.command),
        uid.wrapping_add(u32::try_from(case.uid_offset).unwrap()),
        case.blocked,
        case.last_stuck.map(|value| usize::try_from(value).unwrap()),
        None,
        &mut wall,
    );
    let mut body = match signal {
        Ok(None) => Value::object(vec![("result", Value::Null)]),
        Ok(Some(obs)) => Value::object(vec![(
            "result",
            Value::Array(vec![
                Value::Float(obs.heartbeat_unix),
                Value::Array(
                    obs.models_advertised
                        .into_iter()
                        .map(Value::string)
                        .collect(),
                ),
                Value::integer(i128::try_from(obs.model_count).unwrap()),
                obs.lanes.unwrap_or(Value::Null),
                obs.hardware,
            ]),
        )]),
        Err(ProbeSignal::Paused(stuck)) => Value::object(vec![(
            "paused",
            match stuck {
                Some(value) => Value::integer(i128::try_from(value).unwrap()),
                None => Value::Null,
            },
        )]),
        Err(ProbeSignal::Condition {
            kind,
            age,
            lanes,
            hardware,
        }) => Value::object(vec![(
            "condition",
            Value::Array(vec![
                Value::string(kind),
                Value::Float(age),
                lanes.unwrap_or(Value::Null),
                hardware,
            ]),
        )]),
        Err(ProbeSignal::Unexpected) => Value::object(vec![("raised", Value::string("TypeError"))]),
    };
    body.set(
        "call",
        match &called {
            None => Value::Null,
            Some(spec) => call_value(spec),
        },
    );
    body
}

// telemetry.py: def _windows_worker_probe_locked()
fn observe(case: &Case, answer: &Value, flags: &mut Flags) {
    if let Some(Value::Array(items)) = answer.get("result") {
        if let (Some(Value::Array(models)), Some(Value::Integer(count))) =
            (items.get(1), items.get(2))
        {
            if models.len() == 8 && count.parse::<u64>().unwrap_or(0) > 8 {
                flags.advertised = true;
            }
        }
        if items
            .get(3)
            .is_some_and(|lanes| !matches!(lanes, Value::Null))
        {
            flags.lanes = true;
        }
    }
    if let Some(Value::Array(items)) = answer.get("condition") {
        match items.first().and_then(Value::as_str) {
            Some("degraded") => flags.degraded = true,
            Some("stopped") => flags.stopped = true,
            _ => {}
        }
    }
    match answer.get("paused") {
        Some(Value::Null) => flags.paused_null = true,
        Some(Value::Integer(_)) => flags.paused_int = true,
        _ => {}
    }
    if answer.get("raised").and_then(Value::as_str) == Some("TypeError") {
        flags.type_error = true;
    }
    if let Reply::Exit { code: 2, .. } = case.reply {
        let ran = answer
            .get("call")
            .is_some_and(|call| !matches!(call, Value::Null));
        let useful = matches!(answer.get("result"), Some(Value::Array(_)))
            || answer.contains_key("condition");
        if ran && useful {
            flags.code2 = true;
        }
    }
}

// telemetry.py: def _windows_worker_probe_locked()
fn compare(oracle: &mut Oracle, case: &Case, uid: u32, flags: &mut Flags) {
    let python = oracle.ask(&case_value(case));
    let rust = rust_answer(case, uid);
    assert_eq!(
        json::dumps(&rust, json::DUMPS_COMPACT),
        json::dumps(&python, json::DUMPS_COMPACT)
    );
    observe(case, &python, flags);
}

// telemetry.py: def _windows_worker_probe_locked()
fn fixed_cases(paths: &Paths) -> Vec<Case> {
    let wall = 1_700_000_000.25;
    let ok = |command: &str, stdout: String, code: i32, offset: i32| Case {
        command: command.to_owned(),
        blocked: false,
        last_stuck: None,
        reply: Reply::Exit { code, stdout },
        wall,
        uid_offset: offset,
    };
    let long = format!("A{}", "b".repeat(96));
    let fit = format!("A{}", "b".repeat(95));
    let lane = "\"lanesError\":null,\"lanes\":{\"inventory\":{\"ready\":true,\"model\":\"A\"},\"native\":{\"ready\":false,\"model\":\"B\"}},\"worker_version\":\"1.2.3\",\"gpus\":[{\"name\":\"RTX\",\"memory\":8}]";
    vec![
        Case {
            command: paths.missing.clone(),
            blocked: true,
            last_stuck: Some(3),
            reply: Reply::Timeout,
            wall,
            uid_offset: 0,
        },
        Case {
            command: paths.missing.clone(),
            blocked: true,
            last_stuck: None,
            reply: Reply::Oserror,
            wall,
            uid_offset: 0,
        },
        ok(&paths.missing, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"Model A\"]"), 0, 0),
        ok(&paths.noexec, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.gwrite, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.owrite, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.dir, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.link, record("\"age\":1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"A\"]"), 0, 1),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"Only\"]"), 1, 0),
        ok(&paths.exec, record(&format!("\"age\":1,\"models\":{}", models_json(8))), 2, 0),
        ok(&paths.exec, record(&format!("\"age\":0,\"models\":{}", models_json(9))), 2, 0),
        ok(&paths.exec, record(&format!("\"age\":300,\"models\":{}", models_json(128))), 0, 0),
        ok(&paths.exec, record(&format!("\"age\":1,\"models\":{}", models_json(129))), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[]"), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"\"]"), 0, 0),
        ok(&paths.exec, record(&format!("\"age\":1,\"models\":[\"{long}\"]")), 0, 0),
        ok(&paths.exec, record(&format!("\"age\":1,\"models\":[\"{fit}\"]")), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[1]"), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"A\\u0001B\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":\"A\""), 0, 0),
        ok(&paths.exec, record("\"age\":-0.0,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":0,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":300,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":300.5,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":-1,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":true,\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"age\":\"5\",\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, record("\"models\":[\"A\"]"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1e400,\"models\":[\"A\"]}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1{},\"models\":[\"A\"]}}", "0".repeat(400)), 0, 0),
        ok(&paths.exec, record("\"age\":1,\"models\":[\"A\"]").replacen(SCOPE, "other", 1), 0, 0),
        ok(&paths.exec, "{\"ok\":true,\"age\":1,\"models\":[\"A\"]}".to_owned(), 0, 0),
        ok(&paths.exec, "{\"evidence_scope\":\"heartbeat_inventory_only_not_inference_or_native_parity\",\"age\":1,\"models\":[\"A\"]}".to_owned(), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":1,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"]}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":\"true\",\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"]}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker status degraded\",\"age\":10.5,{lane}}}"), 2, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker is not running\",\"age\":0}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker status degraded\",\"age\":300}}"), 2, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"unknown\",\"age\":1}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"age\":1}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":[\"worker status degraded\"],\"age\":1}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":{{\"k\":1}},\"age\":1}}"), 0, 0),
        ok(&paths.exec, "{\"ok\":false,\"evidence_scope\":\"other\",\"reason\":[\"worker status degraded\"],\"age\":1}".to_owned(), 0, 0),
        ok(&paths.exec, "{\"ok\":false,\"evidence_scope\":\"other\",\"reason\":{\"k\":1},\"age\":1}".to_owned(), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker status degraded\",\"age\":301}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker is not running\",\"age\":-1}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"reason\":\"worker status degraded\",\"age\":true}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"],{lane}}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"],\"lanesError\":true,\"worker_version\":\"not a version\",\"gpus\":null}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"],\"lanes\":null}}"), 0, 0),
        ok(&paths.exec, "{".to_owned(), 0, 0),
        ok(&paths.exec, "[1,2]".to_owned(), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"ok\":false,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"A\"]}}"), 0, 0),
        ok(&paths.exec, exact_stdout(4096), 0, 0),
        ok(&paths.exec, exact_stdout(4097), 2, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"caf\\u00e9\"]}}"), 0, 0),
        ok(&paths.exec, format!("{{\"ok\":true,\"evidence_scope\":\"{SCOPE}\",\"age\":1,\"models\":[\"模型\"]}}"), 0, 0),
        Case {
            command: paths.exec.clone(),
            blocked: false,
            last_stuck: None,
            reply: Reply::Timeout,
            wall,
            uid_offset: 0,
        },
        Case {
            command: paths.exec.clone(),
            blocked: false,
            last_stuck: Some(3),
            reply: Reply::Oserror,
            wall,
            uid_offset: 0,
        },
        Case {
            command: paths.exec.clone(),
            blocked: false,
            last_stuck: None,
            reply: Reply::Oversized,
            wall,
            uid_offset: 0,
        },
        ok(&paths.exec, record("\"age\":1,\"models\":[\"A\"]"), 3, 0),
    ]
}

// telemetry.py: def _windows_worker_probe_locked()
fn fuzz_stdout(rng: &mut XorShift64Star) -> String {
    if rng.below(8) == 0 {
        return (*rng.choice(&["{", "[]", "null", "{\"ok\":true,\"ok\":false}", "\"x\""]))
            .to_owned();
    }
    let age = match rng.below(10) {
        0 => "0".to_owned(),
        1 => "300".to_owned(),
        2 => "300.5".to_owned(),
        3 => "-1".to_owned(),
        4 => "-0.0".to_owned(),
        5 => "true".to_owned(),
        6 => "\"5\"".to_owned(),
        7 => "1e400".to_owned(),
        8 => format!("1{}", "0".repeat(rng.below(40) + 20)),
        _ => "1".to_owned(),
    };
    let count = *rng.choice(&[0usize, 1, 8, 9, 128, 129]);
    let models = if rng.below(6) == 0 {
        (*rng.choice(&["\"A\"", "1", "[\"\"]", "[\"模型\"]", "{\"a\":1}", "null"])).to_owned()
    } else {
        models_json(count)
    };
    let ok = *rng.choice(&["true", "false", "1", "\"true\""]);
    let scope = if rng.below(5) == 0 { "other" } else { SCOPE };
    let reason = *rng.choice(&[
        "",
        ",\"reason\":\"worker status degraded\"",
        ",\"reason\":\"worker is not running\"",
        ",\"reason\":\"unknown\"",
        ",\"reason\":[\"worker status degraded\"]",
        ",\"reason\":{\"k\":1}",
    ]);
    let extra = if rng.below(2) == 0 {
        ",\"lanesError\":true,\"worker_version\":\"1.2.3\",\"gpus\":[]"
    } else if rng.below(2) == 0 {
        ",\"lanes\":null"
    } else {
        ""
    };
    if rng.below(12) == 0 {
        return exact_stdout(if rng.below(2) == 0 { 4096 } else { 4097 });
    }
    format!("{{\"ok\":{ok},\"evidence_scope\":\"{scope}\",\"age\":{age},\"models\":{models}{reason}{extra}}}")
}

// telemetry.py: def _windows_worker_probe_locked()
fn fuzz_case(rng: &mut XorShift64Star, paths: &[String]) -> Case {
    let command = paths[rng.below(paths.len())].clone();
    let reply = match rng.below(7) {
        0 => Reply::Timeout,
        1 => Reply::Oserror,
        2 => Reply::Oversized,
        _ => Reply::Exit {
            code: *rng.choice(&[0, 1, 2, 3]),
            stdout: fuzz_stdout(rng),
        },
    };
    Case {
        command,
        blocked: rng.below(5) == 0,
        last_stuck: *rng.choice(&[None, Some(0), Some(3), Some(7)]),
        reply,
        wall: *rng.choice(&[0.0, 0.5, 1.0, 1_700_000_000.25]),
        uid_offset: if rng.below(4) == 0 { 1 } else { 0 },
    }
}

#[test]
// telemetry.py: def _windows_worker_probe_locked()
fn windows_worker_probe_locked_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_probe.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let paths = install_commands(&oracle.home);
    let mut flags = Flags {
        advertised: false,
        degraded: false,
        stopped: false,
        paused_int: false,
        paused_null: false,
        type_error: false,
        lanes: false,
        code2: false,
    };
    for case in fixed_cases(&paths) {
        compare(&mut oracle, &case, uid, &mut flags);
    }
    let pool = [
        paths.missing.clone(),
        paths.exec.clone(),
        paths.noexec.clone(),
        paths.gwrite.clone(),
        paths.owrite.clone(),
        paths.dir.clone(),
        paths.link.clone(),
    ];
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        compare(&mut oracle, &fuzz_case(&mut rng, &pool), uid, &mut flags);
    }
    assert!(flags.advertised);
    assert!(flags.degraded);
    assert!(flags.stopped);
    assert!(flags.paused_int);
    assert!(flags.paused_null);
    assert!(flags.type_error);
    assert!(flags.lanes);
    assert!(flags.code2);
}
