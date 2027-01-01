use std::collections::HashMap;
use std::path::Path;

use crate::fleet::{expected_model, model_ready};
use crate::fleet_jev::Judge;
use crate::fleet_routing_plan::{RoutePlan, WorkerEvidence};
use crate::fleet_state::FleetError;
use crate::json::{PyStr, Value};
use crate::python_str::int_from_str;

pub enum RequestError {
    Http,
    Probe,
    ReceiptUnread(&'static str),
    Other(&'static str),
}

pub trait Transport {
    // agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
    fn request(
        &mut self,
        name: &str,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(i64, Value), RequestError>;
}

pub enum RunError {
    Refused(&'static str),
    Raised(&'static str),
}

pub enum JevError {
    Code(String),
    Raised(&'static str),
}

// agiw/fleet_router_client.py: class FleetRouterClient
pub struct FleetRouterClient<'a, T: Transport> {
    pub workers: &'a Value,
    pub transport: T,
    pub now_fn: &'a mut dyn FnMut() -> f64,
    pub judge: Option<&'a mut Judge<'a>>,
    pub jev_preanalysis: String,
    pub root: &'a Path,
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn blocked(reason: &str, worker: Option<&str>, job_id: &str) -> Value {
    Value::object(vec![
        ("outcome", Value::string("BLOCKED")),
        ("reason", Value::string(reason)),
        ("worker", worker.map_or(Value::Null, Value::string)),
        ("job_id", Value::string(job_id)),
    ])
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn row<'a>(workers: &'a Value, name: &str) -> Result<&'a Value, RunError> {
    match workers {
        Value::Object(_) => workers.get(name).ok_or(RunError::Raised("KeyError")),
        _ => Err(RunError::Raised("TypeError")),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn index<'a>(value: &'a Value, key: &str) -> Result<&'a Value, RunError> {
    match value {
        Value::Object(_) => value.get(key).ok_or(RunError::Raised("KeyError")),
        _ => Err(RunError::Raised("TypeError")),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn get_attr<'a>(value: &'a Value, key: &str) -> Result<Option<&'a Value>, RunError> {
    match value {
        Value::Object(_) => Ok(value.get(key)),
        _ => Err(RunError::Raised("AttributeError")),
    }
}

// agiw/fleet_router_client.py: def _dispatch_route(self, program, decision)
fn pop_status(evidence: &mut Value) -> Result<(), JevError> {
    let Value::Object(pairs) = evidence else {
        return Err(JevError::Raised("AttributeError"));
    };
    let Some(index) = pairs.iter().position(|(key, _)| key == "status") else {
        return Err(JevError::Raised("KeyError"));
    };
    pairs.remove(index);
    Ok(())
}

enum Number {
    Int(i128),
    Float(f64),
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn as_number(value: &Value) -> Option<Number> {
    match value {
        Value::Bool(flag) => Some(Number::Int(i128::from(*flag))),
        Value::Integer(lexeme) => int_from_str(lexeme).map(Number::Int),
        Value::Float(number) => Some(Number::Float(*number)),
        _ => None,
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn numbers_equal(left: Number, right: Number) -> bool {
    match (left, right) {
        (Number::Int(left), Number::Int(right)) => left == right,
        (Number::Float(left), Number::Float(right)) => left == right,
        (Number::Int(int_value), Number::Float(float_value))
        | (Number::Float(float_value), Number::Int(int_value)) => {
            float_value.is_finite()
                && int_value == float_value as i128
                && (int_value as f64) == float_value
        }
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn py_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Integer(left), Value::Integer(right)) => {
            match (int_from_str(left), int_from_str(right)) {
                (Some(left), Some(right)) => left == right,
                (None, None) => left == right,
                _ => false,
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| py_eq(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .iter()
                        .find(|(other, _)| other == key)
                        .is_some_and(|(_, other)| py_eq(value, other))
                })
        }
        _ => match (as_number(left), as_number(right)) {
            (Some(left), Some(right)) => numbers_equal(left, right),
            _ => false,
        },
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn python_class(code: &str) -> &'static str {
    match code {
        "VALUEERROR" => "ValueError",
        "TYPEERROR" => "TypeError",
        "KEYERROR" => "KeyError",
        "OSERROR" => "OSError",
        _ => "Exception",
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn plan_class(error: &FleetError) -> &'static str {
    python_class(error.code)
}

// agiw/fleet_router_client.py: def _dispatch_route(self, program, decision)
fn preanalyze_error(error: FleetError) -> JevError {
    if error.code == "JEVERROR" {
        JevError::Code(error.message)
    } else {
        JevError::Raised(python_class(error.code))
    }
}

impl<'a, T: Transport> FleetRouterClient<'a, T> {
    // agiw/fleet_router_client.py: def probe(self)
    pub fn probe(&mut self) -> Result<(HashMap<String, WorkerEvidence>, f64), RunError> {
        let now = (self.now_fn)();
        let Value::Object(rows) = self.workers else {
            return Err(RunError::Raised("TypeError"));
        };
        let mut workers = HashMap::new();
        for (name, row) in rows {
            let Some(name) = name.as_str() else {
                return Err(RunError::Raised("TypeError"));
            };
            let (status, ready) = match self.transport.request(name, "GET", "/v1/ready", None) {
                Ok(response) => response,
                Err(RequestError::Http | RequestError::Probe | RequestError::ReceiptUnread(_)) => {
                    continue;
                }
                Err(RequestError::Other(class_name)) => {
                    return Err(RunError::Raised(class_name));
                }
            };
            if status != 200 || !matches!(ready, Value::Object(_)) {
                continue;
            }
            if !ready
                .get("worker_id")
                .is_some_and(|worker_id| py_eq(worker_id, &Value::string(name)))
            {
                continue;
            }
            let Some(Value::Bool(busy)) = ready.get("busy") else {
                continue;
            };
            workers.insert(
                name.to_owned(),
                WorkerEvidence {
                    observed_at: now,
                    local_model_ready: model_ready(&ready, expected_model(row).as_ref()),
                    authenticated: true,
                    lease_available: !busy,
                    busy: *busy,
                },
            );
        }
        Ok((workers, now))
    }

    // agiw/fleet_router_client.py: def _dispatch_route(self, program, decision)
    pub fn dispatch_route(
        &mut self,
        program: &str,
        decision: &RoutePlan<'_>,
        worker: &str,
    ) -> Result<Value, JevError> {
        let mut route = Value::object(vec![
            ("worker", decision.worker.map_or(Value::Null, Value::string)),
            ("preanalysis", Value::string(&decision.preanalysis)),
            ("reason", Value::string(decision.reason)),
        ]);
        if program == crate::fleet_repo_patch::PROGRAM {
            route.set("reason", Value::string("jev-not-applicable"));
            return Ok(route);
        }
        if self.jev_preanalysis == "off" {
            return Ok(route);
        }
        let mut evidence = match crate::fleet_jev::preanalyze(
            self.root,
            &Value::string(program),
            self.judge.as_deref_mut(),
        ) {
            Ok(evidence) => evidence,
            Err(error) => return Err(preanalyze_error(error)),
        };
        pop_status(&mut evidence)?;
        let planned = RoutePlan::for_local(worker, true);
        route.set("preanalysis", Value::string(planned.preanalysis));
        route.set("reason", Value::string(planned.reason));
        route.set("jev", evidence);
        Ok(route)
    }

    // agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
    pub fn run(
        &mut self,
        job_id: &str,
        program: &str,
        workload: &str,
        payload: Option<&Value>,
    ) -> Result<Value, RunError> {
        if !crate::windows_worker::PROGRAMS.contains(&program) {
            return Err(RunError::Refused("PROGRAM_REFUSED"));
        }
        let (evidence, now) = self.probe()?;
        let plan = |workers: &HashMap<String, WorkerEvidence>, now| {
            let rows = workers
                .iter()
                .map(|(name, row)| (name.as_str(), row.clone()))
                .collect();
            crate::fleet_routing_plan::plan(
                "local",
                workload,
                &rows,
                &Value::Object(Vec::new()),
                now,
                "agent",
                false,
            )
            .map_err(|error| RunError::Raised(plan_class(&error)))
        };
        let decision = plan(&evidence, now)?;
        let Some(mut name) = decision.worker else {
            return Ok(blocked(decision.reason, None, job_id));
        };
        let mut route = match self.dispatch_route(program, &decision, name) {
            Ok(route) => route,
            Err(JevError::Code(code)) => {
                return Ok(blocked(
                    &format!("JEV_PREANALYSIS_FAILED:{code}"),
                    Some(name),
                    job_id,
                ));
            }
            Err(JevError::Raised(class_name)) => return Err(RunError::Raised(class_name)),
        };
        if !evidence[name].eligible((self.now_fn)()) {
            let (fresh, _) = self.probe()?;
            let decision = plan(&fresh, (self.now_fn)())?;
            let Some(worker) = decision.worker else {
                return Ok(blocked(decision.reason, None, job_id));
            };
            name = worker;
            route.set("worker", Value::string(name));
        }
        let mut body = Value::object(vec![
            ("job_id", Value::string(job_id)),
            ("route", route.clone()),
            ("program", Value::string(program)),
        ]);
        if let Some(payload) = payload {
            body.set("payload", payload.clone());
        }
        let row = row(self.workers, name)?;
        if !matches!(row, Value::Object(_)) {
            return Err(RunError::Raised("AttributeError"));
        }
        if let Some(model) = row.get("model").filter(|v| **v != Value::Null) {
            body.set("expected_model", model.clone());
        }
        if let Some(value) = row
            .get("model_timeout_s")
            .filter(|value| !matches!(value, Value::Null))
        {
            body.set("model_timeout_s", value.clone());
        }
        if let Some(value) = row
            .get("max_tokens")
            .filter(|value| !matches!(value, Value::Null))
        {
            body.set("max_tokens", value.clone());
        }
        if row.get("disable_thinking") == Some(&Value::Bool(true)) {
            body.set("disable_thinking", Value::Bool(true));
        }
        if let Some(value) = row
            .get("response_format")
            .filter(|value| !matches!(value, Value::Null))
        {
            body.set("response_format", value.clone());
        }
        if let Some(value) = row
            .get("request_mode")
            .filter(|value| !matches!(value, Value::Null))
        {
            if value.as_str() != Some("chat")
                || !crate::fleet_local_pilot::request_mode(self.root, name, None)
                    .is_ok_and(|lane_mode| &lane_mode == value)
            {
                body.set("request_mode", value.clone());
            }
        }
        let (status, receipt) = match self
            .transport
            .request(name, "POST", "/v1/jobs", Some(&body))
        {
            Ok(response) => response,
            Err(RequestError::Http | RequestError::Probe) => {
                return Ok(blocked("DISPATCH_FAILED", Some(name), job_id));
            }
            Err(RequestError::ReceiptUnread(reason)) => {
                return Ok(blocked(reason, Some(name), job_id));
            }
            Err(RequestError::Other(class_name)) => return Err(RunError::Raised(class_name)),
        };
        if status != 200 {
            return Ok(blocked("DISPATCH_REFUSED", Some(name), job_id));
        }
        let model = expected_model(row);
        let checked_at = Value::Float((self.now_fn)());
        let verdict = crate::windows_worker_receipt_check::validate_job_receipt(
            self.root,
            &receipt,
            &PyStr::from(name),
            model.as_ref(),
            Some(&PyStr::from(job_id)),
            Some(&checked_at),
        );
        let invalid = !index(&verdict, "valid")?.truthy();
        if invalid || get_attr(&receipt, "reportStored")? != Some(&Value::Bool(true)) {
            let reason = format!(
                "RECEIPT_INVALID:{}",
                crate::mem_guard_common::py_str(Some(index(&verdict, "reason")?))
            );
            return Ok(blocked(&reason, Some(name), job_id));
        }
        if !py_eq(index(&receipt, "route")?, &route) {
            return Ok(blocked(
                "RECEIPT_INVALID:ROUTE_MISMATCH",
                Some(name),
                job_id,
            ));
        }
        let mut result = Value::object(vec![
            ("outcome", index(&receipt, "outcome")?.clone()),
            ("worker", Value::string(name)),
            ("job_id", Value::string(job_id)),
            (
                "receipt_path",
                receipt.get("receiptPath").cloned().unwrap_or(Value::Null),
            ),
            ("report_path", index(&verdict, "report_path")?.clone()),
            ("reportStored", Value::Bool(true)),
        ]);
        if receipt.get("reason").and_then(Value::as_str) == Some("RECEIPT_WRITE_FAILED") {
            result.set("outcome", Value::string("BLOCKED"));
            result.set("receipt_path", Value::Null);
            result.set("reason", Value::string("RECEIPT_WRITE_FAILED"));
        }
        Ok(result)
    }
}
