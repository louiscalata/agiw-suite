mod active;
mod history;
mod projection;
mod readers;

pub use active::*;
pub use history::*;
pub use projection::*;
pub use readers::*;

use crate::eci_fast_check::values::get as field;
use crate::fleet_state::{equal, text as string};
use crate::inference_stats::type_name;
use crate::json::Value::{self, Array, Bool, Float, Null};
use crate::machine_state::CLOCK_SKEW_SECONDS;
use crate::python_str::isspace;
use crate::telemetry_records::{self, finite, finite_number, MAX_EXACT_INT};

pub const ROUTER_READER_CONTRACT: &str = "codemode.router.readers.v2";
pub const RUN_EVIDENCE_MAX_AGE: f64 = 3.0;
const MAX_RUNS: usize = 12;
const MAX_AGE: f64 = 300.0;
const CONSISTENCY_STATUS: [&str; 2] = ["SUMMARY_REPORTS_DEFECT", "SUMMARY_MAY_REPORT_DEFECT"];

// activity.py: def _live_rows(now)
fn missing_get(value: &Value) -> ActivityError {
    ActivityError {
        code: "ATTRIBUTEERROR",
        message: format!("'{}' object has no attribute 'get'", type_name(value)),
    }
}

// activity.py: def _project_archive(record, now)
fn require_get(value: &Value) -> Result<(), ActivityError> {
    if matches!(value, Value::Object(_)) {
        Ok(())
    } else {
        Err(missing_get(value))
    }
}

// activity.py: def _age(timestamp, now)
fn number(value: &Value) -> Option<f64> {
    finite_number(value, f64::MIN, f64::MAX)
}

// activity.py: def _age(timestamp, now)
fn rounded(duration: f64) -> f64 {
    telemetry_records::age(&Float(0.0), duration).expect("nonnegative age")
}

// activity.py: def _age(timestamp, now)
pub fn age(timestamp: &Value, now: f64) -> Value {
    match number(timestamp) {
        Some(stamp) if stamp > now + 2.0 => Null,
        Some(stamp) if now > stamp => Float(rounded(now - stamp)),
        Some(_) => Float(0.0),
        None => Null,
    }
}

