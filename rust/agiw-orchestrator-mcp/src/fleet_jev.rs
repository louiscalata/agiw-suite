use crate::fleet_state::{equal, text, FleetError};
use crate::json::{self, Value};
use crate::mem_guard_common::{finite, number_in};
use std::path::Path;

pub const JEV_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
pub const JEV_MODEL: &str = "jev-1.16.0";
pub const KEY_ENV: &str = "TYPESAFE_API_KEY";
pub const UNDERSPECIFIED_THRESHOLD: f64 = 0.5;
pub const RESPONSE_LIMIT: usize = 1024 * 1024;
pub const TASKS: &str = "preview-pilot/program-tasks.json";
const INVALID: &str = "JEV_RESPONSE_INVALID";
const UNAVAILABLE: &str = "JEV_UNAVAILABLE";
const REQUIRED: &str = "JEV_API_KEY_REQUIRED";
const TASK_INVALID: &str = "JEV_TASK_INVALID";
const MISMATCH: &str = "JEV_MODEL_MISMATCH";
pub const ERROR_CODES: [&str; 6] = [
    TASK_INVALID,
    REQUIRED,
    UNAVAILABLE,
    INVALID,
    MISMATCH,
    "JEV_UNDERSPECIFIED",
];
pub const DUMPS: json::Dumps = json::Dumps {
    separators: json::DEFAULT,
    indent: None,
    sort_keys: false,
};
type Result<T> = std::result::Result<T, FleetError>;

// fleet_jev.py: def __init__(self, code)
pub fn jev_error(code: &str) -> FleetError {
    FleetError {
        code: "JEVERROR",
        message: if ERROR_CODES.contains(&code) {
            code
        } else {
            UNAVAILABLE
        }
        .into(),
    }
}

// fleet_jev.py: def plan_questions()
pub fn plan_questions() -> Value {
    let s = Value::string;
    Value::object(vec![
        ("plan",Value::object(vec![
            ("type",s("choice")),
            ("instructions",s("How much working-through does a careful model need to answer `task` correctly?")),
            ("criteria",Value::object(vec![
                ("direct",s("A single lookup, extraction, classification or formatting step; the answer follows directly from the input.")),
                ("reason",s("Several dependent steps, exact arithmetic, calendar or ordering rules, or edge cases that are easy to get wrong without working through them."))
            ]))
        ])),
        ("underspecified",Value::object(vec![
            ("type",s("noul")),
            ("instructions",s("Is `task` missing information needed to produce exactly one correct answer?"))
        ]))
    ])
}

// fleet_jev.py: def _unique(pairs)
pub fn unique(pairs: Vec<(json::PyStr, Value)>) -> Result<Value> {
    let mut seen = std::collections::HashSet::new();
    if pairs.iter().any(|(key, _)| !seen.insert(key)) {
        return Err(FleetError {
            code: "VALUEERROR",
            message: "DUPLICATE_KEY".into(),
        });
    }
    Ok(Value::Object(pairs))
}

// fleet_jev.py: def task_state(program)
pub fn task_state_at(program: &Value, path: &Path) -> Result<Value> {
    let invalid = || jev_error(TASK_INVALID);
    let bytes = std::fs::read(path).map_err(|_| invalid())?;
    let text = crate::json_bytes::decode_unicode(&bytes).map_err(|_| invalid())?;
    let manifest = json::decode_with_pairs_hook(&text).map_err(|_| invalid())?;
    let task = manifest
        .get("tasks")
        .and_then(|tasks| tasks.get(program.as_pystr()?))
        .ok_or_else(invalid)?;
    let nonempty = |v: &Value| v.as_pystr().is_some_and(|s| !s.strip().is_empty());
    if manifest.get("schemaVersion")!=Some(&Value::integer(1)) || !matches!(task,Value::Object(fields) if fields.len()==5)
    || !["taskId","mode","language"].iter().all(|k|task.get(k).is_some_and(nonempty))
    || !["allowedFiles","acceptanceCriteria"].iter().all(|k|matches!(task.get(k),Some(Value::Array(rows)) if !rows.is_empty()&&rows.iter().all(nonempty))){
        return Err(invalid())
    }
    Ok(Value::object(vec![("task", task.clone())]))
}

