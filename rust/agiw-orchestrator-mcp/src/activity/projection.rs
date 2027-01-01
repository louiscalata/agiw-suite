use super::{
    age, attempt_id, binding_conflict, client, confidence, empty_usage, equal, field, hex64, host,
    intake_usage, label, label_chars, nonnegative_int, require_get, review_consistency,
    run_evidence, string, valid_id, valid_run_id, valid_stage, ActivityError,
};
use crate::client_models::{fromisoformat, model};
use crate::json::{PyStr, Value};
use crate::py_int::PyInt;
use crate::telemetry_records::{finite, MAX_EXACT_INT};

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    string(field(row, key))
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn safe_status(row: &Value) -> Option<&str> {
    text(row, "status").filter(|s| {
        (1..=64).contains(&s.len())
            && s.as_bytes()[0].is_ascii_uppercase()
            && s.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn role_stage(role: impl PartialEq<&'static str>) -> &'static str {
    if role == "author" {
        "draft"
    } else {
        "review"
    }
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
pub fn role_identity_only(
    backend: &Value,
    role: &PyStr,
    parent_run_id: &PyStr,
) -> Result<Option<Value>, ActivityError> {
    require_get(backend)?;
    Ok(retained_role(backend, role, parent_run_id))
}

// activity.py: def _role_identity_only(backend, role, parent_run_id)
fn retained_role(backend: &Value, role: &PyStr, parent_run_id: &PyStr) -> Option<Value> {
    let row = backend.get("roleEvidence")?.get(role)?;
    let stage = role_stage(role);
    let expected_id = PyStr::from("opencode.advisory:") + parent_run_id + "." + stage;
    if row.get("runId")?.as_pystr()? != &expected_id || text(row, "operation")? != stage {
        return None;
    }
    let requested = model(field(row, "requestedModel")).map_or(Value::Null, Value::string);
    let reported = model(field(row, "reportedModel")).map_or(Value::Null, Value::string);
    Some(Value::object(vec![
        ("id", Value::String(expected_id)),
        ("role", Value::string(role)),
        ("model", reported.clone()),
        ("servedModel", reported),
        ("requestedModel", requested),
        (
            "status",
            Value::string(safe_status(row).unwrap_or("unknown")),
        ),
        ("state", Value::string("unknown")),
        ("elapsedMs", Value::Null),
        ("usage", empty_usage()),
    ]))
}

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
fn measured_usage(usage: &Value, input_key: &str, output_key: &str) -> Option<Value> {
    let inputs = nonnegative_int(usage.get(input_key)?)?;
    let outputs = nonnegative_int(usage.get(output_key)?)?;
    let total = nonnegative_int(usage.get("totalTokens")?)?;
    if inputs + outputs != total {
        return None;
    }
    Some(Value::object(vec![
        ("inputTokens", Value::integer(inputs)),
        ("outputTokens", Value::integer(outputs)),
        ("totalTokens", Value::integer(total)),
    ]))
}

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
pub fn verified_stage_call(
    backend: &Value,
    role: &PyStr,
    parent_run_id: &PyStr,
    common_candidate: &Value,
) -> Result<Option<Value>, ActivityError> {
    require_get(backend)?;
    Ok(stage_call(backend, role, parent_run_id, common_candidate))
}

// activity.py: def _verified_stage_call(backend, role, parent_run_id, common_candidate)
fn stage_call(
    backend: &Value,
    role: &PyStr,
    parent_run_id: &PyStr,
    common_candidate: &Value,
) -> Option<Value> {
    let stages = backend.get("stages")?;
    let selection = backend.get("selection")?;
    let prepare = stages.get("prepare")?;
    let stage = role_stage(role);
    let call_run = parent_run_id.clone() + "." + stage;
    let call_id = PyStr::from("opencode.advisory:") + &call_run;
    let (model_key, task_key) = if role == "author" {
        ("authorModel", "taskFingerprint")
    } else {
        ("reviewerModel", "reviewTaskFingerprint")
    };
    let selected = model(selection.get(model_key)?)?;
    let task = prepare.get(task_key)?;
    if !hex64(task) || !hex64(common_candidate) {
        return None;
    }
    let envelope = stages.get(stage)?;
    if text(envelope, "status")? != "RETURNED"
        || text(envelope, "operation")? != "work"
        || envelope.get("recoveryRequired")? != &Value::Bool(false)
    {
        return None;
    }
    let result = envelope.get("result")?;
    if text(result, "status")? != "RESPONSE_VALIDATED"
        || result.get("runId")?.as_pystr()? != &call_run
        || text(result, "mode")? != stage
        || result.get("accepted")? != &Value::Bool(false)
        || result.get("advisoryOnly")? != &Value::Bool(true)
        || text(result, "outputMode")? != "json_schema"
        || ["checks", "tests", "certification"]
            .iter()
            .any(|key| text(result, key) != Some("NOT_RUN"))
        || result.get("candidateFingerprint")? != common_candidate
    {
        return None;
    }
    let binding = result.get("binding")?;
    if binding.get("runId")?.as_pystr()? != &call_id
        || binding.get("taskFingerprint")? != task
        || binding.get("candidateFingerprint")? != common_candidate
    {
        return None;
    }
    let Value::Array(receipts) = result.get("receipts")? else {
        return None;
    };
    let [receipt] = receipts.as_slice() else {
        return None;
    };
    let retained = backend.get("roleEvidence")?.get(role)?;
    for (key, expected) in [
        ("status", "RESPONSE_VALIDATED"),
        ("requestedModel", selected),
        ("reportedModel", selected),
        ("operation", stage),
        ("taskFingerprint", string(task)?),
        ("candidateFingerprint", string(common_candidate)?),
    ] {
        if text(receipt, key)? != expected || text(retained, key)? != expected {
            return None;
        }
    }
    if receipt.get("runId")?.as_pystr()? != &call_id
        || retained.get("runId")?.as_pystr()? != &call_id
    {
        return None;
    }
    for key in [
        "requestSha256",
        "responseSha256",
        "contentSha256",
        "resultCandidateFingerprint",
    ] {
        if !hex64(receipt.get(key)?) || retained.get(key)? != receipt.get(key)? {
            return None;
        }
    }
    let usage = receipt.get("usage")?;
    if !equal(retained.get("usage")?, usage) {
        return None;
    }
    let usage = measured_usage(usage, "promptTokens", "completionTokens")?;
    let elapsed = receipt.get("elapsedMs")?;
    nonnegative_int(elapsed)?;
    let lifecycle = receipt.get("lifecycle")?;
    if !equal(retained.get("elapsedMs")?, elapsed)
        || !matches!(lifecycle, Value::Object(_))
        || !equal(retained.get("lifecycle")?, lifecycle)
    {
        return None;
    }
    Some(Value::object(vec![
        ("id", Value::String(call_id)),
        ("role", Value::string(role)),
        ("model", Value::string(selected)),
        ("requestedModel", Value::string(selected)),
        ("servedModel", Value::string(selected)),
        ("status", Value::string("RESPONSE_VALIDATED")),
        ("state", Value::string("complete")),
        ("elapsedMs", elapsed.clone()),
        ("usage", usage),
    ]))
}

// activity.py: def _completion_evidence(value)
fn exact_keys(value: &Value, keys: &[&str]) -> bool {
    matches!(value, Value::Object(fields) if fields.len() == keys.len())
        && keys.iter().all(|key| value.contains_key(key))
}

// activity.py: def _completion_evidence(value)
pub fn completion_evidence(value: &Value) -> Option<Value> {
    if !exact_keys(
        value,
        &[
            "kind",
            "verdict",
            "code",
            "criteriaTotal",
            "criteriaVerified",
            "criteriaUnassessed",
            "verifiedCriterionIndices",
            "evidenceFingerprint",
            "progressStatus",
            "stopReason",
            "dispatchAuthorized",
            "workflowAcceptance",
            "releaseAcceptance",
        ],
    ) {
        return None;
    }
    let total = nonnegative_int(value.get("criteriaTotal")?)?;
    let verified = nonnegative_int(value.get("criteriaVerified")?)?;
    let unassessed = nonnegative_int(value.get("criteriaUnassessed")?)?;
    if total > 64 || verified + unassessed != total {
        return None;
    }
    let verdict = if verified == 0 {
        "UNVERIFIED"
    } else if verified == total {
        "VERIFIED"
    } else {
        "PARTIAL"
    };
    let code = text(value, "code")?;
    let progress = text(value, "progressStatus")?;
    let stop_reason = if progress == "NO_PROGRESS" {
        Value::string("NO_PROGRESS")
    } else {
        Value::Null
    };
    if text(value, "kind")? != "agiw.completion-evidence.v1"
        || text(value, "verdict")? != verdict
        || !matches!(
            code,
            "COVERAGE_ASSESSED"
                | "INPUT_INVALID"
                | "VALIDATION_UNBOUND"
                | "TEST_EVIDENCE_INVALID"
                | "LITERAL_EVIDENCE_INVALID"
                | "EVIDENCE_GATE_UNAVAILABLE"
        )
        || !matches!(
            progress,
            "HISTORY_UNKNOWN"
                | "HISTORY_UNTRUSTED"
                | "NO_PRIOR_MATCH"
                | "SAME_RUN_REPLAY"
                | "NO_PROGRESS"
        )
        || value.get("dispatchAuthorized")? != &Value::Bool(false)
        || text(value, "workflowAcceptance")? != "NOT_ESTABLISHED"
        || text(value, "releaseAcceptance")? != "NOT_ESTABLISHED"
        || value.get("stopReason")? != &stop_reason
    {
        return None;
    }
    let fingerprint = value.get("evidenceFingerprint")?;
    if code == "COVERAGE_ASSESSED" {
        if total == 0 || !hex64(fingerprint) {
            return None;
        }
    } else if verified != 0 || progress != "HISTORY_UNKNOWN" || fingerprint != &Value::Null {
        return None;
    }
    let Value::Array(indices) = value.get("verifiedCriterionIndices")? else {
        return None;
    };
    if indices.len() != verified as usize {
        return None;
    }
    let mut previous = -1;
    for value in indices {
        let index = nonnegative_int(value)?;
        if index <= previous || index >= total {
            return None;
        }
        previous = index;
    }
    Some(Value::object(vec![
        ("verdict", Value::string(verdict)),
        ("code", Value::string(code)),
        ("criteriaTotal", Value::integer(total)),
        ("criteriaVerified", Value::integer(verified)),
        ("criteriaUnassessed", Value::integer(unassessed)),
        ("progressStatus", Value::string(progress)),
        ("stopReason", stop_reason),
    ]))
}

// activity.py: def _completion_owner_bound(record, result, run_id, status)
pub fn completion_owner_bound(
    record: &Value,
    result: &Value,
    run_id: impl Into<PyStr>,
    status: &str,
) -> Result<bool, ActivityError> {
    require_get(record)?;
    let digest = field(record, "inputSha256");
    if !exact_keys(
        record,
        &[
            "schemaVersion",
            "runId",
            "inputSha256",
            "result",
            "exitCode",
            "stage",
            "checkpoint",
            "finishedUnix",
        ],
    ) || record.get("schemaVersion") != Some(&Value::integer(1))
        || record.get("exitCode") != Some(&Value::integer(0))
        || !hex64(digest)
    {
        return Ok(false);
    }
    require_get(result)?;
    Ok(result.get("requestSha256") == Some(digest)
        && field(result, "runId").as_pystr() == Some(&run_id.into())
        && result.get("schemaVersion") == Some(&Value::integer(1))
        && status == "RESPONSE_VALIDATED"
        && result.get("advisoryOnly") == Some(&Value::Bool(true))
        && [
            "accepted",
            "authorizing",
            "filesApplied",
            "recoveryRequired",
        ]
        .iter()
        .all(|key| result.get(key) == Some(&Value::Bool(false)))
        && text(result, "tests") == Some("NOT_RUN")
        && text(result, "certification") == Some("NOT_RUN")
        && text(record, "stage").is_some_and(valid_stage)
        && finite(field(record, "finishedUnix")))
}

// activity.py: def _project_archive(record, now)
fn archive_role(backend: &Value, role: &str, run_id: &str, digest: &Value) -> Option<Value> {
    let retained = field(field(backend, "roleEvidence"), role);
    let nested = field(field(field(backend, "stages"), role_stage(role)), "result");
    if binding_conflict(retained, run_id, digest)
        || binding_conflict(nested, run_id, digest)
        || matches!(nested.get("receipts"), Some(Value::Array(rows))
            if rows.iter().any(|row| binding_conflict(row, run_id, digest)))
    {
        return None;
    }
    let role = PyStr::from(role);
    let run_id = PyStr::from(run_id);
    stage_call(
        backend,
        &role,
        &run_id,
        field(backend, "candidateFingerprint"),
    )
    .or_else(|| retained_role(backend, &role, &run_id))
}

// activity.py: def _project_archive(record, now)
fn archive_intake(intake: &Value, choice: &Value, route_state: &Value) -> Option<Value> {
    let selected = model(intake.get("model")?)?;
    let status = safe_status(intake)?;
    let state = if status == "JUDGED" {
        "complete"
    } else {
        "unknown"
    };
    let decision = Value::object(vec![
        ("choice", choice.clone()),
        ("routeState", route_state.clone()),
        (
            "confidence",
            confidence(field(field(intake, "route"), "confidence")),
        ),
    ]);
    Some(Value::object(vec![
        ("id", Value::Null),
        ("role", Value::string("intake")),
        ("model", Value::string(selected)),
        ("requestedModel", Value::Null),
        ("servedModel", Value::string(selected)),
        ("status", Value::string(status)),
        ("state", Value::string(state)),
        (
            "elapsedMs",
            nonnegative_int(field(intake, "elapsed_ms")).map_or(Value::Null, Value::integer),
        ),
        ("decision", decision),
        ("usage", intake_usage(field(intake, "usage"))),
    ]))
}

// activity.py: def _project_archive(record, now)
pub fn project_archive(record: &Value, now: f64) -> Result<Option<Value>, ActivityError> {
    require_get(record)?;
    let Some(run_id) = text(record, "runId").filter(|id| valid_run_id(id)) else {
        return Ok(None);
    };
    let result = field(record, "result");
    if text(result, "kind") != Some("codemode.router.v1") || text(result, "runId") != Some(run_id) {
        return Ok(None);
    }
    let status = safe_status(result).unwrap_or("unknown");
    let digest = field(record, "inputSha256");
    let contradictory = result
        .get("requestSha256")
        .is_some_and(|v| !equal(v, digest))
        || result
            .get("attemptId")
            .is_some_and(|v| *v != attempt_id(run_id, digest));
    let stages = field(result, "stages");
    let backend = field(stages, "backend");
    let intake = [
        field(result, "intake"),
        field(field(backend, "stages"), "intake"),
        field(stages, "intake"),
    ]
    .into_iter()
    .find(|value| matches!(value, Value::Object(_)))
    .unwrap_or(const { &Value::Null });
    let route = field(intake, "route");
    let choice = label(field(route, "choice"));
    let decision = field(intake, "decision");
    let route_state = if choice != Value::Null && decision.get("route") == Some(&choice) {
        label(field(decision, "route_state"))
    } else {
        label(field(route, "route_state"))
    };
    let mut calls = Vec::new();
    if !contradictory {
        for role in ["author", "reviewer"] {
            if let Some(call) = archive_role(backend, role, run_id, digest) {
                calls.push(call);
            }
        }
        if !binding_conflict(intake, run_id, digest) {
            if let Some(call) = archive_intake(intake, &choice, &route_state) {
                calls.push(call);
            }
        }
    }
    let digest = if contradictory { &Value::Null } else { digest };
    let completion_bound =
        !contradictory && completion_owner_bound(record, result, run_id, status)?;
    let completion = if completion_bound {
        completion_evidence(field(result, "completionEvidence"))
    } else {
        None
    };
    let completion_source = if completion.is_some() {
        Value::string("router-archive")
    } else {
        Value::Null
    };
    let finished = field(record, "finishedUnix");
    let stage = text(record, "stage").filter(|s| valid_stage(s));
    let row = Value::object(vec![
        ("runId", Value::string(run_id)),
        ("stage", stage.map_or(Value::Null, Value::string)),
        ("status", Value::string(status)),
        ("activity", Value::string("completed")),
        (
            "recordedAt",
            if finite(finished) {
                finished.clone()
            } else {
                Value::Null
            },
        ),
        ("ageSeconds", age(finished, now)),
        ("routeChoice", choice),
        ("routeState", route_state),
        ("hostAcceptance", Value::Null),
        ("reviewConsistency", review_consistency(stages)),
        ("completionEvidence", completion.unwrap_or(Value::Null)),
        ("completionEvidenceSource", completion_source),
        (
            "testsStatus",
            if completion_bound {
                Value::string("NOT_RUN")
            } else {
                Value::Null
            },
        ),
        ("client", client(field(result, "client"))),
        ("host", host(field(result, "selectedHost"))),
        ("calls", Value::Array(calls)),
        ("usage", empty_usage()),
        ("source", Value::string("router-archive")),
        (
            "_routerRequestSha256",
            if hex64(digest) {
                digest.clone()
            } else {
                Value::Null
            },
        ),
    ]);
    run_evidence(row, digest).map(Some)
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_call(row: &Value, run_id: &str, digest: &Value, decision: &Value) -> Option<Value> {
    let role = text(row, "role").filter(|s| label_chars(s, 32))?;
    let reported = model(field(row, "reportedModel"));
    let requested = model(field(row, "requestedModel"));
    if reported.is_none() && requested.is_none() {
        return None;
    }
    let call_id = text(field(row, "bindings"), "runId").filter(|id| valid_id(id, 180));
    if matches!(role, "author" | "reviewer") {
        if call_id? != format!("opencode.advisory:{run_id}.{}", role_stage(role)) {
            return None;
        }
    } else if let Some(id) = call_id {
        if id != run_id
            && id != format!("jev.intake:{run_id}")
            && id != format!("opencode.advisory:{run_id}.intake")
        {
            return None;
        }
    }
    if binding_conflict(row, run_id, digest) {
        return None;
    }
    let status = safe_status(row).unwrap_or("unknown");
    let usage = field(row, "usage");
    let usage = if reported.is_some() && usage.get("complete") == Some(&Value::Bool(true)) {
        measured_usage(usage, "inputTokens", "outputTokens").unwrap_or_else(empty_usage)
    } else {
        empty_usage()
    };
    let state = if reported.is_some() && !matches!(status, "NOT_RUN" | "ERROR" | "unknown") {
        "complete"
    } else {
        "unknown"
    };
    let mut call = Value::object(vec![
        ("id", call_id.map_or(Value::Null, Value::string)),
        ("parentRunId", Value::string(run_id)),
        ("role", Value::string(role)),
        ("model", reported.map_or(Value::Null, Value::string)),
        ("servedModel", reported.map_or(Value::Null, Value::string)),
        (
            "requestedModel",
            requested.map_or(Value::Null, Value::string),
        ),
        ("state", Value::string(state)),
        ("status", Value::string(status)),
        (
            "elapsedMs",
            nonnegative_int(field(row, "elapsedMs")).map_or(Value::Null, Value::integer),
        ),
        ("startedAt", Value::Null),
        ("finishedAt", Value::Null),
        ("usage", usage),
    ]);
    if role == "intake" {
        call.set("decision", decision.clone());
    }
    Some(call)
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_clock(clock: &str, zone: bool) -> Option<String> {
    let extended = clock.as_bytes().get(2) == Some(&b':');
    let widths = if extended { [2, 5, 8] } else { [2, 4, 6] };
    for width in widths {
        let (prefix, rest) = clock.split_at_checked(width)?;
        if rest.is_empty() {
            return Some(prefix.to_owned());
        }
        let fraction = if let Some(fraction) = rest.strip_prefix(['.', ',']) {
            fraction
        } else if rest.len() == 1 {
            return (!zone || rest == "\0").then(|| prefix.to_owned());
        } else if width < widths[2] {
            continue;
        } else if extended {
            rest.strip_prefix(':')?
        } else {
            rest
        };
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0
            || digits < fraction.len()
                && (digits < 6 || zone && !fraction[digits..].starts_with('\0'))
        {
            return None;
        }
        return Some(format!("{prefix}.{}", &fraction[..digits.min(6)]));
    }
    None
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_isoformat(value: &str) -> Option<(i64, Option<i64>)> {
    if let Some(parsed) = fromisoformat(value) {
        return Some(parsed);
    }
    let end = match value.as_bytes() {
        [_, _, _, _, b'W', _, _, tail @ ..] => {
            let digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 1 || digits > 0 && digits.is_multiple_of(2) {
                8
            } else {
                7
            }
        }
        [_, _, _, _, b'-', b'W', _, _, b'-', _, next, ..] if !next.is_ascii_digit() => 10,
        [_, _, _, _, b'-', b'W', ..] => 8,
        [_, _, _, _, b'-', ..] => 10,
        _ => 8,
    };
    let (date, tail) = value.split_at_checked(end)?;
    let (_, time) = crate::json::text::split_first(tail)?;
    let (clock, zone) = time.split_at(time.find(['+', '-'])?);
    let (sign, offset) = zone.split_at(1);
    let clock = receipt_clock(clock, false)?;
    let offset = receipt_clock(offset, true)?;
    fromisoformat(&format!("{date}T{clock}{sign}{offset}"))
}

// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_timestamp(value: &str) -> Option<f64> {
    let (wall, zone) = receipt_isoformat(&value.replace('Z', "+00:00"))?;
    let micros = i128::from(wall - zone?);
    if micros.abs() <= MAX_EXACT_INT {
        Some(micros as f64 / 1_000_000.0)
    } else {
        PyInt::from_i128(micros).true_divide(&PyInt::from_i128(1_000_000))
    }
}

// activity.py: def _project_monitor_receipt(receipt, now)
pub fn project_monitor_receipt(receipt: &Value, now: f64) -> Result<Option<Value>, ActivityError> {
    require_get(receipt)?;
    if text(receipt, "kind") != Some("codemode.monitor.run-receipt.v1")
        || !equal(field(receipt, "schemaVersion"), &Value::integer(1))
    {
        return Ok(None);
    }
    let Some(run_id) = text(receipt, "runId").filter(|id| valid_run_id(id)) else {
        return Ok(None);
    };
    let digest = field(field(receipt, "bindings"), "routerRequestSha256");
    let route = field(receipt, "route");
    let owner = field(receipt, "ownerDecision");
    let intake = field(receipt, "intakeDecision");
    let review = field(receipt, "review");
    if ![route, owner, intake, review]
        .into_iter()
        .all(|v| matches!(v, Value::Object(_)))
    {
        return Ok(None);
    }
    let choice = label(field(intake, "route"));
    let route_state = label(field(intake, "routeState"));
    let route_confidence = confidence(field(intake, "confidence"));
    let decision = Value::object(vec![
        ("choice", choice.clone()),
        ("routeState", route_state.clone()),
        ("confidence", route_confidence.clone()),
    ]);
    let mut calls = Vec::new();
    let digest = if binding_conflict(receipt, run_id, digest) {
        &Value::Null
    } else {
        if let Some(Value::Array(rows)) = receipt.get("calls") {
            calls.extend(
                rows.iter()
                    .take(8)
                    .filter_map(|row| receipt_call(row, run_id, digest, &decision)),
            );
        }
        digest
    };
    let finished = field(receipt, "finishedAt")
        .as_pystr()
        .and_then(PyStr::isoformat_text)
        .as_deref()
        .and_then(receipt_timestamp)
        .map_or(Value::Null, Value::Float);
    let contradiction = match review.get("summaryContradictsEmptyFindings") {
        Some(Value::Bool(b)) => Value::Bool(*b),
        _ => Value::Null,
    };
    let row = Value::object(vec![
        ("runId", Value::string(run_id)),
        ("stage", Value::string("completed")),
        (
            "status",
            Value::string(safe_status(route).unwrap_or("unknown")),
        ),
        (
            "hostAcceptance",
            Value::string(safe_status(owner).unwrap_or("unknown")),
        ),
        ("activity", Value::string("completed")),
        ("client", client(field(route, "client"))),
        ("recordedAt", finished.clone()),
        ("ageSeconds", age(&finished, now)),
        ("routeChoice", choice),
        ("routeState", route_state),
        ("routeConfidence", route_confidence),
        (
            "reviewFindings",
            nonnegative_int(field(review, "structuredFindingCount"))
                .map_or(Value::Null, Value::integer),
        ),
        ("reviewSummaryContradiction", contradiction),
        (
            "note",
            Value::string("Owner decision is separate from router status"),
        ),
        ("calls", Value::Array(calls)),
        ("usage", empty_usage()),
        ("source", Value::string("monitor-receipt")),
        (
            "_routerRequestSha256",
            if hex64(digest) {
                digest.clone()
            } else {
                Value::Null
            },
        ),
    ]);
    run_evidence(row, digest).map(Some)
}
