use crate::eci_fast_check::values::s;
use crate::eci_jobs::{valid_job_id, Engine, JobError, Refused, FACT_FIELDS, INTEGER_FACTS};
use crate::json::{PyStr, Value};

pub const STATUS_PATH: &str = "/api/eci-jobs";
pub const PREVIEW_PATH: &str = "/api/eci-jobs/preview";
pub const MAX_QUERY_BYTES: usize = 4096;
const TEXT_FIELDS: &[&str] = &[
    "submission_id",
    "target",
    "model_id",
    "sample_set",
    "wall_budget_s",
];
const INTEGER_FIELDS: &[&str] = &["count", "max_tokens", "request_timeout_s"];
const FACT_PREFIX: &str = "facts.";

// eci_job_routes.py: def _bad_query()
pub fn bad_query() -> Refused {
    Refused::new(
        "invalid_request",
        "The preview query is not a valid check request.",
    )
}

// eci_job_routes.py: def _integer(text)
pub fn integer(text: &str) -> Result<Value, Refused> {
    if !(1..=10).contains(&text.len())
        || (text.len() > 1 && text.starts_with('0'))
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad_query());
    }
    Ok(Value::Integer(text.to_owned()))
}

// CPython 3.13, Lib/urllib/parse.py: def unquote_plus(string, encoding='utf-8', errors='replace')
fn unquote_plus(text: &str) -> Result<String, Refused> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut input = text.as_bytes();
    while let Some((&first, rest)) = input.split_first() {
        input = rest;
        if let (b'%', [a, b, tail @ ..]) = (first, rest) {
            if let (Some(high), Some(low)) =
                (char::from(*a).to_digit(16), char::from(*b).to_digit(16))
            {
                bytes.push((high * 16 + low) as u8);
                input = tail;
                continue;
            }
        }
        bytes.push(if first == b'+' { b' ' } else { first });
    }
    String::from_utf8(bytes).map_err(|_| bad_query())
}

// eci_job_routes.py: def request_from_query(query)
pub fn request_from_query(query: &Value) -> Result<Value, Refused> {
    let Value::String(query) = query else {
        return Err(bad_query());
    };
    if query.is_empty() || crate::json::text::codepoints(query).count() > MAX_QUERY_BYTES {
        return Err(bad_query());
    }
    let mut request = Value::Object(Vec::new());
    let mut facts = Value::Object(Vec::new());
    for pair in query.split('&') {
        let at = pair
            .codepoints()
            .position(|c| c == 61)
            .ok_or_else(bad_query)?;
        let name = unquote_plus(pair.slice(0, at).as_str().ok_or_else(bad_query)?)?;
        let mut text = PyStr::new();
        let mut chunk = String::new();
        for code in pair.codepoints().skip(at + 1) {
            if let Some(c) = char::from_u32(code) {
                chunk.push(c);
            } else {
                text.push_str(&unquote_plus(&chunk)?);
                chunk.clear();
                text.push_codepoint(code);
            }
        }
        text.push_str(&unquote_plus(&chunk)?);
        if let Some(fact) = name.strip_prefix(FACT_PREFIX) {
            if !FACT_FIELDS.contains(&fact) || facts.contains_key(fact) {
                return Err(bad_query());
            }
            let value = if INTEGER_FACTS.contains(&fact) {
                integer(text.as_str().ok_or_else(bad_query)?)?
            } else {
                Value::string(text)
            };
            facts.set(fact, value);
            continue;
        }
        if request.contains_key(&name) {
            return Err(bad_query());
        }
        let value = match name.as_str() {
            field if TEXT_FIELDS.contains(&field) => Value::string(text),
            field if INTEGER_FIELDS.contains(&field) => {
                integer(text.as_str().ok_or_else(bad_query)?)?
            }
            "disable_thinking" if matches!(text.as_str(), Some("true" | "false")) => {
                Value::Bool(text == "true")
            }
            _ => return Err(bad_query()),
        };
        request.set(&name, value);
    }
    if facts.truthy() {
        request.set("facts", facts);
    }
    Ok(request)
}

pub struct ReadOnlyRoutes {
    pub(crate) engine: Box<Engine>,
    pub(crate) copy_depth: usize,
}

impl ReadOnlyRoutes {
    // eci_job_routes.py: def __init__(self, engine)
    pub fn new(engine: impl Into<Option<Engine>>) -> Result<Self, JobError> {
        let engine = engine
            .into()
            .ok_or_else(|| JobError::new("ValueError", "routes need a check-job engine"))?;
        Ok(Self {
            engine: Box::new(engine),
            copy_depth: crate::eci_jobs::STATUS_COPY_DEPTH,
        })
    }

    // eci_job_routes.py: def __call__(self, path, query)
    pub fn call(&self, path: &Value, query: &Value) -> Result<(u16, Value), JobError> {
        let result = match path.as_str() {
            Some(STATUS_PATH) => self.engine.status_at(self.copy_depth),
            Some(PREVIEW_PATH) => {
                request_from_query(query).and_then(|request| self.engine.preview(&request))
            }
            other => match other
                .and_then(|path| path.strip_prefix("/api/eci-jobs/jobs/"))
                .filter(|id| valid_job_id(id))
            {
                Some(id) => self.engine.job_at(id, self.copy_depth),
                None => Err(Refused::new("not_found", "No such check-job route.")),
            },
        };
        match result {
            Ok(body) => Ok((200, body)),
            Err(error) if error.code == "recursion" => {
                Err(JobError::new("RecursionError", error.message))
            }
            Err(refusal) => {
                let status = match refusal.code {
                    "invalid_request" => 400,
                    "unknown_job" | "not_found" => 404,
                    "not_owner" | "journal_unavailable" => 503,
                    _ => 409,
                };
                Ok((
                    status,
                    Value::object(vec![
                        ("status", s("refused")),
                        ("code", s(refusal.code)),
                        ("message", s(refusal.message)),
                    ]),
                ))
            }
        }
    }
}
