use super::*;
use agiw_orchestrator_mcp::{
    eci_fast_check::values::subset,
    online_code_repair::start_local_api_in,
    server::{handler, router_unload_guard, SnapshotStore},
    telemetry_live::CommandOutcome,
};
use std::io;
use std::os::unix::fs::MetadataExt;

const SCRIPT: &str = r#"
import contextlib, json, os, sys, time, types
from pathlib import Path
from unittest.mock import Mock
sys.path.insert(0, sys.argv[1])
import model_control as m, online_code_repair, server, telemetry

case = json.loads(sys.stdin.read())
home = Path(sys.argv[2])
if case["inherited"] is not None:
    os.environ["LMS_API_SERVER_INFO_PATH"] = case["inherited"]
table = Mock(return_value=case["listing"])
if case["mode"] == "unreadable":
    table.side_effect = TimeoutError("process table")
telemetry._bounded_command = table
if case["action"] == "fix":
    result = online_code_repair._start_local_api()
    table.assert_not_called()
    probes = None
else:
    m.time = types.SimpleNamespace(time=lambda:100.0, monotonic=time.monotonic)
    store = Mock()
    store.read.side_effect = [case["before"], case["during"], case["after"]]
    path = home / "python-journal" if case["durable"] else None
    if path:
        m.DurableModelJournal(path).provision_new()
    control = m.ModelControl(store, memory_config=m.mem_guard.default_config, journal_path=path)
    guard = contextlib.nullcontext if case["automatic"] else None
    if case["mode"] == "route_busy":
        guard = lambda: server.router_unload_guard(
            lock_path=home / "owner.lock",
            route_read=lambda: case["route"],
            install_read=lambda _: {"state": "absent", "inProgress": False},
        )
    control.request(case["action"], case["id"], action_guard=guard, automatic=case["automatic"])
    assert control.join(3)
    state = control.read()
    result = {key: state[key] for key in ("status", "message", "settlement")}
    if path:
        record = control.journal.read()
        assert record["operation"]["operationId"] == state["operationId"]
        record["operation"]["operationId"] = None
        result.update(record=record, durableJournal=state["durableJournal"])
        result["restart"] = m.ModelControl(store, journal_path=path).read()["settlement"]
    if case["mode"] == "follow":
        store.read.side_effect = [case["before"], case["during"], case["after"]]
        control.request("unload", case["id"])
        assert control.join(3)
        result["following"] = control.read()["settlement"]
        result["generation"] = control.journal.read()["generation"]
    probes = table.call_count
print(json.dumps([result, (home/"calls").read_text(), probes], sort_keys=True, separators=(",", ":")))
"#;