// fleet_jev.py: def task_state(program)
pub fn task_state(root: &Path, program: &Value) -> Result<Value> {
    task_state_at(program, &root.join(TASKS))
}

// fleet_jev.py: def _probability(value)
pub fn probability(value: &Value) -> bool {
    number_in(Some(value), 0.0, 1.0).is_some()
}

// fleet_jev.py: def _summary(response)
fn model_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

// fleet_jev.py: def _summary(response)
pub fn summary(response: &Value) -> Result<Value> {
    let invalid = || jev_error(INVALID);
    let model = response
        .get("model")
        .and_then(text)
        .filter(|v| model_id(v))
        .ok_or_else(invalid)?;
    let Some(answers @ Value::Object(pairs)) = response.get("answers") else {
        return Err(invalid());
    };
    let plan = answers.get("plan").ok_or_else(invalid)?;
    let under = answers.get("underspecified").ok_or_else(invalid)?;
    let choice = plan
        .get("choice")
        .and_then(text)
        .filter(|v| matches!(*v, "direct" | "reason"))
        .ok_or_else(invalid)?;
    let noul = under
        .get("noul")
        .filter(|v| probability(v))
        .ok_or_else(invalid)?;
    if pairs.len() != 2
        || [plan, under]
            .iter()
            .any(|answer| answer.get("confidence").is_some_and(|v| !probability(v)))
    {
        return Err(invalid());
    }
    Ok(Value::object(vec![
        ("jevModel", Value::string(model)),
        ("plan", Value::string(choice)),
        (
            "confidence",
            plan.get("confidence").cloned().unwrap_or(Value::Null),
        ),
        ("underspecified", noul.clone()),
    ]))
}

// fleet_jev.py: def _evidence_response(summary)
pub fn evidence_response(summary: &Value) -> Value {
    let field = |k| summary.get(k).expect("validated summary").clone();
    let mut plan = Value::object(vec![("choice", field("plan"))]);
    let confidence = field("confidence");
    if confidence != Value::Null {
        plan.set("confidence", confidence)
    }
    Value::object(vec![
        ("model", field("jevModel")),
        (
            "answers",
            Value::object(vec![
                ("plan", plan),
                (
                    "underspecified",
                    Value::object(vec![("noul", field("underspecified"))]),
                ),
            ]),
        ),
    ])
}

pub struct Request<'a> {
    pub endpoint: &'static str,
    pub method: &'static str,
    pub content_type: &'static str,
    pub authorization: &'a str,
    pub body: String,
    pub timeout_s: f64,
    pub limit: usize,
}

pub struct JevJudge<'a> {
    credential: &'a str,
    pub model: &'a str,
    pub timeout_s: f64,
}

impl<'a> JevJudge<'a> {
    // fleet_jev.py: def __init__(self, api_key, model=JEV_MODEL, timeout_s=60, opener=None)
    pub fn new(credential: &'a str, model: &'a str, timeout_s: f64) -> Self {
        Self {
            credential,
            model,
            timeout_s,
        }
    }

    // fleet_jev.py: def __call__(self, state, questions)
    pub fn call(
        &self,
        state: &Value,
        questions: &Value,
        open: impl FnOnce(Request<'_>) -> Option<(u16, Vec<u8>)>,
    ) -> Result<Value> {
        if self.credential.is_empty() || !self.credential.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(jev_error(REQUIRED));
        }
        if !model_id(self.model) {
            return Err(jev_error(MISMATCH));
        }
        if !self.timeout_s.is_finite()
            || self.timeout_s <= 0.0
            || !finite(state)
            || !finite(questions)
        {
            return Err(jev_error(UNAVAILABLE));
        }
        let body = Value::object(vec![
            ("model", Value::string(self.model)),
            ("state", state.clone()),
            ("questions", questions.clone()),
        ]);
        let request = Request {
            endpoint: JEV_ENDPOINT,
            method: "POST",
            content_type: "application/json",
            authorization: &format!("Bearer {}", self.credential),
            body: json::dumps(&body, DUMPS),
            timeout_s: self.timeout_s,
            limit: RESPONSE_LIMIT + 1,
        };
        let Some((200, raw)) = open(request) else {
            return Err(jev_error(UNAVAILABLE));
        };
        self.decode(&raw)
    }

