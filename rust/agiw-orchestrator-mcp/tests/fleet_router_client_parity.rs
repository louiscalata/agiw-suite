pub mod suite_oracle;

use agiw_orchestrator_mcp::fleet_jev::{self, Judge};
use agiw_orchestrator_mcp::fleet_repo_patch::PROGRAM;
use agiw_orchestrator_mcp::fleet_router_client::{
    FleetRouterClient, RequestError, RunError, Transport,
};
use agiw_orchestrator_mcp::fleet_router_client_live::load_workers;
use agiw_orchestrator_mcp::fleet_routing_plan::WorkerEvidence;
use agiw_orchestrator_mcp::fleet_state::FleetError;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::{fleet, urandom};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use suite_oracle::{corpus, Oracle, XorShift64Star};

const NOW: f64 = 1_700_000_000.0;
const WORKERS: [&str; 3] = ["dual-gpu-pc", "m5-macbook-pro", "monterey-mac-pro"];
const SHA: &str = "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RUN_ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const TASK: &str = r#"{"taskId":"parity-task","mode":"analysis","language":"javascript","allowedFiles":["nisi-smoke.mjs"],"acceptanceCriteria":["prints one line"]}"#;

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn s(text: &str) -> Value {
    Value::string(text)
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn subst(node: &Value, route: &Value, worker: &str, job: &str, program: &Value) -> Value {
    match node {
        Value::String(text) if text.as_str() == Some("$ROUTE") => route.clone(),
        Value::String(text) if text.as_str() == Some("$WORKER") => s(worker),
        Value::String(text) if text.as_str() == Some("$JOB") => s(job),
        Value::String(text) if text.as_str() == Some("$PROGRAM") => program.clone(),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| subst(item, route, worker, job, program))
                .collect(),
        ),
        Value::Object(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.clone(), subst(value, route, worker, job, program)))
                .collect(),
        ),
        other => other.clone(),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn float_one(node: &Value) -> Value {
    match node {
        Value::Integer(lexeme) if lexeme == "1" => Value::Float(1.0),
        Value::Array(items) => Value::Array(items.iter().map(float_one).collect()),
        Value::Object(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.clone(), float_one(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn drop_key(value: &mut Value, key: &str) {
    if let Value::Object(pairs) = value {
        pairs.retain(|(name, _)| name != key);
    }
}

// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
fn mutate(receipt: &mut Value, kind: &str) {
    match kind {
        "wrong-worker" => {
            receipt.set("worker_id", s("not-the-worker"));
        }
        "wrong-model" => receipt.set("model", s("other-model")),
        "wrong-job" => {
            receipt.set("job_id", s("other-job"));
        }
        "stored-false" => receipt.set("reportStored", Value::Bool(false)),
        "stored-missing" => drop_key(receipt, "reportStored"),
        "route-reason" => {
            if let Some(mut route) = receipt.get("route").cloned() {
                route.set("reason", s("mutated-reason"));
                receipt.set("route", route);
            }
        }
        "route-strict" => {
            if let Some(mut route) = receipt.get("route").cloned() {
                route.set("reason", s("strict-local"));
                receipt.set("route", route);
            }
        }
        "route-float" => {
            if let Some(route) = receipt.get("route").cloned() {
                receipt.set("route", float_one(&route));
            }
        }
        "drop-outcome" => drop_key(receipt, "outcome"),
        _ => {}
    }
}

struct Scripted {
    script: Value,
    job_id: String,
    mutate: String,
    calls: Vec<Value>,
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn status_of(spec: &Value) -> i64 {
    match spec.get("status") {
        Some(Value::Integer(lexeme)) => lexeme.parse().unwrap_or(0),
        Some(Value::Float(number)) => *number as i64,
        _ => 0,
    }
}

impl Transport for Scripted {
    // agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
    fn request(
        &mut self,
        name: &str,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(i64, Value), RequestError> {
        self.calls.push(Value::Array(vec![
            s(name),
            s(method),
            s(path),
            body.cloned().unwrap_or(Value::Null),
        ]));
        let Some(spec) = self.script.get(name).and_then(|row| row.get(method)) else {
            return Err(RequestError::Other("KeyError"));
        };
        if let Some(kind) = spec.get("raise").and_then(Value::as_str) {
            return Err(match kind {
                "http" => RequestError::Http,
                "probe" => RequestError::Probe,
                _ => RequestError::Other("KeyError"),
            });
        }
        let route = body
            .and_then(|item| item.get("route"))
            .cloned()
            .unwrap_or(Value::Null);
        let program = body
            .and_then(|item| item.get("program"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut payload = subst(
            spec.get("body").unwrap_or(&Value::Null),
            &route,
            name,
            &self.job_id,
            &program,
        );
        if method == "POST" {
            mutate(&mut payload, &self.mutate);
        }
        Ok((status_of(spec), payload))
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn answer_of(result: Result<Value, RunError>, calls: Vec<Value>) -> Value {
    let calls = Value::Array(calls);
    match result {
        Ok(value) => Value::object(vec![("result", value), ("calls", calls)]),
        Err(RunError::Refused(code)) => Value::object(vec![("refused", s(code)), ("calls", calls)]),
        Err(RunError::Raised(code)) => Value::object(vec![("raised", s(code)), ("calls", calls)]),
    }
}

// agiw/fleet_router_client.py: def probe(self)
fn probe_of(
    result: Result<(HashMap<String, WorkerEvidence>, f64), RunError>,
    calls: Vec<Value>,
) -> Value {
    let calls = Value::Array(calls);
    match result {
        Ok((map, now)) => {
            let mut names: Vec<&String> = map.keys().collect();
            names.sort();
            let mut workers = Value::Object(Vec::new());
            for name in names {
                let row = &map[name];
                workers.set(
                    name,
                    Value::object(vec![
                        ("authenticated", Value::Bool(row.authenticated)),
                        ("busy", Value::Bool(row.busy)),
                        ("lease_available", Value::Bool(row.lease_available)),
                        ("local_model_ready", Value::Bool(row.local_model_ready)),
                        ("observed_at", Value::Float(row.observed_at)),
                    ]),
                );
            }
            Value::object(vec![
                (
                    "result",
                    Value::object(vec![("now", Value::Float(now)), ("workers", workers)]),
                ),
                ("calls", calls),
            ])
        }
        Err(RunError::Refused(code)) => Value::object(vec![("refused", s(code)), ("calls", calls)]),
        Err(RunError::Raised(code)) => Value::object(vec![("raised", s(code)), ("calls", calls)]),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn execute(root: &Path, case: &Value) -> Value {
    let workers = case.get("workers").unwrap();
    let mut clock_at = 0usize;
    let times = case.get("now").and_then(|value| match value {
        Value::Array(items) => Some(items.clone()),
        _ => None,
    });
    let times = times.unwrap();
    let mut now_fn = move || -> f64 {
        let item = &times[clock_at.min(times.len() - 1)];
        clock_at += 1;
        match item {
            Value::Float(number) => *number,
            Value::Integer(lexeme) => lexeme.parse().unwrap_or(0.0),
            Value::Bool(true) => 1.0,
            _ => 0.0,
        }
    };
    let judge_spec = case.get("judge").cloned().unwrap_or(Value::Null);
    let mut judge = move |_state: &Value, _questions: &Value| -> Result<Value, FleetError> {
        if let Some(code) = judge_spec.get("raise").and_then(Value::as_str) {
            return Err(fleet_jev::jev_error(code));
        }
        Ok(judge_spec.get("return").cloned().unwrap_or(Value::Null))
    };
    let use_judge = case
        .get("judge")
        .is_some_and(|value| !matches!(value, Value::Null));
    let judge_slot: Option<&mut Judge<'_>> = if use_judge { Some(&mut judge) } else { None };
    let job_id = case.get("job_id").and_then(Value::as_str).unwrap_or("job");
    let mut client = FleetRouterClient {
        workers,
        transport: Scripted {
            script: case
                .get("script")
                .cloned()
                .unwrap_or(Value::Object(Vec::new())),
            job_id: job_id.to_owned(),
            mutate: case
                .get("mutate")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_owned(),
            calls: Vec::new(),
        },
        now_fn: &mut now_fn,
        judge: judge_slot,
        jev_preanalysis: case
            .get("jev")
            .and_then(Value::as_str)
            .unwrap_or("required")
            .to_owned(),
        root,
    };
    if case.get("op").and_then(Value::as_str) == Some("probe") {
        let probed = client.probe();
        return probe_of(probed, client.transport.calls);
    }
    let program = case
        .get("program")
        .and_then(Value::as_str)
        .unwrap_or("nisi-smoke.mjs");
    let workload = case
        .get("workload")
        .and_then(Value::as_str)
        .unwrap_or("routine");
    let payload = case
        .get("payload")
        .filter(|value| !matches!(value, Value::Null));
    let result = client.run(job_id, program, workload, payload);
    answer_of(result, client.transport.calls)
}

// agiw/fleet_router_client.py: def probe(self)
fn ready(busy: Value, worker_id: &str, model_ready: bool) -> Value {
    Value::object(vec![
        ("status", Value::integer(200)),
        (
            "body",
            Value::object(vec![
                ("worker_id", s(worker_id)),
                ("busy", busy),
                ("model", s("model-a")),
                ("model_ready", Value::Bool(model_ready)),
            ]),
        ),
    ])
}

// agiw/fleet_router_client.py: def probe(self)
fn ready_named(busy: bool) -> Value {
    Value::object(vec![
        ("status", Value::integer(200)),
        (
            "body",
            Value::object(vec![
                ("worker_id", s("$WORKER")),
                ("busy", Value::Bool(busy)),
                ("model", s("model-a")),
                ("model_ready", Value::Bool(true)),
            ]),
        ),
    ])
}

// agiw/fleet_router_client.py: def probe(self)
fn ready_model(worker_id: &str, model_ready: Option<Value>) -> Value {
    let mut body = Value::object(vec![
        ("worker_id", s(worker_id)),
        ("busy", Value::Bool(false)),
    ]);
    if let Some(model_ready) = model_ready {
        body.set("model_ready", model_ready);
    }
    Value::object(vec![("status", Value::integer(200)), ("body", body)])
}

// agiw/fleet_router_client.py: def probe(self)
fn ready_no_busy(worker_id: &str) -> Value {
    Value::object(vec![
        ("status", Value::integer(200)),
        (
            "body",
            Value::object(vec![
                ("worker_id", s(worker_id)),
                ("model_ready", Value::Bool(true)),
            ]),
        ),
    ])
}

// agiw/fleet_router_client.py: def probe(self)
fn status_body(status: i128, body: Value) -> Value {
    Value::object(vec![("status", Value::integer(status)), ("body", body)])
}

// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
fn receipt_template() -> Value {
    Value::object(vec![
        ("kind", s("agiw.windows.job-receipt.v1")),
        ("schema_version", Value::integer(2)),
        ("worker_id", s("$WORKER")),
        ("job_id", s("$JOB")),
        ("model", s("model-a")),
        ("outcome", s("COMPLETED")),
        ("program", s("$PROGRAM")),
        ("route", s("$ROUTE")),
        ("workerCommit", s(COMMIT)),
        ("reportStored", Value::Bool(true)),
        ("runId", s(RUN_ID)),
        ("reportSha256", s(SHA)),
        ("reportPath", s("report.txt")),
        ("receiptPath", s("receipt.json")),
        ("started_unix", Value::Float(NOW)),
        ("finished_unix", Value::Float(NOW)),
    ])
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn post_ok() -> Value {
    Value::object(vec![
        ("status", Value::integer(200)),
        ("body", receipt_template()),
    ])
}

// agiw/fleet_router_client.py: def request(self, name, method, path, body=None)
fn post_status(status: i128) -> Value {
    Value::object(vec![
        ("status", Value::integer(status)),
        ("body", receipt_template()),
    ])
}

// agiw/fleet_router_client.py: def __init__(self, workers, opener=None, now_fn=None, *, judge=None, jev_preanalysis="required")
fn row(extra: Vec<(&str, Value)>) -> Value {
    let mut value = Value::object(vec![
        ("url", s("http://127.0.0.1:9")),
        ("token", s("tok")),
        ("model", s("model-a")),
        ("job_timeout_s", Value::integer(45)),
    ]);
    for (key, item) in extra {
        value.set(key, item);
    }
    value
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn workers(names: &[&str], extra: Vec<(&str, Value)>) -> Value {
    let mut value = Value::Object(Vec::new());
    for name in names {
        value.set(name, row(extra.clone()));
    }
    value
}

// agiw/fleet_router_client.py: def probe(self)
fn script_get(names: &[&str], get: Value, post: Option<Value>) -> Value {
    let mut value = Value::Object(Vec::new());
    for name in names {
        let mut methods = Value::object(vec![("GET", get.clone())]);
        if let Some(post) = &post {
            methods.set("POST", post.clone());
        }
        value.set(name, methods);
    }
    value
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn case(
    names: &[&str],
    extra: Vec<(&str, Value)>,
    scripted: (Value, Option<Value>),
    run: (&str, &str, &str),
    judge: Value,
    payload: Option<Value>,
    mutate: &str,
) -> Value {
    let (get, post) = scripted;
    let (program, workload, jev) = run;
    let mut value = Value::object(vec![
        ("workers", workers(names, extra)),
        ("script", script_get(names, get, post)),
        (
            "now",
            Value::Array(vec![Value::Float(NOW), Value::Float(NOW)]),
        ),
        ("judge", judge),
        ("jev", s(jev)),
        ("job_id", s("job-1")),
        ("program", s(program)),
        ("workload", s(workload)),
        ("mutate", s(mutate)),
    ]);
    if let Some(payload) = payload {
        value.set("payload", payload);
    }
    value
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn success_case(
    workload: &str,
    extra: Vec<(&str, Value)>,
    payload: Option<Value>,
    mutate: &str,
) -> Value {
    case(
        &["m5-macbook-pro"],
        extra,
        (ready_named(false), Some(post_ok())),
        ("nisi-smoke.mjs", workload, "off"),
        Value::Null,
        payload,
        mutate,
    )
}

// agiw/fleet_jev.py: def preanalyze(program, judge)
fn judge_ok(model: &str) -> Value {
    Value::object(vec![(
        "return",
        Value::object(vec![
            ("model", s(model)),
            (
                "answers",
                Value::object(vec![
                    ("plan", Value::object(vec![("choice", s("direct"))])),
                    (
                        "underspecified",
                        Value::object(vec![("noul", Value::Float(0.0))]),
                    ),
                ]),
            ),
        ]),
    )])
}

// agiw/fleet_router_client.py: def probe(self)
fn raise_get(kind: &str) -> Value {
    Value::object(vec![("raise", s(kind))])
}

// agiw/fleet_router_client.py: def probe(self)
fn duo(bad: &str, bad_get: Value, good: &str, workload: &str, op: &str) -> Value {
    let mut value = case(
        &[bad, good],
        vec![],
        (ready_named(false), Some(post_ok())),
        ("nisi-smoke.mjs", workload, "off"),
        Value::Null,
        None,
        "none",
    );
    let mut script = Value::Object(Vec::new());
    script.set(
        bad,
        Value::object(vec![("GET", bad_get), ("POST", post_ok())]),
    );
    script.set(
        good,
        Value::object(vec![
            ("GET", ready(Value::Bool(false), good, true)),
            ("POST", post_ok()),
        ]),
    );
    value.set("script", script);
    if op == "probe" {
        value.set("op", s("probe"));
    }
    value
}

// agiw/fleet_router_client.py: def probe(self)
fn fault_cases() -> Vec<Value> {
    let bad = "dual-gpu-pc";
    let good = "m5-macbook-pro";
    let flip_bad = "m5-macbook-pro";
    let flip_good = "dual-gpu-pc";
    vec![
        duo(
            bad,
            status_body(
                204,
                ready(Value::Bool(false), bad, true)
                    .get("body")
                    .unwrap()
                    .clone(),
            ),
            good,
            "routine",
            "run",
        ),
        duo(
            bad,
            status_body(
                404,
                ready(Value::Bool(false), bad, true)
                    .get("body")
                    .unwrap()
                    .clone(),
            ),
            good,
            "gpu-heavy",
            "probe",
        ),
        duo(
            flip_bad,
            status_body(
                204,
                ready(Value::Bool(false), flip_bad, true)
                    .get("body")
                    .unwrap()
                    .clone(),
            ),
            flip_good,
            "gpu-heavy",
            "run",
        ),
        duo(
            bad,
            status_body(200, Value::Array(vec![s("nope")])),
            good,
            "routine",
            "run",
        ),
        duo(bad, status_body(200, s("nope")), good, "gpu-heavy", "probe"),
        duo(bad, status_body(200, Value::Null), good, "routine", "run"),
        duo(
            flip_bad,
            status_body(200, Value::Array(vec![Value::integer(1)])),
            flip_good,
            "gpu-heavy",
            "probe",
        ),
        duo(bad, ready_no_busy(bad), good, "routine", "run"),
        duo(
            bad,
            ready(Value::integer(0), bad, true),
            good,
            "gpu-heavy",
            "probe",
        ),
        duo(bad, ready(s("no"), bad, true), good, "routine", "run"),
        duo(
            bad,
            ready(Value::Null, bad, true),
            good,
            "gpu-heavy",
            "probe",
        ),
        duo(
            flip_bad,
            ready_no_busy(flip_bad),
            flip_good,
            "gpu-heavy",
            "run",
        ),
        duo(
            bad,
            ready(Value::Bool(false), bad, false),
            good,
            "routine",
            "run",
        ),
        duo(bad, ready_model(bad, None), good, "gpu-heavy", "probe"),
        duo(
            bad,
            ready_model(bad, Some(Value::integer(1))),
            good,
            "routine",
            "run",
        ),
        duo(
            flip_bad,
            ready(Value::Bool(false), flip_bad, false),
            flip_good,
            "gpu-heavy",
            "probe",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                ready(Value::Bool(false), "m5-macbook-pro", false),
                Some(post_ok()),
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                ready_model("m5-macbook-pro", Some(Value::integer(1))),
                Some(post_ok()),
            ),
            ("nisi-smoke.mjs", "gpu-heavy", "off"),
            Value::Null,
            None,
            "none",
        ),
        duo(
            bad,
            ready(Value::Bool(true), bad, true),
            good,
            "routine",
            "run",
        ),
        duo(
            bad,
            ready(Value::Bool(true), bad, true),
            good,
            "gpu-heavy",
            "probe",
        ),
        duo(
            flip_bad,
            ready(Value::Bool(true), flip_bad, true),
            flip_good,
            "gpu-heavy",
            "run",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                ready(Value::Bool(true), "m5-macbook-pro", true),
                Some(post_ok()),
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_status(409))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["dual-gpu-pc"],
            vec![],
            (ready_named(false), Some(post_status(201))),
            ("nisi-smoke.mjs", "gpu-heavy", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro", "dual-gpu-pc"],
            vec![],
            (ready_named(false), Some(post_status(409))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
    ]
}

// agiw/fleet_jev.py: def task_state(program)
fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let label = name.to_string_lossy();
        if matches!(
            label.as_ref(),
            "target" | ".git" | "node_modules" | "__pycache__" | ".venv"
        ) {
            continue;
        }
        let file_type = entry.file_type().unwrap();
        if file_type.is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn write_report(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, b"a").unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o644);
    fs::set_permissions(path, permissions).unwrap();
}

// agiw/fleet_jev.py: def task_state(program)
fn prepare(home: &Path) -> PathBuf {
    let root = home.join("root");
    fs::create_dir_all(&root).unwrap();
    let tasks_rel = Path::new(fleet_jev::TASKS);
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(tasks_rel);
    let dest = root.join(tasks_rel);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    copy_tree(source.parent().unwrap(), dest.parent().unwrap());
    let manifest = format!(
        "{{\"schemaVersion\":1,\"tasks\":{{\"nisi-smoke.mjs\":{TASK},\"{PROGRAM}\":{TASK}}}}}"
    );
    fs::write(&dest, manifest.as_bytes()).unwrap();
    write_report(&root.join("report.txt"));
    write_report(&root.join("preview-pilot").join("report.txt"));
    fs::write(root.join("receipt.json"), b"{}").unwrap();
    fs::write(root.join("preview-pilot").join("receipt.json"), b"{}").unwrap();
    root
}

// agiw/fleet_jev.py: def task_state(program)
fn bind_root(case: &mut Value, root: &Path) {
    case.set("root", s(root.to_str().unwrap()));
    case.set(
        "tasks",
        s(root.join(Path::new(fleet_jev::TASKS)).to_str().unwrap()),
    );
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn compare(oracle: &mut Oracle, root: &Path, case: &Value) -> Value {
    let mut sent = case.clone();
    if sent.get("program").and_then(Value::as_str) == Some("$REPO") {
        sent.set("program", s(PROGRAM));
    }
    bind_root(&mut sent, root);
    let expected = oracle.ask(&sent);
    let actual = execute(root, &sent);
    assert_eq!(
        json::dumps(&expected, json::DUMPS_COMPACT),
        json::dumps(&actual, json::DUMPS_COMPACT),
        "case {}",
        json::dumps(&sent, json::DUMPS_COMPACT)
    );
    expected
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn label(answer: &Value) -> String {
    if let Some(code) = answer.get("refused").and_then(Value::as_str) {
        return format!("refused:{code}");
    }
    if let Some(code) = answer.get("raised").and_then(Value::as_str) {
        return format!("raised:{code}");
    }
    match answer.get("result") {
        Some(result) => format!(
            "{}:{}",
            text_of(result, "outcome"),
            text_of(result, "reason")
        ),
        None => String::from("none"),
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn note(flags: &mut [bool; 8], seen: &mut Vec<String>, answer: &Value) {
    let tag = label(answer);
    if !seen.contains(&tag) {
        seen.push(tag);
    }
    if answer.get("refused").and_then(Value::as_str) == Some("PROGRAM_REFUSED") {
        flags[5] = true;
    }
    if answer.get("raised").is_some() {
        flags[6] = true;
    }
    let Some(result) = answer.get("result") else {
        return;
    };
    let outcome = text_of(result, "outcome");
    let reason = text_of(result, "reason");
    if outcome != "BLOCKED" {
        flags[0] = true;
    }
    if reason == "DISPATCH_FAILED" {
        flags[1] = true;
    }
    if reason == "DISPATCH_REFUSED" {
        flags[2] = true;
    }
    if reason == "RECEIPT_INVALID:ROUTE_MISMATCH" {
        flags[3] = true;
    }
    if reason.starts_with("RECEIPT_INVALID:") && reason != "RECEIPT_INVALID:ROUTE_MISMATCH" {
        flags[4] = true;
    }
    if reason.starts_with("JEV_PREANALYSIS_FAILED:") {
        flags[7] = true;
    }
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn fixed_cases(model: &str) -> Vec<Value> {
    let payload = Value::object(vec![("ping", Value::integer(1))]);
    let mut cases = vec![
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("not-a-program.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &[],
            vec![],
            (ready_named(false), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (raise_get("http"), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (raise_get("probe"), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                Value::object(vec![
                    ("status", Value::integer(500)),
                    ("body", Value::object(vec![])),
                ]),
                None,
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                Value::object(vec![
                    ("status", Value::integer(200)),
                    ("body", Value::Array(vec![s("nope")])),
                ]),
                None,
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready(Value::Bool(false), "other-worker", true), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready(Value::Null, "m5-macbook-pro", true), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready(Value::integer(1), "m5-macbook-pro", true), None),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["dual-gpu-pc", "m5-macbook-pro"],
            vec![],
            (Value::Null, Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        success_case("routine", vec![], None, "none"),
        success_case("gpu-heavy", vec![], None, "none"),
        success_case(
            "routine",
            vec![("model_timeout_s", Value::integer(30))],
            None,
            "none",
        ),
        success_case(
            "routine",
            vec![("max_tokens", Value::integer(128))],
            None,
            "none",
        ),
        success_case(
            "routine",
            vec![("disable_thinking", Value::Bool(true))],
            None,
            "none",
        ),
        success_case(
            "routine",
            vec![("disable_thinking", Value::Bool(false))],
            None,
            "none",
        ),
        success_case(
            "routine",
            vec![("disable_thinking", Value::integer(1))],
            None,
            "none",
        ),
        success_case(
            "routine",
            vec![("response_format", Value::object(vec![("type", s("text"))]))],
            None,
            "none",
        ),
        success_case("routine", vec![("request_mode", Value::Null)], None, "none"),
        success_case("routine", vec![("request_mode", s("chat"))], None, "none"),
        success_case("routine", vec![("request_mode", s("raw"))], None, "none"),
        success_case("routine", vec![], Some(payload.clone()), "none"),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "nope", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(raise_get("http"))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(raise_get("probe"))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(raise_get("other"))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                ready_named(false),
                Some(Value::object(vec![
                    ("status", Value::integer(500)),
                    ("body", receipt_template()),
                ])),
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        success_case("routine", vec![], None, "wrong-worker"),
        success_case("routine", vec![], None, "wrong-model"),
        success_case("routine", vec![("model", Value::integer(7))], None, "none"),
        success_case(
            "routine",
            vec![("model", Value::Bool(false))],
            None,
            "wrong-job",
        ),
        success_case("routine", vec![], None, "wrong-job"),
        success_case("routine", vec![], None, "stored-false"),
        success_case("routine", vec![], None, "stored-missing"),
        success_case("routine", vec![], None, "route-reason"),
        success_case("routine", vec![], None, "route-float"),
        success_case("routine", vec![], None, "drop-outcome"),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("$REPO", "routine", "off"),
            Value::Null,
            None,
            "route-strict",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (
                ready_named(false),
                Some(Value::object(vec![
                    ("status", Value::integer(200)),
                    ("body", Value::Array(vec![s("nope")])),
                ])),
            ),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "required"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "required"),
            Value::object(vec![("raise", s("JEV_UNDERSPECIFIED"))]),
            None,
            "none",
        ),
        case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "required"),
            judge_ok(model),
            None,
            "none",
        ),
        case(
            &WORKERS,
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &WORKERS,
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "routine", "required"),
            judge_ok(model),
            None,
            "none",
        ),
        case(
            &WORKERS,
            vec![],
            (ready_named(false), Some(post_ok())),
            ("nisi-smoke.mjs", "gpu-heavy", "required"),
            judge_ok(model),
            None,
            "none",
        ),
        case(
            &WORKERS,
            vec![],
            (ready_named(false), Some(post_ok())),
            ("$REPO", "gpu-heavy", "off"),
            Value::Null,
            Some(payload.clone()),
            "none",
        ),
        case(
            &WORKERS,
            vec![],
            (ready_named(false), Some(post_ok())),
            ("$REPO", "routine", "required"),
            Value::Null,
            None,
            "none",
        ),
        case(
            &["dual-gpu-pc"],
            vec![],
            (ready_named(false), Some(post_ok())),
            ("$REPO", "gpu-heavy", "off"),
            Value::Null,
            Some(payload),
            "none",
        ),
    ];
    if let Some(two) = cases.iter_mut().find(|item| {
        item.get("workers")
            .and_then(|value| value.get("dual-gpu-pc"))
            .is_some()
            && item
                .get("workers")
                .and_then(|value| value.get("m5-macbook-pro"))
                .is_some()
            && item
                .get("workers")
                .and_then(|value| value.get("monterey-mac-pro"))
                .is_none()
            && item.get("program").and_then(Value::as_str) == Some("nisi-smoke.mjs")
    }) {
        let mut script = Value::Object(Vec::new());
        script.set(
            "dual-gpu-pc",
            Value::object(vec![("GET", ready(Value::Bool(true), "dual-gpu-pc", true))]),
        );
        script.set(
            "m5-macbook-pro",
            Value::object(vec![
                ("GET", ready(Value::Bool(false), "m5-macbook-pro", true)),
                ("POST", post_ok()),
            ]),
        );
        two.set("script", script);
    }
    cases.extend(fault_cases());
    cases
}

// agiw/fleet_router_client.py: def probe(self)
fn fault_fuzz(rng: &mut XorShift64Star) -> Value {
    let kind = rng.below(6);
    let flip = rng.below(2) == 0;
    let (bad, good) = if flip {
        ("m5-macbook-pro", "dual-gpu-pc")
    } else {
        ("dual-gpu-pc", "m5-macbook-pro")
    };
    let workload = if rng.below(2) == 0 {
        "routine"
    } else {
        "gpu-heavy"
    };
    let op = if kind == 5 || rng.below(2) == 0 {
        "run"
    } else {
        "probe"
    };
    let bad_get = match kind {
        0 => status_body(
            if rng.below(2) == 0 { 204 } else { 404 },
            ready(Value::Bool(false), bad, true)
                .get("body")
                .unwrap()
                .clone(),
        ),
        1 => {
            let body = match rng.below(3) {
                0 => Value::Array(vec![s("nope")]),
                1 => s("nope"),
                _ => Value::Null,
            };
            status_body(200, body)
        }
        2 => match rng.below(4) {
            0 => ready_no_busy(bad),
            1 => ready(Value::integer(0), bad, true),
            2 => ready(s("no"), bad, true),
            _ => ready(Value::Null, bad, true),
        },
        3 => match rng.below(3) {
            0 => ready(Value::Bool(false), bad, false),
            1 => ready_model(bad, None),
            _ => ready_model(bad, Some(Value::integer(1))),
        },
        4 => ready(Value::Bool(true), bad, true),
        _ => ready_named(false),
    };
    if kind == 5 {
        let status: i128 = if rng.below(2) == 0 { 409 } else { 201 };
        if rng.below(2) == 0 {
            return case(
                &[bad, good],
                vec![],
                (ready_named(false), Some(post_status(status))),
                ("nisi-smoke.mjs", workload, "off"),
                Value::Null,
                None,
                "none",
            );
        }
        return case(
            &[good],
            vec![],
            (ready_named(false), Some(post_status(status))),
            ("nisi-smoke.mjs", workload, "off"),
            Value::Null,
            None,
            "none",
        );
    }
    duo(bad, bad_get, good, workload, op)
}

// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn fuzz_case(rng: &mut XorShift64Star) -> Value {
    if rng.below(4) == 0 {
        return fault_fuzz(rng);
    }
    let count = 1 + rng.below(3);
    let mut names = Vec::new();
    for _ in 0..count {
        let name = *rng.choice(&WORKERS);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        names.push("m5-macbook-pro");
    }
    let probe = *rng.choice(&[
        "ok",
        "http",
        "probe",
        "status",
        "body",
        "id",
        "busy",
        "other",
        "status-other",
        "body-null",
        "busy-missing",
        "model-false",
        "model-missing",
        "model-one",
        "busy-true",
    ]);
    let get = match probe {
        "http" => raise_get("http"),
        "probe" => raise_get("probe"),
        "other" => raise_get("other"),
        "status" => Value::object(vec![
            ("status", Value::integer(500)),
            ("body", Value::object(vec![])),
        ]),
        "status-other" => status_body(
            if rng.below(2) == 0 { 204 } else { 404 },
            ready(Value::Bool(false), "$WORKER", true)
                .get("body")
                .unwrap()
                .clone(),
        ),
        "body" => Value::object(vec![("status", Value::integer(200)), ("body", s("nope"))]),
        "body-null" => status_body(200, Value::Null),
        "id" => ready(Value::Bool(false), "mismatch", true),
        "busy" => ready(s("no"), "$WORKER", true),
        "busy-missing" => ready_no_busy("$WORKER"),
        "model-false" => ready(Value::Bool(false), "$WORKER", false),
        "model-missing" => ready_model("$WORKER", None),
        "model-one" => ready_model("$WORKER", Some(Value::integer(1))),
        "busy-true" => ready_named(true),
        _ => ready_named(rng.below(2) == 0),
    };
    let post_kind = *rng.choice(&[
        "ok",
        "http",
        "probe",
        "other",
        "status",
        "status-other",
        "not-object",
        "wrong-worker",
        "wrong-model",
        "wrong-job",
        "stored-false",
        "stored-missing",
        "route-reason",
        "route-strict",
        "route-float",
        "drop-outcome",
    ]);
    let (post, mutate) = match post_kind {
        "http" => (Some(raise_get("http")), "none"),
        "probe" => (Some(raise_get("probe")), "none"),
        "other" => (Some(raise_get("other")), "none"),
        "status" => (
            Some(Value::object(vec![
                ("status", Value::integer(500)),
                ("body", receipt_template()),
            ])),
            "none",
        ),
        "status-other" => (
            Some(post_status(if rng.below(2) == 0 { 409 } else { 201 })),
            "none",
        ),
        "not-object" => (
            Some(Value::object(vec![
                ("status", Value::integer(200)),
                ("body", Value::integer(1)),
            ])),
            "none",
        ),
        "ok" => (Some(post_ok()), "none"),
        other => (Some(post_ok()), other),
    };
    let mut extra = Vec::new();
    match rng.below(4) {
        0 => {}
        1 => extra.push(("model_timeout_s", Value::Null)),
        2 => extra.push(("model_timeout_s", Value::integer(30))),
        _ => extra.push(("model_timeout_s", Value::Float(12.5))),
    }
    match rng.below(3) {
        0 => {}
        1 => extra.push(("max_tokens", Value::Null)),
        _ => extra.push(("max_tokens", Value::integer(16 + rng.below(8) as i128))),
    }
    match rng.below(4) {
        0 => {}
        1 => extra.push(("disable_thinking", Value::Bool(true))),
        2 => extra.push(("disable_thinking", Value::Bool(false))),
        _ => extra.push(("disable_thinking", Value::integer(1))),
    }
    match rng.below(3) {
        0 => {}
        1 => extra.push(("response_format", Value::Null)),
        _ => extra.push(("response_format", Value::object(vec![("type", s("json"))]))),
    }
    match rng.below(4) {
        0 => {}
        1 => extra.push(("request_mode", Value::Null)),
        2 => extra.push(("request_mode", s("chat"))),
        _ => extra.push(("request_mode", s("raw"))),
    }
    let program = *rng.choice(&["nisi-smoke.mjs", "$REPO", "not-a-program.mjs"]);
    let workload = *rng.choice(&["routine", "gpu-heavy", "nope"]);
    let jev = *rng.choice(&["off", "required"]);
    let judge = match rng.below(3) {
        0 => Value::Null,
        1 => Value::object(vec![(
            "raise",
            s(rng.choice(&["JEV_UNDERSPECIFIED", "NOT_A_CODE"])),
        )]),
        _ => Value::object(vec![(
            "return",
            Value::object(vec![("underspecified", Value::Float(0.0))]),
        )]),
    };
    let payload = if rng.below(2) == 0 {
        None
    } else {
        Some(Value::object(vec![(
            "n",
            Value::integer(rng.below(4) as i128),
        )]))
    };
    let mut value = case(
        &names,
        extra,
        (get, post),
        (program, workload, jev),
        judge,
        payload,
        mutate,
    );
    if matches!(
        probe,
        "status-other"
            | "body"
            | "body-null"
            | "busy"
            | "busy-missing"
            | "model-false"
            | "model-missing"
            | "model-one"
            | "busy-true"
    ) && rng.below(2) == 0
    {
        value.set("op", s("probe"));
    }
    value
}

// windows_worker_receipt_check.py: def validate_job_receipt(receipt, *, expected_worker, expected_model=None, job_id=None, now=None)
fn inspected(inspect: &Value, key: &str) -> String {
    inspect
        .get("result")
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn dispatch_loaded_mode(mode: Option<&str>, lose_lane_config: bool) -> Value {
    let temp = suite_oracle::Cleanup(urandom::mkdtemp("router-mode-").unwrap());
    let root = &temp.0;
    let lane_config = root.join(fleet::ROUTER_CONFIG);
    fs::create_dir_all(lane_config.parent().unwrap()).unwrap();
    fs::write(&lane_config, "{}").unwrap();
    let fixture = root.join("fixture");
    fs::write(&fixture, [b'x'; 40]).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o600)).unwrap();
    let worker = "m5-macbook-pro";
    let mut row = Value::object(vec![
        ("url", s("http://127.0.0.1:9")),
        ("token_file", s(fixture.to_str().unwrap())),
    ]);
    if let Some(mode) = mode {
        row.set("request_mode", s(mode));
    }
    let config = Value::object(vec![("workers", Value::object(vec![(worker, row)]))]);
    let config_path = root.join("router.json");
    fs::write(&config_path, json::dumps(&config, json::DUMPS_COMPACT)).unwrap();
    let (workers, _) = load_workers(root, &config_path).unwrap();
    if lose_lane_config {
        fs::remove_file(lane_config).unwrap();
    }
    let mut sample = case(
        &[worker],
        vec![],
        (ready_named(false), Some(post_status(409))),
        ("tiny-arithmetic.mjs", "routine", "off"),
        Value::Null,
        None,
        "none",
    );
    sample.set("workers", workers.rows().clone());
    let answer = execute(root, &sample);
    let Value::Array(calls) = answer.get("calls").unwrap() else {
        panic!("missing transport calls");
    };
    let Value::Array(post) = &calls[1] else {
        panic!("missing dispatch");
    };
    assert_eq!(post[1].as_str(), Some("POST"));
    post[3].clone()
}

#[test]
fn explicit_chat_is_dispatched_when_router_default_is_chat() {
    let body = dispatch_loaded_mode(Some("chat"), false);
    assert_eq!(body.get("request_mode"), Some(&s("chat")));
}

#[test]
fn omitted_chat_stays_omitted_when_lane_config_disappears() {
    let body = dispatch_loaded_mode(None, true);
    assert_eq!(body.get("request_mode"), None);
}

#[test]
fn dispatch_preserves_non_chat_modes_and_sends_chat_overrides() {
    let mut oracle = Oracle::new(include_str!("fleet_router_client.pyfragment"));
    let root = prepare(&oracle.home);
    for (worker, chosen, sent) in [
        ("monterey-mac-pro", "chat", Some("chat")),
        (
            "monterey-mac-pro",
            "completion-grammar",
            Some("completion-grammar"),
        ),
        ("m5-macbook-pro", "chat", Some("chat")),
        (
            "m5-macbook-pro",
            "completion-grammar",
            Some("completion-grammar"),
        ),
    ] {
        let sample = case(
            &[worker],
            vec![("request_mode", s(chosen))],
            (ready_named(false), Some(post_ok())),
            ("tiny-arithmetic.mjs", "routine", "off"),
            Value::Null,
            None,
            "none",
        );
        let answer = compare(&mut oracle, &root, &sample);
        let Value::Array(calls) = answer.get("calls").unwrap() else {
            panic!("missing transport calls");
        };
        let Value::Array(post) = &calls[1] else {
            panic!("missing dispatch");
        };
        assert_eq!(post[1].as_str(), Some("POST"));
        assert_eq!(
            post[3].get("request_mode"),
            sent.map(s).as_ref(),
            "{worker}: {chosen}"
        );
    }
}

#[test]
fn refresh_expired_evidence() {
    let mut oracle = Oracle::new(include_str!("fleet_router_client.pyfragment"));
    let root = prepare(&oracle.home);
    let mut sample = case(
        &["m5-macbook-pro"],
        vec![],
        (ready_named(false), Some(post_ok())),
        ("nisi-smoke.mjs", "routine", "required"),
        judge_ok("jev-1"),
        None,
        "none",
    );
    for (model, ids, count) in [
        (Some("other"), vec![s("model-a"), s("other")], 1),
        (None, vec![s("model-a"), s("other")], 1),
        (None, vec![s("model-a")], 2),
    ] {
        let mut body = ready_named(false).get("body").unwrap().clone();
        if let Some(model) = model {
            body.set("model", s(model));
        } else {
            drop_key(&mut body, "model");
        }
        body.set("models", Value::Array(ids));
        let mut check = sample.clone();
        let reply = status_body(200, body);
        let script = script_get(&["m5-macbook-pro"], reply, Some(post_ok()));
        check.set("script", script);
        let answer = compare(&mut oracle, &root, &check);
        let Some(Value::Array(calls)) = answer.get("calls") else {
            panic!("missing calls")
        };
        assert_eq!(calls.len(), count, "{answer:?}");
    }
    for (delay, expected) in [(30.0, 2), (31.0, 3)] {
        sample.set(
            "now",
            Value::Array(vec![Value::Float(NOW), Value::Float(NOW + delay)]),
        );
        let answer = compare(&mut oracle, &root, &sample);
        let Some(Value::Array(calls)) = answer.get("calls") else {
            panic!("missing calls")
        };
        assert_eq!(calls.len(), expected, "{answer:?}");
    }
}

#[test]
// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn receipt_write_failure_preserves_validated_report_fields() {
    let mut oracle = Oracle::new(include_str!("fleet_router_client.pyfragment"));
    let root = prepare(&oracle.home);
    let failure = "RECEIPT_WRITE_FAILED";
    for (outcome, reason, mutation, expected) in [
        ("BLOCKED", failure, "", Some(failure)),
        ("COMPLETED", failure, "", Some(failure)),
        ("BLOCKED", "unrelated", "", None),
        (
            "BLOCKED",
            failure,
            "stored-false",
            Some("RECEIPT_INVALID:report-not-stored"),
        ),
    ] {
        let mut receipt = receipt_template();
        receipt.set("outcome", s(outcome));
        receipt.set("reason", s(reason));
        if outcome == "BLOCKED" {
            drop_key(&mut receipt, "receiptPath");
        }
        let sample = case(
            &["m5-macbook-pro"],
            vec![],
            (ready_named(false), Some(status_body(200, receipt))),
            ("nisi-smoke.mjs", "routine", "off"),
            Value::Null,
            None,
            mutation,
        );
        let answer = compare(&mut oracle, &root, &sample);
        let result = answer.get("result").unwrap();
        assert_eq!(result.get("outcome"), Some(&s("BLOCKED")));
        assert_eq!(result.get("reason").and_then(Value::as_str), expected);
        if mutation.is_empty() {
            assert_eq!(result.get("receipt_path"), Some(&Value::Null));
            assert_eq!(result.get("report_path"), Some(&s("report.txt")));
            assert_eq!(result.get("reportStored"), Some(&Value::Bool(true)));
        }
    }
}

#[test]
// agiw/fleet_router_client.py: def run(self, job_id, program="nisi-smoke.mjs", workload="routine", payload=None)
fn fleet_router_client_parity() {
    let mut oracle = Oracle::new(include_str!("fleet_router_client.pyfragment"));
    let root = prepare(&oracle.home);
    let inspect = oracle.ask(&Value::object(vec![("inspect", Value::Bool(true))]));
    let found = inspected(&inspect, "model");
    let model = if found.is_empty() {
        String::from("jev-1")
    } else {
        found
    };
    let source = inspected(&inspect, "source");
    let constants = inspected(&inspect, "constants");
    let pattern = inspected(&inspect, "model_id");
    let mut flags = [false; 8];
    let mut seen = Vec::new();
    for sample in fixed_cases(&model) {
        note(&mut flags, &mut seen, &compare(&mut oracle, &root, &sample));
    }
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        note(
            &mut flags,
            &mut seen,
            &compare(&mut oracle, &root, &fuzz_case(&mut rng)),
        );
    }
    let hint = format!(
        "seen {seen:?}\n--- validate_job_receipt ---\n{source}\n--- constants ---\n{constants}\n--- jev model {model} pattern {pattern} ---"
    );
    assert!(flags[0], "successful dispatch\n{hint}");
    assert!(flags[1], "DISPATCH_FAILED; seen {seen:?}");
    assert!(flags[2], "DISPATCH_REFUSED; seen {seen:?}");
    assert!(flags[3], "RECEIPT_INVALID:ROUTE_MISMATCH; seen {seen:?}");
    assert!(flags[4], "RECEIPT_INVALID other; seen {seen:?}");
    assert!(flags[5], "PROGRAM_REFUSED; seen {seen:?}");
    assert!(flags[6], "raised; seen {seen:?}");
    assert!(flags[7], "JEV_PREANALYSIS_FAILED; seen {seen:?}");
    let coverage = oracle.ask(&Value::object(vec![("coverage", Value::Bool(true))]));
    assert_eq!(
        coverage
            .get("result")
            .and_then(|value| value.get("coverage"))
            .and_then(Value::as_str),
        Some("ok"),
        "coverage {}",
        json::dumps(&coverage, json::DUMPS_COMPACT)
    );
}
