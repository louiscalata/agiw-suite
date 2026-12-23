pub use crate::fleet::WORKERS;
use crate::fleet_state::{text, FleetError};
use crate::json::Value;
use crate::mem_guard_common::number;
use std::collections::HashMap;

pub const MAX_AGE_SECONDS: f64 = 30.0;
pub const ROUTER_TARGET: &str = "nisi-0.3";
pub const POOL_MODELS: [(&str, &str); 2] = [("general", "gpt-6.2-sol"), ("hard", "gpt-6.2-astra")];
pub const CAPABILITIES: [&[&str]; 3] = [
    &["llm", "opencode", "grok", "codex", "claude"],
    &["llm", "grok", "codex", "claude"],
    &["llm", "grok", "codex"],
];

#[derive(Clone, Debug, PartialEq)]
pub struct WorkerEvidence {
    pub observed_at: f64,
    pub local_model_ready: bool,
    pub authenticated: bool,
    pub lease_available: bool,
    pub busy: bool,
}

impl WorkerEvidence {
    // fleet_routing_plan.py: def eligible(self, now)
    pub fn from_value(row: &Value) -> Self {
        Self {
            observed_at: number(row.get("observed_at")).unwrap_or(f64::NAN),
            local_model_ready: row.get("local_model_ready") == Some(&Value::Bool(true)),
            authenticated: row.get("authenticated") == Some(&Value::Bool(true)),
            lease_available: row.get("lease_available") == Some(&Value::Bool(true)),
            busy: row.get("busy") != Some(&Value::Bool(false)),
        }
    }

    // fleet_routing_plan.py: def eligible(self, now)
    pub fn eligible(&self, now: f64) -> bool {
        (0.0..=MAX_AGE_SECONDS).contains(&(now - self.observed_at))
            && self.local_model_ready
            && self.authenticated
            && self.lease_available
            && !self.busy
    }

    // fleet_routing_plan.py: def plan(mode, workload, workers, hosted, *, now, source="agent", jev_preanalyzed=False)
    pub fn as_dict(&self) -> Value {
        Value::object(vec![
            ("observed_at", Value::Float(self.observed_at)),
            ("local_model_ready", Value::Bool(self.local_model_ready)),
            ("authenticated", Value::Bool(self.authenticated)),
            ("lease_available", Value::Bool(self.lease_available)),
            ("busy", Value::Bool(self.busy)),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePlan<'a> {
    pub worker: Option<&'a str>,
    pub preanalysis: String,
    pub reason: &'static str,
}

impl<'a> RoutePlan<'a> {
    // fleet_routing_plan.py: def for_local(cls, worker, *, jev_preanalyzed=False)
    pub fn for_local(worker: &'a str, jev_preanalyzed: bool) -> Self {
        let (preanalysis, reason) = if jev_preanalyzed {
            ("jev", "jev-preanalyzed")
        } else {
            ("local", "strict-local")
        };
        Self {
            worker: Some(worker),
            preanalysis: preanalysis.into(),
            reason,
        }
    }

    // fleet_local_pilot.py: def _local_route(evidence, source="agent", now=None, worker_id="m5-macbook-pro")
    pub fn as_dict(&self) -> Value {
        Value::object(vec![
            ("worker", self.worker.map_or(Value::Null, Value::string)),
            ("preanalysis", Value::string(&self.preanalysis)),
            ("reason", Value::string(self.reason)),
        ])
    }
}

// fleet_routing_plan.py: def plan(mode, workload, workers, hosted, *, now, source="agent", jev_preanalyzed=False)
pub fn plan(
    mode: &str,
    workload: &str,
    workers: &HashMap<&str, WorkerEvidence>,
    hosted: &Value,
    now: f64,
    source: &str,
    jev_preanalyzed: bool,
) -> Result<RoutePlan<'static>, FleetError> {
    let invalid = |message: &str| FleetError {
        code: "VALUEERROR",
        message: message.into(),
    };
    let none = |reason| RoutePlan {
        worker: None,
        preanalysis: "none".into(),
        reason,
    };
    if source == "notion" {
        return Ok(none("notion-documentation-only"));
    }
    if source != "agent" {
        return Err(invalid("Unknown request source"));
    }
    if !matches!(mode, "local" | "online") || !matches!(workload, "routine" | "gpu-heavy") {
        return Err(invalid("Unknown mode or workload"));
    }
    let mut order = WORKERS;
    if workload == "gpu-heavy" {
        order.swap(0, 1);
    }
    let Some(selected) = order
        .into_iter()
        .find(|name| workers.get(name).is_some_and(|w| w.eligible(now)))
    else {
        return Ok(none("no-verified-local-worker"));
    };
    if mode == "local" {
        return Ok(RoutePlan::for_local(selected, jev_preanalyzed));
    }
    let enabled = |k| hosted.get(k) == Some(&Value::Bool(true));
    let (preanalysis, reason) = if !enabled("online_opt_in") || !enabled("summary_redacted") {
        ("local".into(), "hosted-not-authorized")
    } else if enabled("jev_ready") {
        ("jev".into(), "jev-first")
    } else if hosted.get("jev_ready") == Some(&Value::Bool(false))
        && enabled("pool_key_verified")
        && enabled("budget_approved")
    {
        let tier = hosted.get("tier").map_or(Some("general"), text);
        let (_, model) = POOL_MODELS
            .iter()
            .find(|(name, _)| Some(*name) == tier)
            .ok_or_else(|| invalid("TIER_REFUSED"))?;
        (
            format!("responses/{model}"),
            "jev-unavailable-pool-candidate",
        )
    } else {
        ("local".into(), "hosted-unavailable")
    };
    Ok(RoutePlan {
        worker: Some(selected),
        preanalysis,
        reason,
    })
}