// activity.py: def _label(value)
fn label_chars(text: &str, limit: usize) -> bool {
    (1..=limit).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn valid_id(text: &str, limit: usize) -> bool {
    label_chars(text, limit) && text.as_bytes()[0].is_ascii_alphanumeric()
}

// activity.py: def _read_actives()
fn valid_run_id(text: &str) -> bool {
    valid_id(text, 80)
}

// activity.py: def _active_rows(sampled)
fn valid_stage(text: &str) -> bool {
    label_chars(text, 64) && text.as_bytes()[0].is_ascii_alphabetic()
}

// activity.py: def _label(value)
pub fn label(value: &Value) -> Value {
    string(value)
        .filter(|s| label_chars(s, 64))
        .map_or(Null, Value::string)
}

// activity.py: def _active_rows(sampled)
fn client(value: &Value) -> Value {
    match string(value) {
        Some("codex" | "claude" | "opencode") => value.clone(),
        _ => Null,
    }
}

// activity.py: def _active_rows(sampled)
fn host(value: &Value) -> Value {
    match string(value) {
        Some("mac" | "windows") => value.clone(),
        _ => Null,
    }
}

// activity.py: def _review_consistency(stages)
pub fn review_consistency(stages: &Value) -> Value {
    for stage in ["backend", "macReturn"] {
        let record = field(field(stages, stage), "reviewConsistency");
        let status = field(record, "status");
        if !string(status).is_some_and(|s| CONSISTENCY_STATUS.contains(&s)) {
            continue;
        }
        let evidence: String = string(field(record, "evidence"))
            .unwrap_or_default()
            .split(|c: char| isspace(c) || c.is_ascii_control())
            .filter(|word| !word.is_empty())
            .enumerate()
            .flat_map(|(index, word)| (index != 0).then_some(' ').into_iter().chain(word.chars()))
            .take(160)
            .collect();
        return Value::object(vec![
            ("status", status.clone()),
            ("rule", label(field(record, "rule"))),
            (
                "evidence",
                if evidence.is_empty() {
                    Null
                } else {
                    Value::String(evidence)
                },
            ),
            ("stage", Value::string(stage)),
        ]);
    }
    Null
}

// activity.py: def _confidence(value)
pub fn confidence(value: &Value) -> Value {
    if finite_number(value, 0.0, 1.0).is_some() {
        value.clone()
    } else {
        Null
    }
}

// activity.py: def _nonnegative_int(value)
pub fn nonnegative_int(value: &Value) -> Option<i128> {
    telemetry_records::integer(Some(value), 0, MAX_EXACT_INT)
}

// activity.py: def _run_evidence(row, digest)
fn empty_usage() -> Value {
    Value::object(vec![
        ("inputTokens", Null),
        ("outputTokens", Null),
        ("totalTokens", Null),
    ])
}

// activity.py: def _intake_usage(usage)
pub fn intake_usage(usage: &Value) -> Value {
    let mut result = empty_usage();
    result.set("totalSource", Null);
    let Some((inputs, outputs)) = nonnegative_int(field(usage, "input_tokens"))
        .zip(nonnegative_int(field(usage, "output_tokens")))
    else {
        return result;
    };
    let total = inputs + outputs;
    if total > MAX_EXACT_INT {
        return result;
    }
    let source = match usage.get("total_tokens") {
        Some(reported) if nonnegative_int(reported) != Some(total) => return result,
        Some(_) => "explicit_total",
        None => "sum_of_reported_input_output",
    };
    result.set("inputTokens", Value::integer(inputs));
    result.set("outputTokens", Value::integer(outputs));
    result.set("totalTokens", Value::integer(total));
    result.set("totalSource", Value::string(source));
    result
}

// activity.py: def _hex64(value)
pub fn hex64(value: &Value) -> bool {
    string(value).is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

// activity.py: def _attempt_id(run_id, digest)
pub fn attempt_id(run_id: &str, digest: &Value) -> Value {
    match string(digest) {
        Some(hash) if hex64(digest) => Value::String(format!("{run_id}:{hash}")),
        _ => Null,
    }
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn unambiguous(text: &str) -> bool {
    !text.contains(char::REPLACEMENT_CHARACTER)
}

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
fn unambiguous_evidence(value: &Value) -> bool {
    match value {
        Value::String(s) => unambiguous(s),
        Array(items) => items.iter().all(unambiguous_evidence),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, value)| unambiguous(key) && unambiguous_evidence(value)),
        _ => true,
    }
}

// activity.py: def _binding_conflict(value, run_id, digest)
fn evidence_matches(value: &Value, expected: &Value) -> bool {
    equal(value, expected) && (std::ptr::eq(value, expected) || unambiguous_evidence(value))
}

// activity.py: def _binding_conflict(value, run_id, digest)
pub fn binding_conflict(value: &Value, run_id: &str, digest: &Value) -> bool {
    let attempt = attempt_id(run_id, digest);
    [value, field(value, "bindings"), field(value, "binding")]
        .iter()
        .any(|binding| {
            binding
                .get("parentRunId")
                .is_some_and(|id| !unambiguous(run_id) || string(id) != Some(run_id))
                || binding
                    .get("routerRequestSha256")
                    .is_some_and(|v| !evidence_matches(v, digest))
                || binding
                    .get("attemptId")
                    .is_some_and(|v| !evidence_matches(v, &attempt))
        })
}

// activity.py: def _run_evidence(row, digest)
pub fn run_evidence(mut row: Value, digest: &Value) -> Result<Value, ActivityError> {
    let run_id = row.get("runId").expect("runId").clone();
    let attempt = attempt_id(string(&run_id).expect("run name"), digest);
    row.set("attemptId", attempt.clone());
    let mut reported = 0;
    let mut measured = 0;
    if let Value::Object(fields) = &mut row {
        if let Some((_, Array(calls))) = fields.iter_mut().find(|(key, _)| key == "calls") {
            reported = calls.len();
            for call in calls {
                call.set("parentRunId", run_id.clone());
                call.set("attemptId", attempt.clone());
                if attempt == Null {
                    call.set("usage", empty_usage());
                    call.set("state", Value::string("unknown"));
                }
                if let Some(usage) = call.get("usage") {
                    require_get(usage)?;
                    if field(usage, "totalTokens") != &Null {
                        measured += 1;
                    }
                }
            }
        }
    }
    let detail = if attempt == Null {
        "Attempt binding unavailable; whole-run totals unknown"
    } else {
        "No independent expected-call manifest; whole-run totals unknown"
    };
    row.set(
        "usageCoverage",
        Value::object(vec![
            ("scope", Value::string("reported-calls-only")),
            ("reportedCallCount", Value::integer(reported as i128)),
            ("measuredCallCount", Value::integer(measured)),
            ("expectedCallCount", Null),
            ("complete", Bool(false)),
            ("detail", Value::string(detail)),
        ]),
    );
    let slots = [
        ("jev", "pre", "Complete Jev pre-analysis"),
        ("nisi", "journal", "Nisi journal"),
        ("jev", "post", "Complete Jev post-analysis"),
    ]
    .into_iter()
    .map(|(tool, phase, name)| {
        Value::object(vec![
            ("tool", Value::string(tool)),
            ("phase", Value::string(phase)),
            ("runId", run_id.clone()),
            ("attemptId", attempt.clone()),
            ("state", Value::string("unavailable")),
            ("evidenced", Bool(false)),
            (
                "detail",
                Value::String(format!(
                    "NOT AVAILABLE YET: {name} producer is not connected"
                )),
            ),
        ])
    })
    .collect();
    row.set("analysisSlots", Array(slots));
    Ok(row)
}

// activity.py: def current_run_evidence(evidence, now)
pub fn current_run_evidence(evidence: &Value, now: f64) -> Value {
    let observed = field(evidence, "observedAt");
    let stamp = number(observed);
    let fresh =
        stamp.is_some_and(|t| (-CLOCK_SKEW_SECONDS..=RUN_EVIDENCE_MAX_AGE).contains(&(now - t)));
    let counts = field(evidence, "counts");
    let count = nonnegative_int(field(counts, "running"))
        .zip(nonnegative_int(field(counts, "queued")))
        .map(|(running, queued)| running + queued)
        .filter(|total| *total <= MAX_EXACT_INT);
    let complete = fresh
        && field(evidence, "complete") == &Bool(true)
        && count.is_some()
        && nonnegative_int(field(counts, "unresolved")) == Some(0);
    let reason = if complete {
        "Fresh complete router inventory"
    } else if stamp.is_none() {
        "Run inventory timestamp unavailable"
    } else if !fresh {
        "Run inventory stale or clock ahead"
    } else {
        "Run inventory incomplete or unresolved"
    };
    Value::object(vec![
        ("scope", Value::string("router-current-work")),
        ("complete", Bool(complete)),
        (
            "count",
            count.filter(|_| complete).map_or(Null, Value::integer),
        ),
        (
            "running",
            if complete {
                field(counts, "running").clone()
            } else {
                Null
            },
        ),
        (
            "queued",
            if complete {
                field(counts, "queued").clone()
            } else {
                Null
            },
        ),
        (
            "observedAt",
            if finite(observed) {
                observed.clone()
            } else {
                Null
            },
        ),
        (
            "expiresAt",
            stamp.map_or(Null, |t| Float(t + RUN_EVIDENCE_MAX_AGE)),
        ),
        ("reason", Value::string(reason)),
    ])
}
