use crate::eci_fast_check::values::{get, s};
use crate::inference_stats::{record, required, type_name, StatsError};
use crate::json::PyStr;
use crate::json::Value::{self, Array, Bool, Float, Null, Object};
use crate::mem_guard_common::py_unicode;
use crate::telemetry_live::{
    router_namespace_initialized, safe_file, valid_run_id, CommandOutcome, CommandSpec,
};
use crate::telemetry_records::{age, text, TelemetryError};
use crate::telemetry_router_observation::{router_observation, ObservationContext};
use crate::telemetry_router_projection::{
    hashable, pipeline_initial, pipeline_marker, pipeline_rows, router_queued, ProjectionError,
    ROUTER_PROJECTED,
};
use crate::telemetry_router_run_counts::router_projection;
use std::collections::HashSet;
use std::path::Path;

type Outcome<T> = Result<T, ProjectionError>;
const MAX_AGE: f64 = 300.0;

enum Primary {
    Installing,
    Missing,
    Listed,
    Checkpoint,
}

// telemetry.py: def _pipeline_primary(pipeline, source, router, primary, now)
fn pipeline_primary(
    pipeline: &mut Value,
    source: &mut Value,
    router: &Value,
    primary: &Value,
    now: f64,
) -> Outcome<Primary> {
    if required(required(router, "install")?, "inProgress")?.truthy() {
        pipeline.set("status", s("installing"));
        return Ok(Primary::Installing);
    }
    let error = required(router, "error")?;
    if error.truthy() {
        return Err(StatsError::ValueError(error.as_str().unwrap_or_default().to_owned()).into());
    }
    if *primary == Null {
        if required(router, "truncated")?.truthy() {
            return Err(StatsError::ValueError("Router listing incomplete".into()).into());
        }
        return Ok(Primary::Missing);
    }
    if router_queued(primary)? {
        let id = required(primary, "runId")?;
        let stage = required(primary, "stage")?;
        let phase = required(primary, "state")?;
        let note = required(primary, "note")?;
        if note.truthy() {
            record(note)?;
        }
        pipeline.set("runId", id.clone());
        pipeline.set("status", s("queued"));
        pipeline.set("stage", stage.clone());
        pipeline.set("queuePhase", phase.clone());
        pipeline.set("queueResource", get(note, "resource").clone());
        source.set("state", s("live"));
        source.set(
            "detail",
            s(PyStr::from("Router run ")
                + &py_unicode(Some(id))
                + " is queued; its run lock is held"),
        );
        return Ok(Primary::Listed);
    }
    let active = required(primary, "_record")?;
    if !matches!(active, Object(_)) {
        let id = required(primary, "runId")?;
        if *id == Null
            || required(primary, "layout")?.as_str() == Some("legacy")
            || !required(primary, "readable")?.truthy()
        {
            return Err(StatsError::ValueError("router run record unreadable".into()).into());
        }
        let stage = required(primary, "stage")?;
        pipeline.set("runId", id.clone());
        pipeline.set("status", s("unresolved"));
        pipeline.set("stage", stage.clone());
        source.set(
            "state",
            s(if required(primary, "live")?.truthy() {
                "live"
            } else {
                "stale"
            }),
        );
        source.set(
            "detail",
            s("Router run listed; its checkpoint was not read in this sample"),
        );
        return Ok(Primary::Listed);
    }
    if !required(primary, "valid")?.truthy() {
        return Err(StatsError::ValueError("router run record invalid".into()).into());
    }
    let id = text(active.get("runId"), 80)
        .filter(|id| valid_run_id(id))
        .ok_or_else(|| StatsError::ValueError("invalid router run id".into()))?;
    let stage = text(active.get("stage"), 64).filter(|stage| {
        stage
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && valid_run_id(stage)
    });
    let checkpoint = get(active, "checkpoint");
    let recorded = get(checkpoint, "recordedUnix");
    let live = required(primary, "live")?.truthy();
    let elapsed = age(
        if *recorded == Null && live {
            get(active, "startedUnix")
        } else {
            recorded
        },
        now,
    );
    let recovery = get(get(checkpoint, "evidence"), "recoveryRequired") == &Bool(true);
    pipeline.set("runId", s(id));
    pipeline.set("status", s("unresolved"));
    pipeline.set("stage", stage.as_deref().map_or(Null, s));
    pipeline.set("recoveryRequired", Bool(recovery));
    pipeline.set("ageSeconds", elapsed.map_or(Null, Float));
    let fresh = live || elapsed.is_some_and(|age| age <= MAX_AGE);
    source.set("state", s(if fresh { "live" } else { "stale" }));
    source.set("ageSeconds", elapsed.map_or(Null, Float));
    source.set(
        "detail",
        s("Recorded router checkpoint; live execution is unverified"),
    );
    let stale = !live && elapsed.is_none_or(|age| age > MAX_AGE);
    if stale || (recovery && stage.is_some()) {
        pipeline.set(
            "status",
            s(if stale { "stale" } else { "recovery-required" }),
        );
        let mut steps = required(pipeline, "steps")?.clone();
        if let Array(items) = &mut steps {
            for step in items {
                if stale {
                    step.set("state", s("unknown"));
                } else if required(step, "id")?.as_str() == stage.as_deref() {
                    step.set("state", s("blocked"));
                    break;
                }
            }
        }
        pipeline.set("steps", steps);
    }
    if get(primary, "_verdict").as_str() == Some("unverified") && !recovery {
        pipeline.set("status", s("unknown"));
    }
    Ok(Primary::Checkpoint)
}

