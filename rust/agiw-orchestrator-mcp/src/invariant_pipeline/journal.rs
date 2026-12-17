use super::*;
use crate::mem_guard_common::number_in;
use crate::telemetry_records::{age, integer};
use std::collections::HashMap;

// invariant_pipeline.py: def jobs(mode=None)
fn initial() -> (Value, Value) {
    (
        Value::object(vec![
            ("schemaVersion", num(1)),
            ("journal", s("absent")),
            ("complete", Bool(false)),
            ("inFlight", Array(vec![])),
            ("recent", Array(vec![])),
            ("lastSuccess", Null),
            ("unsettled", Null),
            ("clientsRecent", Object(vec![])),
        ]),
        Value::object(vec![
            ("id", s("windows-jobs")),
            ("label", s("Windows jobs")),
            ("state", s("unavailable")),
            ("ageSeconds", Null),
            (
                "detail",
                s("No Windows job has been journaled on this Mac yet"),
            ),
        ]),
    )
}

// invariant_pipeline.py: def jobs(mode=None)
pub fn jobs(mode: Option<&str>) -> (Value, Value) {
    if mode == Some("missing") {
        return initial();
    }
    if matches!(mode, Some("unreadable" | "hidden")) {
        let (mut summary, mut source) = initial();
        summary.set("journal", s("invalid"));
        update(
            &mut source,
            [
                ("state", s("error")),
                (
                    "detail",
                    s("Windows job journal is unreadable or not owner-private"),
                ),
            ],
        );
        return (summary, source);
    }
    let offset = match mode {
        Some("stale") => -600.,
        Some("future") => 600.,
        _ => -1.,
    };
    let record = Value::object(vec![
        ("v", num(1)),
        ("event", s("enqueued")),
        (
            "id",
            Value::string(format!("mac-20260925-080000-{}", "a".repeat(32))),
        ),
        ("unix", Float(NOW + offset)),
        ("model", s(MODEL)),
        ("timeout", num(60)),
        ("pid", num(99)),
    ]);
    let mut rows = vec![record.clone()];
    match mode {
        Some("malformed") => rows[0] = Null,
        Some("partial") => rows.push(Null),
        Some("partial-success") => {
            let mut result = record;
            update(
                &mut result,
                [
                    ("event", s("result")),
                    ("status", s("success")),
                    ("elapsedSeconds", num(1)),
                ],
            );
            rows.extend([result, Null]);
        }
        Some("capped") => {
            rows.splice(..0, vec![Object(vec![]); 2001]);
        }
        _ => {}
    }
    let (mut summary, source) = windows_jobs(&rows);
    if mode == Some("stale") {
        summary.set("observationAgeSeconds", num(600));
    }
    (summary, source)
}

#[derive(Default)]
struct Job<'a> {
    enqueue: Option<&'a Value>,
    result: Option<&'a Value>,
}

// telemetry_windows_evidence.py: def _windows_job_evidence(job)
fn evidence(row: &mut Value, record: &Value, success: bool) {
    row.set("client", get(record, "client").clone());
    row.set(
        "lane",
        match text(get(record, "lane")) {
            Some("amd") => s("fast"),
            Some("bionic") => s("deep"),
            _ => Null,
        },
    );
    for (speed, count) in [
        ("predictedPerSecond", "completionTokens"),
        ("promptPerSecond", "promptTokens"),
    ] {
        let tokens = integer(record.get(count), 0, i128::from(i32::MAX));
        let rate = if success && get(row, "elapsedSeconds").truthy() && tokens != Some(0) {
            number_in(record.get(speed), 0., 1e6)
        } else {
            None
        };
        row.set(speed, rate.map_or(Null, Float));
        row.set(count, tokens.map_or(Null, Value::integer));
    }
    for key in [
        "draftN",
        "draftNAccepted",
        "draftAcceptanceRate",
        "fallbackReason",
    ] {
        row.set(key, Null);
    }
    row.set("flags", Array(vec![]));
}