// server.py: main() automatic callback, model_control.py: ModelControl._work and _run_cli
// online_code_repair.py: _start_local_api
fn check(mode: &str, action: &str, expected_call: &str) -> io::Result<()> {
    const INFO: &str = "LMS_API_SERVER_INFO_PATH";
    let inherited = match mode {
        "empty" => Some(""),
        "nonempty" => Some("/owner/custom path.json"),
        _ => None,
    };
    // Isolate each inherited value without mutating parallel tests.
    if std::env::var_os(INFO).as_deref() != inherited.map(std::ffi::OsStr::new) {
        let thread = std::thread::current();
        let name = thread
            .name()
            .ok_or_else(|| io::Error::other("unnamed test"))?;
        let mut child = Command::new(std::env::current_exe()?);
        child.args(["--exact", name]).env_remove(INFO);
        if let Some(value) = inherited {
            child.env(INFO, value);
        }
        let output = child.output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let temp = Temp::new();
    let home = &temp.0;
    let calls = home.join("calls");
    let mut case = fixture(action, "cli_fixture", "publisher/model");
    let durable = mode.starts_with("durable_");
    let mode = mode.strip_prefix("durable_").unwrap_or(mode);
    let automatic = !matches!(mode, "explicit" | "busy" | "cli_unsafe");
    if mode == "busy" {
        let mut during = get(&case, "during").clone();
        let Value::Array(rows) = get(&during, "models") else {
            unreachable!()
        };
        let mut rows = rows.clone();
        rows[0].set("state", s("busy"));
        during.set("models", Value::Array(rows));
        case.set("during", during);
    }
    case.set("durable", Value::Bool(durable));
    case.set("inherited", inherited.map_or(Value::Null, s));
    let executable = cli::install_mock(
        home,
        r#"#!/bin/sh
printf '%s|%s\n' "$*" "${LMS_API_SERVER_INFO_PATH-unset}" >> "$HOME/calls"
if [ -f "$HOME/quit" ]; then exit 7; fi
"#,
    );
    if mode == "cli_unsafe" {
        fs::set_permissions(executable, fs::Permissions::from_mode(0o600))?;
    }
    if mode == "route_busy" {
        let lock = home.join("owner.lock");
        fs::write(&lock, "")?;
        fs::set_permissions(lock, fs::Permissions::from_mode(0o600))?;
        let route = json::loads_with_message(
            r#"{"pipeline":{"status":"running","pendingMarkerObserved":false,
                "pendingMarkerUnreadable":false,"recoveryRequired":false}}"#,
        )
        .map_err(debug_error)?;
        case.set("route", route);
    }
    fs::write(home.join(".lmstudio-home-pointer"), "/fixture/LM Studio\n")?;
    fs::write(&calls, "")?;
    if mode == "quit" {
        fs::write(home.join("quit"), "")?;
    }
    let listing = match mode {
        "running" | "quit" | "empty" | "nonempty" => format!(
            "{} /Applications/LM Studio.app/Contents/MacOS/LM Studio\n",
            home.metadata()?.uid()
        ),
        _ => "0 /sbin/launchd\n".to_owned(),
    };
    case.set("listing", s(&listing));
    case.set("automatic", Value::Bool(automatic));
    case.set("mode", s(mode));
    let (result, count) = if action == "fix" {
        // Fix bypasses Cli. The model_control unit test instruments the shared probe itself.
        (
            Value::Bool(start_local_api_in(home).map_err(debug_error)?),
            Value::Null,
        )
    } else {
        let probes = Arc::new(AtomicUsize::new(0));
        let result = run_control(home, &case, probes.clone())?;
        let count = probes.load(Ordering::Relaxed);
        assert_eq!(count, usize::from(automatic && mode != "route_busy"));
        (result, Value::integer(count as i128))
    };
    let log = fs::read_to_string(&calls)?;
    fs::write(&calls, "")?;
    let actual = Value::Array(vec![result.clone(), s(&log), count]);
    compare(
        SCRIPT,
        home,
        &json::dumps(&case, DUMPS_COMPACT_SORTED),
        &format!("{}\n", json::dumps(&actual, DUMPS_COMPACT_SORTED)),
    );
    assert_eq!(log, expected_call);
    if mode == "route_busy" {
        assert!(text(get(&result, "message"))
            .contains("Router is not quiet (router status is running)"));
    } else if mode == "cli_unsafe" {
        assert!(text(get(&result, "message"))
            .contains("The installed LM Studio CLI is unavailable or unsafe."));
    }
    if durable {
        let record = get(&result, "record");
        assert_eq!(get(record, "generation"), &Value::integer(1));
        assert_eq!(
            get(get(&result, "durableJournal"), "blocked"),
            &Value::Bool(false)
        );
        if mode == "quit" {
            assert_eq!(get(record, "phase"), &s("pending"));
            assert_eq!(get(&result, "restart"), &s("unconfirmed"));
        } else {
            assert_eq!(get(record, "phase"), &s("not-started"));
            assert_eq!(get(&result, "restart"), &s("not-started"));
            assert_eq!(get(get(record, "operation"), "observedAt"), &Value::Null);
        }
    }
    match mode {
        "closed" | "unreadable" | "follow" | "busy" | "route_busy" | "cli_unsafe" => {
            assert_eq!(get(&result, "status"), &s("failed"));
            assert_eq!(get(&result, "settlement"), &s("not-started"));
        }
        "quit" => assert_eq!(get(&result, "settlement"), &s("unconfirmed")),
        _ if action == "fix" => assert_eq!(result, Value::Bool(true)),
        _ => assert_eq!(get(&result, "status"), &s("succeeded")),
    }
    if mode == "follow" {
        assert_eq!(get(&result, "following"), &s("confirmed"));
        assert_eq!(get(&result, "generation"), &Value::integer(2));
    }
    Ok(())
}

