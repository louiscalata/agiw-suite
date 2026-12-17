use crate::fleet_routing_plan::{WorkerEvidence, MAX_AGE_SECONDS};
use crate::fleet_state::text;
use crate::json::Value;
use crate::mem_guard_common::{int_in, number as numeric};

#[derive(Debug, PartialEq)]
pub struct Assessment {
    pub reason: &'static str,
    pub candidate: Option<WorkerEvidence>,
}

// fleet_windows_admission.py: def _number(x)
fn number(x: Option<&Value>) -> Option<f64> {
    numeric(x).filter(|n| n.is_finite())
}

// fleet_windows_admission.py: def _evidence_problem(evidence, now)
pub fn evidence_problem(evidence: &Value, now: &Value) -> Result<(f64, f64), &'static str> {
    if !matches!(evidence, Value::Object(_)) {
        return Err("evidence-unknown");
    }
    if evidence.get("share_present") != Some(&Value::Bool(true)) {
        return Err("share-missing-or-unknown");
    }
    if evidence.get("transport_bound") != Some(&Value::Bool(true)) {
        return Err("transport-identity-unverified");
    }
    number(Some(now))
        .zip(number(evidence.get("observed_at")))
        .filter(|(now, observed)| (0.0..=MAX_AGE_SECONDS).contains(&(now - observed)))
        .ok_or("observation-stale-or-unknown")
}

// fleet_windows_admission.py: def assess(status, evidence, *, requested_model, job_id, lane, now)
pub fn assess(
    status: &Value,
    evidence: &Value,
    requested_model: &Value,
    job_id: &Value,
    lane: &Value,
    now: &Value,
) -> Assessment {
    let reject = |reason| Assessment {
        reason,
        candidate: None,
    };
    let (now, observed) = match evidence_problem(evidence, now) {
        Ok(pair) => pair,
        Err(reason) => return reject(reason),
    };
    if status.get("schemaVersion") != Some(&Value::integer(1)) {
        return reject("unsupported-status");
    }
    let (
        Some(switch @ Value::Object(_)),
        Some(worker @ Value::Object(_)),
        Some(lanes @ Value::Object(_)),
    ) = (
        status.get("switch"),
        status.get("worker"),
        status.get("lanes"),
    )
    else {
        return reject("malformed-status");
    };
    let yes = Some(&Value::Bool(true));
    if switch.get("state").and_then(text) != Some("on")
        || status.get("usable") != yes
        || worker.get("ok") != yes
    {
        return reject("owner-unavailable");
    }
    let Some(age) = number(worker.get("heartbeatAgeSeconds"))
        .filter(|age| *age >= 0.0 && (0.0..=MAX_AGE_SECONDS).contains(&(age + now - observed)))
    else {
        return reject("heartbeat-stale-or-unknown");
    };
    let Some(row) = text(lane)
        .and_then(|k| lanes.get(k))
        .filter(|r| r.get("up") == yes)
    else {
        return reject("lane-unavailable");
    };
    if text(requested_model).is_none_or(str::is_empty) || row.get("model") != Some(requested_model)
    {
        return reject("advertised-model-mismatch");
    }
    if evidence.get("model_verified") != yes
        || evidence.get("served_model") != Some(requested_model)
    {
        return reject("served-model-unverified-or-mismatch");
    }
    let zero = Value::integer(0);
    if ["outstandingJobs", "macSlotsInUse"]
        .iter()
        .any(|k| row.get(k) != Some(&zero))
    {
        return reject("pending-or-busy-or-unknown");
    }
    if row.get("macSlotsUnsafe") != Some(&zero) {
        return reject("unsafe-or-unknown-local-slots");
    }
    let slots = row.get("pcSlots");
    if !matches!(row.get("slotsPerLane"),Some(Value::Integer(s)) if s!="0"&&!s.starts_with('-'))
        || slots.and_then(|s| s.get("busy")) != Some(&zero)
        || int_in(slots.and_then(|s| s.get("total")), 1, 64).is_none()
    {
        return reject("remote-idle-or-capacity-unverified");
    }
    if text(job_id).is_none_or(str::is_empty)
        || evidence.get("reservation_valid") != yes
        || evidence.get("reservation_job") != Some(job_id)
        || evidence.get("reservation_model") != Some(requested_model)
        || number(evidence.get("reservation_expires_at")).is_none_or(|expires| expires <= now)
    {
        return reject("reservation-missing-invalid-or-expired");
    }
    Assessment {
        reason: "offline-candidate-only",
        candidate: Some(WorkerEvidence {
            observed_at: observed - age,
            local_model_ready: true,
            authenticated: true,
            lease_available: true,
            busy: false,
        }),
    }
}
