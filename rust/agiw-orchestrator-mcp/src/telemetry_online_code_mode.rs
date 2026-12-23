use crate::eci_fast_check::values::{get, s};
use crate::inference_stats::{required, type_name, StatsError};
use crate::json::{
    PyStr,
    Value::{self, Array, Bool, Float, Null, Object},
};
use crate::mem_guard_common::py_unicode;
use crate::telemetry_live::{
    private_dir, router_namespace_initialized, safe_file, CommandOutcome, CommandSpec,
};
use crate::telemetry_records::{age, finite_number, integer, TelemetryError};
use crate::telemetry_router_observation::{router_observation, ObservationContext};
use crate::telemetry_router_projection::{
    hashable, router_lanes, ProjectionError, ROUTER_PROJECTED,
};
use crate::telemetry_router_run_counts::router_projection_with;
use std::path::Path;

type Outcome<T> = Result<T, ProjectionError>;

// telemetry.py: def _launcher_readiness(now)
pub fn launcher_readiness(home: &Path, uid: u32, now: f64) -> (&'static str, Option<f64>) {
    let root = home.join(".local/state/codemode-launcher");
    let invalid = ("invalid", None);
    match private_dir(&root, uid).as_deref() {
        Ok("absent") => return ("absent", None),
        Ok("ok") => (),
        _ => return invalid,
    }
    let receipt = match safe_file(&root.join("readiness.json"), 4096, uid) {
        Ok(value) => value,
        Err(TelemetryError("FILENOTFOUNDERROR")) => return ("absent", None),
        Err(_) => return invalid,
    };
    if !matches!(&receipt, Object(fields) if fields.len() == 6)
        || receipt.get("schemaVersion") != Some(&Value::integer(1))
        || get(&receipt, "status").as_str() != Some("PREFLIGHT_COMPLETED")
        || get(&receipt, "source").as_str() != Some("online-code-mode")
        || receipt.get("client") != Some(&Null)
        || receipt.get("chatId") != Some(&Null)
    {
        return invalid;
    }
    let observed = get(&receipt, "observedAtUnix");
    let Some(at) = finite_number(observed, f64::NEG_INFINITY, f64::INFINITY) else {
        return invalid;
    };
    let elapsed = now - at;
    if elapsed < -1.0 {
        invalid
    } else if elapsed > 600.0 {
        ("expired", age(observed, now))
    } else {
        ("fresh", age(&Float(0.0), elapsed.max(0.0)))
    }
}

// telemetry.py: def _online_code_mode_initial(readiness, readiness_age, observed_at)
pub fn online_code_mode_initial(
    readiness: &str,
    readiness_age: Option<f64>,
    observed_at: &str,
) -> Outcome<Value> {
    Ok(Value::object(vec![
        ("state", s("unknown")),
        ("active", Null),
        ("blinking", Bool(false)),
        ("client", Null),
        ("chatId", Null),
        ("routeId", Null),
        ("taskState", s("unknown")),
        ("setupState", s(readiness)),
        ("setupAgeSeconds", readiness_age.map_or(Null, Float)),
        (
            "evidence",
            s("Router journal unavailable; online code mode activity unknown"),
        ),
        ("observedAt", s(observed_at)),
        ("activeRuns", Array(vec![])),
        ("queuedRuns", Array(vec![])),
        ("lanes", router_lanes(&[])?),
        (
            "runCounts",
            Value::object(vec![
                ("running", Value::integer(0)),
                ("queued", Value::integer(0)),
                ("unresolved", Value::integer(0)),
            ]),
        ),
        ("admission", Null),
        ("install", Null),
        ("runIdCollisions", Array(vec![])),
        ("runsTruncated", Bool(false)),
    ]))
}

// telemetry.py: def _online_code_mode_idle(mode, router, readiness, readiness_age)
fn online_code_mode_idle(
    mut mode: Value,
    router: &Value,
    readiness: &str,
    readiness_age: Option<f64>,
) -> Outcome<Value> {
    mode.set("taskState", s("idle"));
    let fence = required(required(router, "install")?, "state")?;
    let mut state = "inactive";
    let evidence = match (fence.as_str(), readiness) {
        (Some(status @ ("missing" | "invalid")), _) => s(format!("No active route; the router install fence is {status}, so the router refuses every command until its owner finishes or rolls back the install")),
        (_, "fresh") => {
            state = "ready";
            let seconds = readiness_age.ok_or_else(|| StatsError::TypeError("unsupported format string passed to NoneType.__format__".into()))?;
            s(format!("Recent capability inventory completed {seconds:.0}s ago; no active route or client/chat binding"))
        }
        (_, "absent") => s("Initialized router journal has no active route or recorded recent readiness check"),
        (_, "expired") => s("Task idle; last capability inventory is older than ten minutes, so current setup readiness is unverified"),
        _ => s("Task idle; launcher readiness receipt is invalid or unreadable, so current setup readiness is unverified"),
    };
    mode.set("state", s(state));
    mode.set("active", Bool(false));
    mode.set("evidence", evidence);
    Ok(mode)
}