// server.py: main() and model_control.py: ModelControl.request, _work, _run_cli
fn run_control(home: &Path, case: &Value, probes: Arc<AtomicUsize>) -> io::Result<Value> {
    let automatic = get(case, "automatic").truthy();
    let unreadable = get(case, "mode") == &s("unreadable");
    let listing = text(get(case, "listing")).as_bytes().to_vec();
    let owner = home.to_owned();
    let mut cli = Cli::new(home.to_owned(), move |exe| {
        let mut command = Command::new(exe);
        command.env("HOME", &owner);
        command
    });
    // The automatic handler uses SnapshotStore for admission. Its first
    // controller read is the worker's recheck. Explicit requests read twice.
    let reads = Arc::new(AtomicUsize::new(0));
    let worker_reads = reads.clone();
    cli.process_table = Box::new(move |spec| {
        assert_eq!(spec.arguments, ["/bin/ps", "-axo", "uid=,comm=", "-ww"]);
        assert_eq!(worker_reads.load(Ordering::Relaxed), 1);
        probes.fetch_add(1, Ordering::Relaxed);
        if unreadable {
            CommandOutcome::TimedOut
        } else {
            CommandOutcome::Exited {
                code: Some(0),
                stdout: listing.clone(),
            }
        }
    });
    let before = get(case, "before").clone();
    let after = get(case, "after").clone();
    let during = get(case, "during").clone();
    let store = Arc::new(SnapshotStore::with_clock(|| 100.0));
    store.publish(&before, false).map_err(debug_error)?;
    let mut config = handler::Options::new(home);
    config.home = Some(home.to_owned());
    let mut server = handler::Handler::new(0, store, config);
    let follow = get(case, "mode") == &s("follow");
    let checks = if follow {
        3
    } else if automatic {
        1
    } else {
        2
    };
    let mut options = Options::new(
        move || {
            let read = reads.fetch_add(1, Ordering::Relaxed);
            Ok(match read {
                0 if !automatic => before.clone(),
                i if i < checks => during.clone(),
                _ => after.clone(),
            })
        },
        Runner::Cli(cli),
    );
    options.now = Box::new(|| 100.0);
    options.memory_config = Box::new(|| Some(mem_guard_policy::default_config()));
    let journal = if get(case, "durable").truthy() {
        let path = home.join("rust-journal");
        let journal = DurableModelJournal::new(&path).map_err(debug_error)?;
        journal.provision_new().map_err(debug_error)?;
        options.journal_path = Some(path);
        Some(journal)
    } else {
        None
    };
    server.model_control = ModelControl::new(options).map_err(debug_error)?;
    let control = &server.model_control;
    if automatic {
        let guard: ActionGuard = if get(case, "mode") == &s("route_busy") {
            let lock = home.join("owner.lock");
            let route = get(case, "route").clone();
            Box::new(move || {
                router_unload_guard(
                    &lock,
                    || Ok(route),
                    |_| {
                        Value::object(vec![
                            ("state", s("absent")),
                            ("inProgress", Value::Bool(false)),
                        ])
                    },
                )
            })
        } else {
            Box::new(|| Ok(Box::new(|| Ok(()))))
        };
        server
            .request_auto_unload("publisher/model", guard)
            .map_err(debug_error)?;
    } else {
        control
            .request(get(case, "action"), get(case, "id"), None, None)
            .map_err(debug_error)?;
    }
    assert!(control
        .join(&Value::integer(3), None)
        .map_err(debug_error)?);
    let state = control.read();
    let mut result = subset(&state, "status message settlement");
    if let Some(journal) = journal {
        let mut record = journal.read().map_err(debug_error)?;
        let mut op = get(&record, "operation").clone();
        assert_eq!(get(&op, "operationId"), get(&state, "operationId"));
        op.set("operationId", Value::Null);
        record.set("operation", op);
        result.set("record", record);
        result.set("durableJournal", get(&state, "durableJournal").clone());
        let mut restart = Options::new(|| Ok(Value::Null), runner("cli", home, Trace::default()));
        restart.journal_path = Some(home.join("rust-journal"));
        let restarted = ModelControl::new(restart).map_err(debug_error)?;
        result.set("restart", get(&restarted.read(), "settlement").clone());
        if follow {
            control
                .request(&s("unload"), get(case, "id"), None, None)
                .map_err(debug_error)?;
            assert!(control
                .join(&Value::integer(3), None)
                .map_err(debug_error)?);
            result.set("following", get(&control.read(), "settlement").clone());
            result.set(
                "generation",
                get(&journal.read().map_err(debug_error)?, "generation").clone(),
            );
        }
    }
    Ok(result)
}