// telemetry.py: def _pipeline(now, router=None)
fn live_ids(rows: &Value) -> Outcome<HashSet<String>> {
    let mut ids = HashSet::new();
    let rows = match rows {
        Array(rows) => rows,
        Value::String(_) | Object(_) if !rows.truthy() => return Ok(ids),
        Value::String(_) | Object(_) => {
            return Err(
                StatsError::TypeError("string indices must be integers, not 'str'".into()).into(),
            )
        }
        _ => {
            return Err(StatsError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(rows)
            ))
            .into())
        }
    };
    for row in rows {
        if required(row, "live")?.truthy() {
            let id = required(row, "runId")?;
            if id.truthy() {
                hashable(id)?;
                if let Some(id) = id.as_str() {
                    ids.insert(id.to_owned());
                }
            }
        }
    }
    Ok(ids)
}

// telemetry.py: def _pipeline(now, router=None)
pub fn pipeline<R, S: AsRef<Path> + ?Sized>(
    context: &mut ObservationContext<'_, R, S>,
    home: &Path,
    now: f64,
    router: Option<&Value>,
) -> Outcome<(Value, Value)>
where
    R: FnMut(&CommandSpec) -> CommandOutcome,
{
    let (mut pipeline, mut source) = pipeline_initial();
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
    let primary = required(router, "primary")?;
    let initialized = || router_namespace_initialized(context.root, context.uid).unwrap_or(false);
    match pipeline_primary(&mut pipeline, &mut source, router, primary, now) {
        Ok(Primary::Installing) => {
            source.set("state", s("unavailable"));
            source.set(
                "detail",
                s("Router install in progress; route state is verified again when it finishes"),
            );
        }
        Ok(Primary::Listed | Primary::Checkpoint) => (),
        Ok(Primary::Missing) if initialized() => {
            pipeline.set("status", s("idle"));
            source.set("state", s("live"));
            source.set(
                "detail",
                s("No unresolved route record in initialized router journal"),
            );
        }
        Ok(Primary::Missing) => {
            pipeline.set("status", s("unknown"));
            source.set("detail", s("Router journal absent or uninitialized; current route state cannot be verified"));
        }
        Err(_) => {
            source.set("state", s("error"));
            source.set("detail", s("Router state invalid or unreadable"));
            pipeline.set("status", s("unknown"));
        }
    }
    let rows = required(router, "rows")?;
    let ids = live_ids(rows)?;
    let path = home.join(".local/state/codemode-nisi/pending.json");
    let marker = match safe_file(&path, 4096, context.uid) {
        Err(TelemetryError("_RECORDCHANGED")) => {
            (context.sleeper)(0.02);
            safe_file(&path, 4096, context.uid)
        }
        result => result,
    };
    let unreadable = match marker {
        Ok(marker) => {
            pipeline_marker(&mut pipeline, &mut source, primary, &marker, &ids, now).is_err()
        }
        Err(TelemetryError("FILENOTFOUNDERROR")) => false,
        Err(_) => true,
    };
    if unreadable {
        source.set("state", s("error"));
        source.set("detail", s("Nisi marker invalid or unreadable"));
        pipeline.set("pendingMarkerUnreadable", Bool(true));
    }
    let length = match rows {
        Array(items) => items.len(),
        Object(_) => {
            return Err(ProjectionError {
                code: "KEYERROR",
                message: format!("slice(None, {ROUTER_PROJECTED}, None)"),
            })
        }
        _ => 0,
    };
    pipeline.set("pipelines", Array(pipeline_rows(router, now)?));
    let projection = router_projection(router, now, initialized())?;
    let complete =
        required(&projection, "runCountsComplete")?.truthy() && length <= ROUTER_PROJECTED;
    pipeline.set("pipelinesComplete", Bool(complete));
    if matches!(
        required(&source, "state")?.as_str(),
        Some("live" | "recorded")
    ) {
        source.set("observationAgeSeconds", Float(0.0));
    }
    pipeline.set(
        "runsTruncated",
        Bool(router.get("truncated") == Some(&Bool(true)) || length > ROUTER_PROJECTED),
    );
    Ok((pipeline, source))
}
