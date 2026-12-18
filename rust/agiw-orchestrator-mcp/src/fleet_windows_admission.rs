use crate::fleet_routing_plan::{WorkerEvidence, MAX_AGE_SECONDS};
use crate::fleet_state::text;
use crate::json::{PyStr, Value};
use crate::mem_guard_common::{int_in, number as numeric};

const EVIDENCE_PARAMETERS: [&str; 10] = [
    "self",
    "transport_bound",
    "share_present",
    "observed_at",
    "served_model",
    "model_verified",
    "reservation_valid",
    "reservation_job",
    "reservation_model",
    "reservation_expires_at",
];

pub struct BoundEvidence<'a> {
    share_present: bool,
    transport_bound: bool,
    observed_at: Option<f64>,
    served_model: Option<&'a PyStr>,
    reservation_job: Option<&'a PyStr>,
    reservation_model: Option<&'a PyStr>,
    reservation_expires_at: Option<f64>,
}

// CPython 3.13, Lib/traceback.py: def _levenshtein_distance(a, b, max_cost)
fn keyword_distance(name: &str, parameter: &str) -> Option<usize> {
    let limit = (name.len() + parameter.len() + 3) / 3;
    if name.len().abs_diff(parameter.len()) * 2 > limit {
        return None;
    }
    let mut row: Vec<_> = (0..=parameter.len()).map(|n| n * 2).collect();
    for a in name.bytes() {
        let mut diagonal = row[0];
        row[0] += 2;
        for (i, b) in parameter.bytes().enumerate() {
            let cost = if a == b {
                0
            } else if a.eq_ignore_ascii_case(&b) {
                1
            } else {
                2
            };
            let distance = (diagonal + cost).min(row[i].min(row[i + 1]) + 2);
            diagonal = row[i + 1];
            row[i + 1] = distance;
        }
    }
    let distance = row[parameter.len()];
    (distance <= limit).then_some(distance)
}

// fleet_windows_admission.py: def BoundEvidence.__init__(self, transport_bound, share_present, observed_at, served_model, model_verified, reservation_valid, reservation_job, reservation_model, reservation_expires_at)
pub fn bind_evidence(fields: &Value) -> Option<BoundEvidence<'_>> {
    let Value::Object(entries) = fields else {
        return None;
    };
    for (name, _) in entries {
        assert!(
            name != "self",
            "TypeError: BoundEvidence.__init__() got multiple values for argument 'self'"
        );
        let Some(name) = name.as_str() else {
            let rendered = crate::python_str::fs_text(name, None);
            panic!("TypeError: BoundEvidence.__init__() got an unexpected keyword argument '{rendered}'");
        };
        if !EVIDENCE_PARAMETERS.contains(&name) {
            let hint = EVIDENCE_PARAMETERS
                .iter()
                .filter_map(|param| keyword_distance(name, param).map(|cost| (param, cost)))
                .min_by_key(|(_, cost)| *cost)
                .map_or_else(String::new, |(param, _)| {
                    format!(". Did you mean '{param}'?")
                });
            panic!("TypeError: BoundEvidence.__init__() got an unexpected keyword argument '{name}'{hint}");
        }
    }
    let verified = |name| fields.get(name) == Some(&Value::Bool(true));
    Some(BoundEvidence {
        share_present: verified("share_present"),
        transport_bound: verified("transport_bound"),
        observed_at: number(fields.get("observed_at")),
        served_model: fields
            .get("served_model")
            .and_then(Value::as_pystr)
            .filter(|_| verified("model_verified")),
        reservation_job: fields
            .get("reservation_job")
            .and_then(Value::as_pystr)
            .filter(|_| verified("reservation_valid")),
        reservation_model: fields.get("reservation_model").and_then(Value::as_pystr),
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
    let Some(row) = lane
        .as_pystr()
        .and_then(|k| lanes.get(k))
        .filter(|r| r.get("up") == yes)
    else {
        return reject("lane-unavailable");
    };
    if requested_model.as_pystr().is_none_or(PyStr::is_empty)
        || row.get("model") != Some(requested_model)
    {
        return reject("advertised-model-mismatch");
    }
    if evidence.served_model != requested_model.as_pystr() {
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
    if job_id.as_pystr().is_none_or(PyStr::is_empty)
        || evidence.reservation_job != job_id.as_pystr()
        || evidence.reservation_model != requested_model.as_pystr()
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