// telemetry.py: def _windows_jobs(now)
pub fn windows_jobs(rows: &[Value]) -> (Value, Value) {
    let mut complete = rows.len() <= 2000;
    let mut latest: Option<f64> = None;
    let mut positions = HashMap::new();
    let mut jobs = Vec::new();
    for row in &rows[rows.len().saturating_sub(2000)..] {
        let (Some(id), Some(at)) = (text(get(row, "id")), number_in(row.get("unix"), 0., NOW))
        else {
            complete = false;
            continue;
        };
        latest = Some(latest.map_or(at, |v| v.max(at)));
        let i = *positions.entry(id).or_insert_with(|| {
            jobs.push(Job::default());
            jobs.len() - 1
        });
        match text(get(row, "event")) {
            Some("enqueued") => jobs[i].enqueue = Some(row),
            Some("result")
                if matches!(
                    text(get(row, "status")),
                    Some("success" | "cancelled" | "error")
                ) =>
            {
                jobs[i].result = Some(row)
            }
            _ => complete = false,
        }
    }
    let mut flight = vec![];
    let mut recent = vec![];
    let mut success = Null;
    for job in jobs {
        let Some(record) = job.result.or(job.enqueue) else {
            continue;
        };
        let elapsed = NOW - number(record.get("unix")).expect("job time");
        let timeout = integer(record.get("timeout"), 1, 600).unwrap_or(600);
        let mut row = Value::object(vec![("id", get(record, "id").clone())]);
        if job.result.is_none() && elapsed <= timeout as f64 + 30. {
            update(
                &mut row,
                [
                    ("model", get(record, "model").clone()),
                    ("ageSeconds", Float(elapsed)),
                    ("timeoutSeconds", Value::integer(timeout)),
                    ("cancelRequested", Bool(false)),
                ],
            );
            evidence(&mut row, record, false);
            flight.push(row);
        } else {
            let state = text(get(record, "status")).unwrap_or("unresolved");
            update(
                &mut row,
                [
                    ("state", s(state)),
                    ("model", get(record, "model").clone()),
                    (
                        "elapsedSeconds",
                        number_in(record.get("elapsedSeconds"), 0., 86400.).map_or(Null, Float),
                    ),
                    ("ageSeconds", Float(elapsed)),
                ],
            );
            evidence(&mut row, record, state == "success");
            if state == "success"
                && number(success.get("ageSeconds")).is_none_or(|age| elapsed < age)
            {
                success = row.clone();
            }
            if elapsed <= 1800. {
                recent.push(row);
            }
        }
    }
    for list in [&mut flight, &mut recent] {
        list.sort_by(|a, b| {
            number(a.get("ageSeconds"))
                .partial_cmp(&number(b.get("ageSeconds")))
                .expect("job age")
        });
    }
    let open = flight.len();
    let (state, detail) = if !complete {
        (
            "error",
            "Journal read incomplete or contains invalid records".into(),
        )
    } else if open > 0 {
        (
            "live",
            format!(
                "{open} Windows job{} in flight",
                if open == 1 { "" } else { "s" }
            ),
        )
    } else if success.truthy() {
        (
            "recorded",
            "Last journaled Windows result validated; no job in flight".into(),
        )
    } else {
        (
            "recorded",
            "Windows jobs journaled; no validated result yet".into(),
        )
    };
    let clipped = recent.len() > 10;
    recent.truncate(10);
    flight.truncate(8);
    let mut clients = Object(vec![]);
    for row in &recent {
        let name = text(get(row, "client")).unwrap_or("unknown");
        clients.set(
            name,
            Value::integer(integer(clients.get(name), 0, 10).unwrap_or(0) + 1),
        );
    }
    let (mut summary, mut source) = initial();
    update(
        &mut summary,
        [
            ("journal", s(if complete { "recorded" } else { "invalid" })),
            ("observationAgeSeconds", Float(0.)),
            ("inFlight", Array(flight)),
            ("recent", Array(recent)),
            ("complete", Bool(complete)),
            ("lastSuccess", success),
            ("unsettled", if complete { num(open) } else { Null }),
            ("clientsRecent", clients),
            (
                "availability",
                Value::object(vec![(
                    "state",
                    s(if complete { "available" } else { "unknown" }),
                )]),
            ),
            ("liveAvailable", Bool(complete)),
            ("projectionComplete", Bool(open <= 8 && !clipped)),
            ("truncated", Bool(open > 8 || clipped)),
            ("inFlightTruncated", Bool(open > 8)),
            ("recentTruncated", Bool(clipped)),
        ],
    );
    update(
        &mut source,
        [
            ("state", s(state)),
            (
                "ageSeconds",
                latest
                    .and_then(|at| age(&Float(at), NOW))
                    .map_or(Null, Float),
            ),
            ("observationAgeSeconds", Float(0.)),
            ("observedAgeSeconds", Float(0.)),
            ("complete", Bool(complete)),
            ("detail", Value::string(detail)),
        ],
    );
    (summary, source)
}