    // fleet_jev.py: def _decode(self, raw)
    pub fn decode(&self, raw: &[u8]) -> Result<Value> {
        if raw.len() > RESPONSE_LIMIT {
            return Err(jev_error(INVALID));
        }
        let raw = std::str::from_utf8(raw).map_err(|_| jev_error(INVALID))?;
        let result =
            json::decode_with_hooks(raw, json::LOADS_UNIQUE, 0).map_err(|_| jev_error(INVALID))?;
        summary(&result)?;
        if json::dumps(&result, DUMPS).contains(self.credential) {
            return Err(jev_error(INVALID));
        }
        if self.model != "jev-latest" && result.get("model").and_then(text) != Some(self.model) {
            return Err(jev_error(MISMATCH));
        }
        Ok(result)
    }
}

pub type Judge<'a> = dyn FnMut(&Value, &Value) -> Result<Value> + 'a;

// fleet_jev.py: def preanalyze(program, judge)
pub fn preanalyze(root: &Path, program: &Value, judge: Option<&mut Judge<'_>>) -> Result<Value> {
    let state = task_state(root, program)?;
    let questions = plan_questions();
    let response = judge.ok_or_else(|| jev_error(REQUIRED))?(&state, &questions).map_err(|e| {
        if e.code == "JEVERROR" {
            e
        } else {
            jev_error(UNAVAILABLE)
        }
    })?;
    let mut summary = summary(&response)?;
    if crate::mem_guard_common::number(summary.get("underspecified")).expect("validated")
        >= UNDERSPECIFIED_THRESHOLD
    {
        return Err(jev_error("JEV_UNDERSPECIFIED"));
    }
    let mut out = Value::object(vec![("status", Value::string("ok"))]);
    let projected = evidence_response(&summary);
    let Value::Object(fields) = &mut summary else {
        unreachable!()
    };
    for (k, v) in fields.drain(..) {
        out.set(&k, v);
    }
    out.set(
        "request",
        Value::object(vec![("state", state), ("questions", questions)]),
    );
    out.set("response", projected);
    Ok(out)
}

// fleet_jev.py: def valid_evidence(jev, program)
pub fn valid_evidence(root: &Path, jev: &Value, program: &Value) -> bool {
    if !matches!(jev,Value::Object(fields) if fields.len()==6) {
        return false;
    }
    let Some(response) = jev.get("response") else {
        return false;
    };
    let Ok(summary) = summary(response) else {
        return false;
    };
    let Value::Object(fields) = &summary else {
        unreachable!()
    };
    crate::mem_guard_common::number(summary.get("underspecified"))
        .is_some_and(|v| v < UNDERSPECIFIED_THRESHOLD)
        && equal(response, &evidence_response(&summary))
        && jev.get("underspecified").is_some_and(probability)
        && jev
            .get("confidence")
            .is_some_and(|c| c == &Value::Null || probability(c))
        && fields
            .iter()
            .all(|(k, v)| jev.get(k).is_some_and(|x| equal(v, x)))
        && task_state(root, program).is_ok_and(|state| {
            jev.get("request").is_some_and(|r| {
                equal(
                    r,
                    &Value::object(vec![("state", state), ("questions", plan_questions())]),
                )
            })
        })
}

// fleet_jev.py: def redirect_request(self, *args)
pub fn redirect_request() -> Option<()> {
    None
}
