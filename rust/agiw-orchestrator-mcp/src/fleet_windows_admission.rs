use crate::fleet_routing_plan::{WorkerEvidence, MAX_AGE_SECONDS};
use crate::fleet_state::text;
use crate::json::Value;
use crate::mem_guard_common::{int_in, number as numeric};

pub struct BoundEvidence<'a> {
    share_present: bool,
    transport_bound: bool,
    observed_at: Option<f64>,
    served_model: Option<&'a str>,
    reservation_job: Option<&'a str>,
    reservation_model: Option<&'a str>,
    reservation_expires_at: Option<f64>,
}

// fleet_windows_admission.py: def BoundEvidence.__init__(self, transport_bound, share_present, observed_at, served_model, model_verified, reservation_valid, reservation_job, reservation_model, reservation_expires_at)
pub fn bind_evidence(fields: &Value) -> Option<BoundEvidence<'_>> {
    let Value::Object(_) = fields else {
        return None;
    };
    let verified = |name| fields.get(name) == Some(&Value::Bool(true));
    Some(BoundEvidence {
        share_present: verified("share_present"),
        transport_bound: verified("transport_bound"),
        observed_at: number(fields.get("observed_at")),
        served_model: fields
            .get("served_model")
            .and_then(text)
            .filter(|_| verified("model_verified")),
        reservation_job: fields
            .get("reservation_job")
            .and_then(text)
            .filter(|_| verified("reservation_valid")),
        reservation_model: fields.get("reservation_model").and_then(text),
        reservation_expires_at: number(fields.get("reservation_expires_at")),
    })
}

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
pub fn evidence_problem(
    evidence: Option<&BoundEvidence<'_>>,
    now: &Value,
) -> Result<(f64, f64), &'static str> {
    let evidence = evidence.ok_or("evidence-unknown")?;
    if !evidence.share_present {
        return Err("share-missing-or-unknown");
    }
    if !evidence.transport_bound {
        return Err("transport-identity-unverified");
    }
    number(Some(now))
        .zip(evidence.observed_at)
        .filter(|(now, observed)| (0.0..=MAX_AGE_SECONDS).contains(&(now - observed)))
        .ok_or("observation-stale-or-unknown")
}

// fleet_windows_admission.py: def assess(status, evidence, *, requested_model, job_id, lane, now)
pub fn assess(
    status: &Value,
    evidence: Option<&BoundEvidence<'_>>,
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
    let evidence = evidence.expect("bound evidence");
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
    if evidence.served_model != text(requested_model) {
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
        || evidence.reservation_job != text(job_id)
        || evidence.reservation_model != text(requested_model)
        || evidence
            .reservation_expires_at
            .is_none_or(|expires| expires <= now)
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