// model_control.py: ModelControl._work
fn debug_error(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

const CONNECT_ONLY: &str = "unload publisher/model|/fixture/LM Studio/.internal/http-server.json\n";

#[test]
// model_control.py: _run_cli
fn running() -> io::Result<()> {
    check("running", "unload", CONNECT_ONLY)
}

#[test]
// model_control.py: _run_cli, telemetry.py: _lms_environment
fn empty_inherited_path() -> io::Result<()> {
    check("empty", "unload", CONNECT_ONLY)
}

#[test]
// model_control.py: _run_cli, telemetry.py: _lms_environment
fn nonempty_inherited_path() -> io::Result<()> {
    check(
        "nonempty",
        "unload",
        "unload publisher/model|/owner/custom path.json\n",
    )
}

#[test]
// model_control.py: ModelControl._work, durable_model_journal.py: DurableModelJournal.begin
fn durable_closed() -> io::Result<()> {
    check("durable_closed", "unload", "")
}

#[test]
// model_control.py: ModelControl._work, durable_model_journal.py: DurableModelJournal.begin
fn durable_unreadable() -> io::Result<()> {
    check("durable_unreadable", "unload", "")
}

#[test]
// model_control.py: ModelControl.request and ModelControl._work
fn durable_refusal_admits_following_operation() -> io::Result<()> {
    check("durable_follow", "unload", "unload publisher/model|unset\n")
}

#[test]
// model_control.py: ModelControl._work
fn durable_worker_busy_refusal_survives_restart() -> io::Result<()> {
    check("durable_busy", "unload", "")
}

#[test]
fn durable_route_guard_refusal_survives_restart() -> io::Result<()> {
    check("durable_route_busy", "unload", "")
}

#[test]
fn durable_unsafe_cli_refusal_survives_restart() -> io::Result<()> {
    check("durable_cli_unsafe", "unload", "")
}

#[test]
fn durable_worker_identity_refusal_survives_restart() -> io::Result<()> {
    let temp = Temp::new();
    let path = temp.0.join("rust-journal");
    let journal = DurableModelJournal::new(&path).map_err(debug_error)?;
    journal.provision_new().map_err(debug_error)?;
    let model = "publisher/model";
    let case = fixture("unload", "identity", model);
    let trace = Trace::default();
    for generation in [1, 2] {
        let before = get(&case, "before").clone();
        let during = get(&case, "during").clone();
        let reads = AtomicUsize::new(0);
        let mut options = Options::new(
            move || {
                let snapshot = if reads.fetch_add(1, Ordering::Relaxed) == 0 {
                    &before
                } else {
                    &during
                };
                Ok(snapshot.clone())
            },
            runner("identity", &temp.0, trace.clone()),
        );
        options.now = Box::new(|| 100.0);
        options.journal_path = Some(path.clone());
        let control = ModelControl::new(options).map_err(debug_error)?;
        control
            .request(&s("unload"), &s(model), None, None)
            .map_err(debug_error)?;
        assert!(control
            .join(&Value::integer(3), None)
            .map_err(debug_error)?);
        assert!(trace.lock().unwrap().is_empty());
        let state = control.read();
        assert_eq!(get(&state, "status"), &s("failed"));
        assert!(text(get(&state, "message")).contains("Selected model identity changed"));
        let record = journal.read().map_err(debug_error)?;
        assert_eq!(get(&record, "phase"), &s("not-started"));
        assert_eq!(get(&record, "generation"), &Value::integer(generation));
    }
    Ok(())
}

#[test]
// model_control.py: ModelControl._work
fn durable_quit_stays_pending() -> io::Result<()> {
    check("durable_quit", "unload", CONNECT_ONLY)
}

#[test]
// model_control.py: _run_cli
fn closed() -> io::Result<()> {
    check("closed", "unload", "")
}

#[test]
// model_control.py: _run_cli
fn unreadable() -> io::Result<()> {
    check("unreadable", "unload", "")
}

#[test]
// model_control.py: _run_cli
fn quit_after_check() -> io::Result<()> {
    check("quit", "unload", CONNECT_ONLY)
}

#[test]
// model_control.py: _run_cli
fn explicit_actions() -> io::Result<()> {
    check("explicit", "unload", "unload publisher/model|unset\n")?;
    check("explicit", "load", "load publisher/model --yes|unset\n")
}

#[test]
// online_code_repair.py: _start_local_api
fn explicit_fix() -> io::Result<()> {
    check(
        "explicit",
        "fix",
        "server start --port 1234 --bind 127.0.0.1|unset\n",
    )
}