// telemetry.py: def _online_code_mode_primary(mode, primary)
fn online_code_mode_primary(mut mode: Value, primary: &Value) -> Outcome<Value> {
    let counts = required(&mode, "runCounts")?;
    let prefix = if required(&mode, "runCountsComplete")?.truthy() {
        let count = |key| {
            integer(Some(required(counts, key)?), 0, ROUTER_PROJECTED as i128)
                .ok_or_else(|| StatsError::TypeError("invalid run count".into()))
        };
        let running = count("running")?;
        let queued = count("queued")?;
        if running + queued > 1 {
            format!("{running} routed task(s) running · {queued} queued; ")
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let legacy = required(primary, "layout")?.as_str() == Some("legacy");
    let id = required(primary, "runId")?;
    if legacy {
        if *id == Null
            || (required(primary, "state")?.as_str() == Some("unreadable")
                && *get(primary, "_verdict") == Null)
        {
            mode.set("evidence", s("Router active record invalid or unreadable"));
            return Ok(mode);
        }
        let verdict = get(primary, "_verdict").as_str();
        if verdict == Some("invalid") {
            mode.set(
                "evidence",
                s("Router active record is not a valid bound route"),
            );
            return Ok(mode);
        }
        mode.set("routeId", id.clone());
        match verdict {
            Some("processing") => {
                mode.set("state", s("processing"));
                mode.set("active", Bool(true));
                mode.set("blinking", Bool(!required(primary, "stalled")?.truthy()));
                mode.set("taskState", s("processing"));
            }
            Some("unfinished") => mode.set("taskState", s("unfinished")),
            _ => (),
        }
        mode.set("evidence", required(primary, "evidence")?.clone());
        return Ok(mode);
    }
    mode.set("routeId", id.clone());
    let live = required(primary, "live")?.truthy();
    let run = py_unicode(Some(id));
    if live {
        let pid = required(primary, "pid")?;
        let process = if *pid == Null {
            PyStr::from("its run lock is held; the holding process could not be attributed")
        } else {
            PyStr::from("its run lock is held; matching work process pid ")
                + &py_unicode(Some(pid))
                + " has it open"
        };
        let waiting = matches!(
            required(primary, "state")?.as_str(),
            Some("waiting" | "admitting")
        );
        let what = if waiting {
            let note = required(primary, "note")?;
            let mut what = PyStr::from("Queued router run ") + &run + " is waiting";
            if note.truthy() {
                let resource = required(note, "resource")?;
                if resource.truthy() {
                    what.push_str(" for ");
                    what.append(&py_unicode(Some(resource)));
                }
            }
            what
        } else {
            PyStr::from("Router run ") + &run + " is live"
        };
        mode.set("state", s("processing"));
        mode.set("active", Bool(true));
        mode.set("blinking", Bool(!waiting));
        mode.set(
            "taskState",
            s(if waiting { "queued" } else { "processing" }),
        );
        mode.set("client", required(primary, "client")?.clone());
        mode.set(
            "evidence",
            s(PyStr::from(prefix) + &what + "; " + &process + "; chat binding unavailable"),
        );
        return Ok(mode);
    }
    mode.set("taskState", s("unfinished"));
    let held = required(primary, "lockHeld")?.truthy();
    let lock = required(primary, "lock")?;
    let state = required(primary, "state")?;
    hashable(state)?;
    let subject = PyStr::from("Router run ") + &run;
    let evidence = match state.as_str() {
        Some("archived-uncleared") => subject + " was archived but its active record was not cleared; run reconcile-archived",
        Some("unverified") if held && lock.as_str() == Some("held") => subject + " has an active record, but its run lock is held while that record was not read in this sample, so the lock's identity cannot be checked; liveness cannot be proven",
        Some("unverified") => subject + " has an active record, but its run lock file is " + &py_unicode(Some(lock)) + "; liveness cannot be proven",
        Some("unreadable") => subject + " has an active record that could not be read whole" + if held { "; its run lock is held, so it may still be live" } else { "" },
        _ => subject + " is unresolved (its run lock is " + if held { "held" } else { "free" } + "); settle it with an exact reconcile gate",
    };
    mode.set("evidence", s(evidence));
    Ok(mode)
}

// telemetry.py: def _online_code_mode_state(now, observed_at, router)
pub fn online_code_mode_state(
    home: &Path,
    root: &Path,
    uid: u32,
    now: f64,
    observed_at: &str,
    router: &Value,
) -> Outcome<Value> {
    let (readiness, elapsed) = launcher_readiness(home, uid, now);
    project_mode(readiness, elapsed, now, observed_at, router, || {
        router_namespace_initialized(root, uid).unwrap_or(false)
    })
}

// telemetry.py: def _online_code_mode_state(now, observed_at, router)
fn project_mode(
    readiness: &str,
    elapsed: Option<f64>,
    now: f64,
    observed_at: &str,
    router: &Value,
    mut initialized: impl FnMut() -> bool,
) -> Outcome<Value> {
    let mut mode = online_code_mode_initial(readiness, elapsed, observed_at)?;
    let mut projection = router_projection_with(router, now, &mut initialized)?;
    if let Object(fields) = &mut projection {
        for (key, value) in fields.drain(..) {
            mode.set(key, value);
        }
    }
    if required(required(router, "install")?, "inProgress")?.truthy() {
        mode.set("taskState", s("install-in-progress"));
        mode.set(
            "evidence",
            s("Router install in progress; route state is verified again when it finishes"),
        );
        return Ok(mode);
    }
    if !initialized() {
        return Ok(mode);
    }
    let error = required(router, "error")?;
    if error.truthy() {
        mode.set("evidence", error.clone());
        return Ok(mode);
    }
    let primary = required(router, "primary")?;
    if *primary != Null {
        return online_code_mode_primary(mode, primary);
    }
    if !required(&mode, "runCountsComplete")?.truthy() {
        mode.set(
            "evidence",
            s("Router inventory incomplete; current route counts unknown"),
        );
        return Ok(mode);
    }
    online_code_mode_idle(mode, router, readiness, elapsed)
}

// telemetry.py: def _online_code_mode(now, observed_at, router=None)
pub fn online_code_mode<R, S: AsRef<Path> + ?Sized>(
    context: &mut ObservationContext<'_, R, S>,
    home: &Path,
    now: f64,
    observed_at: &str,
    router: Option<&Value>,
) -> Outcome<Value>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let observed;
    let router = match router {
        Some(value) if *value != Null => value,
        _ => {
            observed = router_observation(context, now).map_err(|err| ProjectionError {
                code: err.0,
                message: String::new(),
            })?;
            &observed
        }
    };
    let mut mode =
        online_code_mode_state(home, context.root, context.uid, now, observed_at, router)?;
    if get(router, "collisions").truthy()
        && !required(required(router, "install")?, "inProgress")?.truthy()
    {
        let mut suffix = PyStr::from("; run ID ");
        if let Array(ids) = required(&mode, "runIdCollisions")? {
            for (i, id) in ids.iter().enumerate() {
                let text = id.as_pystr().ok_or_else(|| {
                    StatsError::TypeError(format!(
                        "sequence item {i}: expected str instance, {} found",
                        type_name(id)
                    ))
                })?;
                if i != 0 {
                    suffix.push_str(", ");
                }
                suffix.append(text);
            }
        }
        suffix.push_str(" has both a legacy active.json and an active/ record (one run ID in both journal layouts); settle it with an exact reconcile gate");
        let evidence = match required(&mode, "evidence")? {
            Value::String(text) => {
                let mut text = text.clone();
                text.append(&suffix);
                s(text)
            }
            Array(items) => {
                let mut items = items.clone();
                items.extend(crate::json::text::characters(&suffix).map(s));
                Array(items)
            }
            other => {
                return Err(StatsError::TypeError(format!(
                    "unsupported operand type(s) for +=: '{}' and 'str'",
                    type_name(other)
                ))
                .into())
            }
        };
        mode.set("evidence", evidence);
    }
    Ok(mode)
}

#[test]
// telemetry.py: def _online_code_mode_state(now, observed_at, router)
fn namespace_short_circuit() {
    use crate::fleet_repo_patch_live::suite_oracle::Oracle;
    let mut oracle = Oracle::new(include_str!(
        "../tests/telemetry_online_code_mode.pyfragment"
    ));
    for (error, truncated) in [(s("unsafe"), false), (Null, true), (Null, false)] {
        let router = Value::object(vec![
            ("rows", Array(vec![])),
            ("error", error),
            ("truncated", Bool(truncated)),
            (
                "install",
                Value::object(vec![("inProgress", Bool(false)), ("state", s("missing"))]),
            ),
            ("primary", Null),
            ("lanes", router_lanes(&[]).unwrap()),
            ("admission", Null),
            ("collisions", Array(vec![])),
        ]);
        let mut calls = 0;
        let mode = project_mode("absent", None, 100., "sample", &router, || {
            calls += 1;
            calls > 1
        })
        .unwrap();
        let expected = oracle.ask(&Value::object(vec![
            ("now", Float(100.)),
            ("count", Bool(true)),
            ("router", router),
        ]));
        assert_eq!(
            Array(vec![Value::integer(calls), get(&mode, "evidence").clone()]),
            *get(&expected, "ok")
        );
    }
}
