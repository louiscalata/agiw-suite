use crate::fraction::Fraction;
use crate::json::{self, Value};
use crate::py_int::PyInt;
use crate::{python_casefold, python_datetime, python_str, sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod assessment;
mod runner;
pub mod values;
pub use assessment::*;
pub use runner::*;
use values::*;

pub const PROTOCOL: &str = "agiw-fast-check-v1";
pub const SCHEMA_VERSION: usize = 2;
pub const PLAN_VERSION: &str = "fast-check-plan-v1";
pub const MAX_CONSECUTIVE_ERRORS: usize = 3;
pub const STANDARD_POST: &[(&str, &str)] = &[
    ("min_coverage", "1"),
    ("max_interval_width", "0.2"),
    ("max_error_rate", "0.01"),
    ("max_truncation_rate", "0.05"),
    ("max_unparsed_rate", "0.10"),
];
pub const COMPARISON_SETTINGS: &[&str] = &[
    "scorer_id",
    "prompt_template_id",
    "backend",
    "backend_version",
    "temperature",
    "max_tokens",
    "ctx",
    "seed",
    "stop",
    "system_message",
    "n_epochs",
];
const SAMPLING: &str = "simple_random_without_replacement";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError(pub String, &'static str);

impl ValidationError {
    pub const CODE: &'static str = "VALIDATIONERROR";

    // eci_fast_check.py: def load(path)
    fn io(error: std::io::Error, path: &Path) -> Self {
        use crate::mem_guard_common::{filename, os_error};
        if error.raw_os_error().is_none() && path.as_os_str().as_encoded_bytes().contains(&0) {
            return Self("embedded null byte".into(), "VALUEERROR");
        }
        let error = os_error(&error, Some(filename(path)), None);
        Self(error.text(), error.code())
    }

    // CPython 3.13, Objects/exceptions.c: BaseException_init(self, args, kwds) inherited by eci_fast_check.py: ValidationError
    pub fn new(message: &str) -> Self {
        Self(message.to_owned(), Self::CODE)
    }

    // CPython 3.13, Objects/typeobject.c: type_name(type, context) as used by eci_fast_check.py: def run_check(plan, datasets, answer, **options)
    pub fn code(&self) -> &'static str {
        self.1
    }
}

impl From<crate::python_sum::FloatError> for ValidationError {
    // eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
    fn from(error: crate::python_sum::FloatError) -> Self {
        Self(error.message.to_owned(), error.code)
    }
}

impl std::fmt::Display for ValidationError {
    // CPython 3.13, Objects/exceptions.c: BaseException_str(self) inherited by eci_fast_check.py: ValidationError
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValidationError {}

pub type EciResult<T> = Result<T, ValidationError>;

// eci_fast_check.py: def canonical(value) using allow_nan=False
pub(crate) fn finite(value: &Value) -> bool {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Float(n) if !n.is_finite() => return false,
            Value::Array(items) => pending.extend(items),
            Value::Object(entries) => pending.extend(entries.iter().map(|(_, v)| v)),
            _ => {}
        }
    }
    true
}

// eci_fast_check.py: def canonical(value)
pub fn canonical(value: &Value) -> String {
    assert!(finite(value), "ValueError");
    json::dumps(value, json::DUMPS_COMPACT_SORTED)
}

// eci_fast_check.py: def digest(value)
pub fn digest(value: &Value) -> String {
    sha256::hexdigest(canonical(value).as_bytes())
}

// eci_fast_check.py: def fields(value, names)
pub fn fields(value: &Value, names: &str) -> EciResult<()> {
    let expected: BTreeSet<_> = names
        .split(python_str::isspace)
        .filter(|k| !k.is_empty())
        .collect();
    let Value::Object(entries) = value else {
        return Err(ValidationError::new("missing or unexpected fields"));
    };
    if entries.len() != expected.len()
        || entries
            .iter()
            .any(|(key, _)| !key.as_str().is_some_and(|k| expected.contains(k)))
    {
        return Err(ValidationError::new("missing or unexpected fields"));
    }
    Ok(())
}

// eci_fast_check.py: def string(value, nullable=False)
pub fn string(value: &Value, nullable: bool) -> EciResult<()> {
    if nullable && value == &Value::Null
        || matches!(value, Value::String(v) if !v.strip().is_empty())
    {
        Ok(())
    } else {
        Err(ValidationError::new("expected nonempty text"))
    }
}

// eci_fast_check.py: def numeric(value, low=0, high=None, nullable=False, integer=False)
pub fn numeric(
    value: &Value,
    low: &Value,
    high: Option<&Value>,
    nullable: bool,
    integer: bool,
) -> EciResult<()> {
    if nullable && value == &Value::Null {
        return Ok(());
    }
    if !(matches!(value, Value::Integer(_)) || !integer && matches!(value, Value::Float(_))) {
        return Err(ValidationError::new("expected a number"));
    }
    let n = number(value).map_err(|_| ValidationError::new("number outside allowed range"))?;
    let compare = |limit: &Value| {
        let bound = match limit {
            Value::Bool(b) => f64::from(*b),
            Value::Integer(digits) => digits.parse().unwrap(),
            _ => number(limit).unwrap(),
        };
        let order = n.partial_cmp(&bound)?;
        Some(match (value, limit) {
            _ if !order.is_eq() => order,
            (Value::Integer(_), Value::Integer(_)) => int(value).compare(&int(limit)),
            (Value::Float(_), Value::Integer(_)) => PyInt::from_f64(n).compare(&int(limit)),
            (Value::Integer(_), Value::Float(_)) => int(value).compare(&PyInt::from_f64(bound)),
            _ => order,
        })
    };
    if !n.is_finite()
        || !compare(low).is_some_and(|o| o.is_ge())
        || high.is_some_and(|h| !compare(h).is_some_and(|o| o.is_le()))
    {
        return Err(ValidationError::new("number outside allowed range"));
    }
    Ok(())
}

// eci_fast_check.py: def decimal(value, low="0", high="1", *, positive=False)
pub fn decimal(
    value: &Value,
    low: &str,
    high: Option<&str>,
    positive: bool,
) -> EciResult<Fraction> {
    let invalid = || ValidationError::new("expected exact decimal string");
    let Some(v) = value.as_str() else {
        return Err(invalid());
    };
    let valid_digits =
        |digits: &str| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = v.split_once('.').map_or((v, None), |(a, b)| (a, Some(b)));
    if !valid_digits(whole)
        || (whole.len() > 1 && whole.starts_with('0'))
        || fraction.is_some_and(|f| !valid_digits(f))
    {
        return Err(invalid());
    }
    if oversized_decimal(value) {
        let count = if whole.len() > json::INT_MAX_STR_DIGITS {
            whole.len()
        } else {
            fraction.unwrap().len()
        };
        let limit = json::INT_MAX_STR_DIGITS;
        return Err(ValidationError(
            format!("Exceeds the limit ({limit} digits) for integer string conversion: \
                     value has {count} digits; use sys.set_int_max_str_digits() to increase the limit"),
            "VALUEERROR",
        ));
    }
    let result = frac(value);
    if result.compare(&low.parse().unwrap()).is_lt()
        || high.is_some_and(|h| result.compare(&h.parse().unwrap()).is_gt())
        || positive && result.numerator().is_zero()
    {
        return Err(ValidationError::new("decimal outside allowed range"));
    }
    Ok(result)
}

// eci_fast_check.py: def significance(value)
pub fn significance(value: &Value) -> EciResult<Fraction> {
    let alpha = decimal(value, "0", Some("1"), true)?;
    if alpha.numerator() == alpha.denominator() {
        return Err(ValidationError::new("alpha must be below one"));
    }
    Ok(alpha)
}

// eci_fast_check.py: def sha(value, nullable=False)
pub fn sha(value: &Value, nullable: bool) -> EciResult<()> {
    if nullable && value == &Value::Null
        || matches!(value.as_str(), Some(v) if v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    {
        Ok(())
    } else {
        Err(ValidationError::new("expected lowercase SHA-256"))
    }
}

// eci_fast_check.py: def timestamp(value)
pub fn timestamp(value: &Value) -> EciResult<i64> {
    string(value, false)?;
    let invalid = || ValidationError::new("timestamp requires a timezone and seconds");
    let timestamp = value.as_str().ok_or_else(invalid)?;
    let mut chars = timestamp.chars().peekable();
    let digit = |c: char| python_str::decimal_value(c).is_some();
    let matches = |c: Option<char>, pattern: char| match pattern {
        'd' => c.is_some_and(digit),
        other => c == Some(other),
    };
    if !"dddd-dd-ddTdd:dd:dd"
        .chars()
        .all(|p| matches(chars.next(), p))
    {
        return Err(invalid());
    }
    if chars.next_if_eq(&'.').is_some() {
        if !chars.next().is_some_and(digit) {
            return Err(invalid());
        }
        while chars.next_if(|c| digit(*c)).is_some() {}
    }
    match chars.next() {
        Some('Z') => {}
        Some('+' | '-') if "dd:dd".chars().all(|p| matches(chars.next(), p)) => {}
        _ => return Err(invalid()),
    }
    if chars.next().is_some() {
        return Err(invalid());
    }
    python_datetime::fromisoformat(timestamp)
        .ok_or_else(|| ValidationError::new("invalid timestamp"))
}

// eci_fast_check.py: def json_value(value)
pub fn json_value(value: &Value) -> EciResult<()> {
    json_value_at(value, 1)
}

// eci_fast_check.py: def json_value(value)
pub(crate) fn json_value_at(value: &Value, callers: usize) -> EciResult<()> {
    let mut pending = vec![(value, callers + 1)];
    while let Some((value, frames)) = pending.pop() {
        let helper = matches!(
            value,
            Value::Object(_) | Value::Integer(_) | Value::Float(_)
        );
        if frames + usize::from(helper) > 1000 {
            return Err(ValidationError(
                "maximum recursion depth exceeded".into(),
                "RECURSIONERROR",
            ));
        }
        match value {
            Value::Array(items) => pending.extend(items.iter().rev().map(|v| (v, frames + 1))),
            Value::Object(entries) => {
                pending.extend(entries.iter().rev().map(|(_, v)| (v, frames + 1)))
            }
            Value::Integer(_) | Value::Float(_) => {
                numeric(value, &Value::Float(-f64::MAX), None, false, false)?
            }
            _ => {}
        }
    }
    Ok(())
}

// eci_fast_check.py: def unique_object(pairs)
pub fn unique_object(entries: &[(String, Value)]) -> EciResult<Value> {
    let mut keys = BTreeSet::new();
    if entries.iter().any(|(key, _)| !keys.insert(key)) {
        return Err(ValidationError::new("duplicate JSON key"));
    }
    Ok(Value::Object(
        entries.iter().map(|(k, v)| (k.into(), v.clone())).collect(),
    ))
}

// eci_fast_check.py: def load(path)
pub fn load(path: &Path) -> EciResult<Value> {
    let path = crate::bundle_nisi::pure_path(path);
    let bytes = std::fs::read(&path).map_err(|e| ValidationError::io(e, &path))?;
    let data = python_str::utf8_decode(&bytes)
        .map_err(|message| ValidationError(message, "UNICODEDECODEERROR"))?;
    load_text(&python_str::universal_newlines(&data), 2)
}

// eci_fast_check.py: def load(path)
fn load_text(data: &str, frames: usize) -> EciResult<Value> {
    let value =
        json::decode_with_message(data, json::LOADS_UNIQUE, false).map_err(|(code, message)| {
            match code {
                "OBJECT_PAIRS_HOOK" => ValidationError::new("duplicate JSON key"),
                _ => ValidationError(message, code),
            }
        })?;
    json_value_at(&value, frames)?;
    Ok(value)
}

// eci_fast_check.py: def population(rows)
pub fn population(rows: &Value) -> EciResult<Value> {
    let Value::Array(items) = rows else {
        return Err(ValidationError::new("dataset must be a nonempty array"));
    };
    if items.is_empty() {
        return Err(ValidationError::new("dataset must be a nonempty array"));
    }
    let mut sorted = BTreeMap::new();
    for row in items {
        if !matches!(row, Value::Object(_)) {
            return Err(ValidationError::new("dataset row must be an object"));
        }
        string(get(row, "id"), false)?;
        if sorted
            .insert(at(row, "id").as_pystr().expect("id"), row)
            .is_some()
        {
            return Err(ValidationError::new("duplicate dataset item id"));
        }
        json_value(row)?;
    }
    Ok(Value::Array(sorted.into_values().cloned().collect()))
}

// eci_fast_check.py: def demonstrations_for(benchmark, source)
pub fn demonstrations_for(benchmark: &Value, source: &Value) -> EciResult<Value> {
    assert!(matches!(source, Value::Object(_)), "AttributeError");
    let demos = source.get("demonstrations");
    if demos.is_some_and(|d| !matches!(d, Value::Array(_)) || benchmark != &s("gsm8k")) {
        return Err(ValidationError::new(
            "demonstrations must be a GSM8K training-example list",
        ));
    }
    let question = |v: &json::PyStr| {
        let mut normalized = json::PyStr::new();
        let mut space = false;
        for c in v.codepoints() {
            if char::from_u32(c).is_some_and(python_str::isspace) {
                space = !normalized.is_empty();
            } else {
                if space {
                    normalized.push(' ');
                    space = false;
                }
                normalized.push_codepoint(c);
            }
        }
        normalized.map_utf8(python_casefold::casefold)
    };
    let mut questions = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let items = at(source, "items");
    let rows = match items {
        Value::String(_) | Value::Object(_) if !items.truthy() => &[][..],
        _ => array(items),
    };
    for row in rows {
        if let Value::String(q) = get(row, "question") {
            questions.insert(question(q));
        }
        match at(row, "id") {
            Value::String(id) => {
                ids.insert(id);
            }
            Value::Array(_) | Value::Object(_) => panic!("TypeError"),
            _ => {}
        }
    }
    let Some(demos) = demos else {
        return Ok(Value::Array(Vec::new()));
    };
    for demo in array(demos) {
        if !demo.contains_key("question")
            || !demo.contains_key("answer")
            || pairs(demo).iter().any(|(key, _)| {
                !matches!(
                    key.as_str(),
                    Some("id" | "question" | "answer" | "rationale")
                )
            })
        {
            return Err(ValidationError::new(
                "demonstration requires question/answer and optional id/rationale",
            ));
        }
        for (_, value) in pairs(demo) {
            string(value, false)?;
        }
        if !questions.insert(question(at(demo, "question").as_pystr().expect("question")))
            || demo
                .get("id")
                .is_some_and(|id| !ids.insert(id.as_pystr().expect("id")))
        {
            return Err(ValidationError::new(
                "demonstrations must be unique and disjoint from test items",
            ));
        }
    }
    Ok(demos.clone())
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
fn baseline_chance(benchmark: &str) -> Option<Value> {
    match benchmark {
        "arc" => Some(s("0.25")),
        "gsm8k" => Some(s("0")),
        "winogrande" => Some(s("0.5")),
        _ => None,
    }
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None) priority(item_id)
fn priorities(seed: &Value, ids: &mut [Value]) {
    ids.sort_by_cached_key(|id| {
        (
            digest(&Value::Array(vec![seed.clone(), id.clone()])),
            id.as_pystr().expect("id").clone(),
        )
    });
}

// eci_fast_check.py: def make_plan(datasets, count=200, version=PLAN_VERSION, wall_budget_s=None)
pub fn make_plan(
    datasets: &Value,
    requested: &Value,
    version: &Value,
    wall_budget_s: &Value,
) -> EciResult<Value> {
    numeric(requested, &num(1), None, false, true)?;
    string(version, false)?;
    if wall_budget_s != &Value::Null {
        decimal(wall_budget_s, "0", None, true)?;
    }
    if !matches!(datasets, Value::Object(v) if !v.is_empty()) {
        return Err(ValidationError::new("at least one benchmark is required"));
    }
    let mut benchmarks = Vec::new();
    let mut sources: Vec<_> = pairs(datasets).iter().collect();
    sources.sort_by_key(|(k, _)| k);
    for (name, source) in sources {
        let benchmark = s(name);
        string(&benchmark, false)?;
        let allowed = [
            "items",
            "revision",
            "chance",
            "stratum_key",
            "answer_options",
            "demonstrations",
        ];
        if !matches!(source, Value::Object(entries) if entries.iter().all(|(key, _)| key.as_str().is_some_and(|s| allowed.contains(&s))))
        {
            return Err(ValidationError::new("invalid dataset descriptor"));
        }
        let population = population(get(source, "items"))?;
        let rows = array(&population);
        demonstrations_for(&benchmark, source)?;
        let revision = get(source, "revision");
        string(revision, true)?;
        let baseline = name.as_str().and_then(baseline_chance);
        let chance = source
            .get("chance")
            .or(baseline.as_ref())
            .unwrap_or(const { &Value::Null });
        let positive = if chance != &Value::Null {
            let exact = decimal(chance, "0", Some("1"), false)?;
            if exact.numerator() == exact.denominator() {
                return Err(ValidationError::new("chance must be below one"));
            }
            !exact.numerator().is_zero()
        } else {
            false
        };
        if baseline.as_ref().is_some_and(|v| v != chance) {
            return Err(ValidationError::new(
                "chance disagrees with admission baseline",
            ));
        }
        let choices = rows
            .iter()
            .filter_map(|row| match get(row, "choices") {
                Value::Array(items) => Some(items.len()),
                _ => None,
            })
            .min();
        let inferred = choices.map_or_else(
            || match name.as_str() {
                Some("arc") => num(4),
                _ if positive => num(2),
                _ => Value::Null,
            },
            num,
        );
        let options = source.get("answer_options").unwrap_or(&inferred);
        if (positive || choices.is_some()) && options == &Value::Null {
            return Err(ValidationError::new(
                "choice benchmark requires answer_options",
            ));
        }
        numeric(options, &num(2), None, true, true)?;
        let key = source.get("stratum_key").cloned().unwrap_or_else(|| {
            ["subject", "task"]
                .into_iter()
                .find(|k| rows.iter().any(|r| r.contains_key(k)))
                .map_or(Value::Null, s)
        });
        string(&key, true)?;
        let mut groups = BTreeMap::new();
        let mut selected = Vec::new();
        for row in rows {
            let label = match &key {
                Value::String(k) => get(row, k),
                _ => const { &Value::Null },
            };
            string(label, true)?;
            let id = at(row, "id");
            groups
                .entry(canonical(label))
                .or_insert_with(|| (label, Vec::new()))
                .1
                .push(id.as_pystr().expect("id"));
            selected.push(id.clone());
        }
        let seed = Value::string(digest(&Value::Array(vec![
            benchmark.clone(),
            version.clone(),
        ])));
        priorities(&seed, &mut selected);
        selected.truncate(count(requested));
        let selected_set: BTreeSet<_> = selected
            .iter()
            .map(|id| id.as_pystr().expect("id"))
            .collect();
        let strata = groups
            .into_values()
            .map(|(label, ids)| {
                Value::object(vec![
                    ("label", label.clone()),
                    ("population", num(ids.len())),
                    (
                        "selected",
                        num(ids.iter().filter(|id| selected_set.contains(**id)).count()),
                    ),
                ])
            })
            .collect();
        let whole_dataset = selected.len() == rows.len();
        benchmarks.push(Value::object(vec![
            ("benchmark", benchmark),
            ("dataset_revision", revision.clone()),
            ("dataset_sha256", Value::string(digest(&population))),
            ("population", num(rows.len())),
            ("stratum_key", key),
            ("strata", Value::Array(strata)),
            ("chance", chance.clone()),
            ("answer_options", options.clone()),
            ("seed", seed),
            ("item_ids", Value::Array(selected)),
            ("sampling", s(SAMPLING)),
            ("whole_dataset", Value::Bool(whole_dataset)),
        ]));
    }
    let mut plan = Value::object(vec![
        ("kind", s("agiw_fast_check_plan")),
        ("schema_version", num(1)),
        ("plan_version", version.clone()),
        ("items_per_benchmark", requested.clone()),
        ("wall_budget_s", wall_budget_s.clone()),
        ("benchmarks", Value::Array(benchmarks)),
    ]);
    plan.set("plan_id", Value::string(digest(&plan)));
    validate_plan(&plan)?;
    Ok(plan)
}

// eci_fast_check.py: def validate_plan(plan)
pub fn validate_plan(plan: &Value) -> EciResult<&Value> {
    fields(
        plan,
        "kind schema_version plan_version items_per_benchmark wall_budget_s benchmarks plan_id",
    )?;
    if at(plan, "kind") != &s("agiw_fast_check_plan") || at(plan, "schema_version") != &num(1) {
        return Err(ValidationError::new("unsupported plan"));
    }
    let version = at(plan, "plan_version");
    string(version, false)?;
    let requested = at(plan, "items_per_benchmark");
    numeric(requested, &num(1), None, false, true)?;
    if at(plan, "wall_budget_s") != &Value::Null {
        decimal(at(plan, "wall_budget_s"), "0", None, true)?;
    }
    sha(at(plan, "plan_id"), false)?;
    if digest(&without(plan, "plan_id")) != text(at(plan, "plan_id")) {
        return Err(ValidationError::new("plan identity mismatch"));
    }
    if !matches!(at(plan, "benchmarks"), Value::Array(v) if !v.is_empty()) {
        return Err(ValidationError::new("no benchmarks"));
    }
    let mut names = BTreeSet::new();
    for b in array(at(plan, "benchmarks")) {
        fields(
            b,
            "benchmark dataset_revision dataset_sha256 population stratum_key strata chance \
             answer_options seed item_ids sampling whole_dataset",
        )?;
        let name = at(b, "benchmark");
        string(name, false)?;
        if !names.insert(name.as_pystr().expect("benchmark")) {
            return Err(ValidationError::new("duplicate benchmark"));
        }
        string(at(b, "dataset_revision"), true)?;
        sha(at(b, "dataset_sha256"), false)?;
        string(at(b, "stratum_key"), true)?;
        let size = at(b, "population");
        numeric(size, &num(1), None, false, true)?;
        let options = at(b, "answer_options");
        numeric(options, &num(2), None, true, true)?;
        let chance = at(b, "chance");
        if chance != &Value::Null {
            let exact = decimal(chance, "0", Some("1"), false)?;
            if !exact.numerator().is_zero() && options == &Value::Null {
                return Err(ValidationError::new(
                    "choice benchmark requires answer_options",
                ));
            }
            if exact.numerator() == exact.denominator() {
                return Err(ValidationError::new("invalid chance baseline"));
            }
        }
        if name
            .as_str()
            .and_then(baseline_chance)
            .as_ref()
            .is_some_and(|v| v != chance)
        {
            return Err(ValidationError::new("invalid chance baseline"));
        }
        let seed = at(b, "seed");
        if seed != &Value::string(digest(&Value::Array(vec![name.clone(), version.clone()]))) {
            return Err(ValidationError::new("seed mismatch"));
        }
        let Value::Array(ids) = at(b, "item_ids") else {
            return Err(ValidationError::new("item_ids must be an array"));
        };
        for id in ids {
            string(id, false)?;
        }
        if ids.len() != count(requested).min(count(size))
            || ids
                .iter()
                .map(|id| id.as_pystr().expect("id"))
                .collect::<BTreeSet<_>>()
                .len()
                != ids.len()
        {
            return Err(ValidationError::new("invalid sample ids"));
        }
        if at(b, "sampling") != &s(SAMPLING)
            || at(b, "whole_dataset") != &Value::Bool(ids.len() == count(size))
        {
            return Err(ValidationError::new("sampling declaration mismatch"));
        }
        let mut sorted = ids.clone();
        priorities(seed, &mut sorted);
        if ids != &sorted {
            return Err(ValidationError::new("sample priorities out of order"));
        }
        if !matches!(at(b, "strata"), Value::Array(v) if !v.is_empty()) {
            return Err(ValidationError::new("missing strata"));
        }
        let strata = array(at(b, "strata"));
        let mut labels = BTreeSet::new();
        let mut population = PyInt::from_i128(0);
        let mut selected = PyInt::from_i128(0);
        for stratum in strata {
            fields(stratum, "label population selected")?;
            string(at(stratum, "label"), true)?;
            numeric(at(stratum, "population"), &num(1), None, false, true)?;
            numeric(
                at(stratum, "selected"),
                &num(0),
                Some(at(stratum, "population")),
                false,
                true,
            )?;
            labels.insert(canonical(at(stratum, "label")));
            population = population.add(&int(at(stratum, "population")));
            selected = selected.add(&int(at(stratum, "selected")));
        }
        if labels.len() != strata.len()
            || population != int(size)
            || selected != PyInt::from_i128(ids.len() as i128)
        {
            return Err(ValidationError::new("stratum counts disagree"));
        }
    }
    Ok(plan)
}

// eci_fast_check.py: def legacy_record(record)
pub fn legacy_record(record: &Value) -> bool {
    assert!(matches!(record, Value::Object(_)), "AttributeError");
    match get(record, "schema_version") {
        Value::Integer(v) => v == "1",
        Value::Float(v) => *v == 1.0,
        Value::Bool(v) => *v,
        _ => false,
    }
}

// eci_fast_check.py: def baseline_outcomes(record)
pub fn baseline_outcomes(record: &Value) -> Value {
    let mut result = Value::Object(Vec::new());
    for b in array(at(record, "benchmarks")) {
        let mut rows = Value::Object(Vec::new());
        for o in array(at(b, "observations")) {
            rows.set(
                at(o, "item_id").as_pystr().expect("item_id"),
                subset(
                    o,
                    "outcome correct parsed finish_reason cut_off answer_value",
                ),
            );
        }
        result.set(at(b, "benchmark").as_pystr().expect("benchmark"), rows);
    }
    result
}

// eci_fast_check.py: def baseline_snapshot(record)
pub fn baseline_snapshot(record: &Value) -> Value {
    Value::object(vec![
        ("record_id", at(record, "record_id").clone()),
        (
            "outcomes_sha256",
            Value::string(digest(&baseline_outcomes(record))),
        ),
        ("record", record.clone()),
    ])
}

// eci_fast_check.py: def verified_baseline(binding, seen=())
pub fn verified_baseline<'a>(binding: &'a Value, seen: &[String]) -> EciResult<&'a Value> {
    if binding == &Value::Null {
        return Ok(binding);
    }
    fields(binding, "record_id outcomes_sha256 record")?;
    sha(at(binding, "record_id"), false)?;
    sha(at(binding, "outcomes_sha256"), false)?;
    let record = at(binding, "record");
    if record == &Value::Null {
        return Ok(record);
    }
    validate_with_seen(record, seen)?;
    if at(record, "record_id") != at(binding, "record_id")
        || digest(&baseline_outcomes(record)) != text(at(binding, "outcomes_sha256"))
    {
        return Err(ValidationError::new(
            "baseline record or per-item outcome hash mismatch",
        ));
    }
    Ok(record)
}

// eci_fast_check.py: def comparisons(record, binding, alpha, _seen=())
pub fn comparisons(
    record: &Value,
    binding: &Value,
    alpha: &Value,
    seen: &[String],
) -> EciResult<Value> {
    significance(alpha)?;
    _comparisons_validated(record, verified_baseline(binding, seen)?, alpha)
}

// eci_fast_check.py: def _comparisons_validated(record, baseline, alpha)
pub fn _comparisons_validated(record: &Value, baseline: &Value, alpha: &Value) -> EciResult<Value> {
    let plan = at(record, "plan");
    if baseline != &Value::Null
        && (at(at(baseline, "plan"), "plan_id") != at(plan, "plan_id")
            || ["hardware", "runtime_settings"]
                .iter()
                .any(|k| canonical(at(baseline, k)) != canonical(at(record, k))))
    {
        return Err(ValidationError::new(
            "baseline plan, hardware or settings mismatch",
        ));
    }
    let known =
        hardware_known(at(record, "hardware")) && settings_known(at(record, "runtime_settings"));
    let pair_outcomes = if legacy_record(record) {
        _outcomes_v1
    } else {
        outcomes
    };
    let mut result = Value::Object(Vec::new());
    for (spec, bench) in array(at(plan, "benchmarks"))
        .iter()
        .zip(array(at(record, "benchmarks")))
    {
        let name = at(bench, "benchmark");
        let ids = at(spec, "item_ids");
        let a = pair_outcomes(bench);
        let comparison = if baseline == &Value::Null || !known {
            let mut test = Value::object(vec![
                ("verdict", s("INCONCLUSIVE")),
                ("alpha", alpha.clone()),
                ("verification", s("UNVERIFIED")),
                (
                    "reason",
                    s(if baseline == &Value::Null {
                        "baseline cannot be resolved and verified"
                    } else {
                        "hardware/runtime identity unknown"
                    }),
                ),
                ("n_expected", num(array(ids).len())),
                (
                    "n_candidate",
                    num(pairs(&a).iter().filter(|(_, v)| v != &Value::Null).count()),
                ),
            ]);
            for key in [
                "n_baseline",
                "n_shared",
                "n_discordant",
                "both_correct",
                "both_wrong",
                "model_only",
                "baseline_only",
                "p_value",
                "p_exact",
            ] {
                test.set(key, Value::Null);
            }
            test
        } else {
            let peer = array(at(baseline, "benchmarks"))
                .iter()
                .find(|b| at(b, "benchmark") == name)
                .unwrap();
            mcnemar(&a, &pair_outcomes(peer), alpha, ids)?
        };
        result.set(name.as_pystr().expect("benchmark"), comparison);
    }
    Ok(result)
}

// eci_fast_check.py: def post_inputs(record)
pub fn post_inputs(record: &Value) -> Value {
    let specs = array(at(at(record, "plan"), "benchmarks"));
    Value::Array(
        specs
            .iter()
            .zip(array(at(record, "benchmarks")))
            .map(|(spec, b)| {
                let mut inputs = subset(b, "planned attempted correct parsed errors truncations");
                for k in ["chance", "answer_options"] {
                    inputs.set(k, at(spec, k).clone());
                }
                for k in ["top_answer_count", "unknown_finish"] {
                    inputs.set(k, at(b, k).clone());
                }
                inputs
            })
            .collect(),
    )
}

const DECISION_FIELDS: &str = "decision local_decision reasons inputs advisory";

// eci_fast_check.py: def validate_record(record, _seen=())
pub fn validate_record(record: &Value) -> EciResult<&Value> {
    validate_with_seen(record, &[])
}

// eci_fast_check.py: def validate_record(record, _seen=())
fn validate_with_seen<'a>(record: &'a Value, seen: &[String]) -> EciResult<&'a Value> {
    fields(
        &without(record, "provenance"),
        "kind schema_version protocol_id record_id created_at model hardware runtime_settings \
         plan pre journal post baseline alpha benchmarks wall_time_s comparison",
    )?;
    if record
        .get("provenance")
        .is_some_and(|v| !matches!(v, Value::Object(_)))
    {
        return Err(ValidationError::new("provenance must be an object"));
    }
    let id = at(record, "record_id");
    if seen.len() >= 32 || matches!(id, Value::String(key) if seen.iter().any(|v| v == key)) {
        return Err(ValidationError::new(
            "cyclic or excessively deep baseline chain",
        ));
    }
    if at(record, "kind") != &s("agiw_fast_check")
        || !matches!(at(record, "schema_version"), Value::Integer(v) if v == "1" || v == "2")
        || at(record, "protocol_id") != &s(PROTOCOL)
    {
        return Err(ValidationError::new("unsupported fast-check record"));
    }
    let legacy = legacy_record(record);
    if legacy && record.contains_key("provenance") {
        return Err(ValidationError::new(
            "schema version 1 records predate provenance",
        ));
    }
    json_value(record)?;
    sha(id, false)?;
    if digest(&without(record, "record_id")) != text(id) {
        return Err(ValidationError::new("record identity mismatch"));
    }
    timestamp(at(record, "created_at"))?;
    let model = at(record, "model");
    let hardware = at(record, "hardware");
    identity(model, hardware, at(record, "runtime_settings"))?;
    let plan = validate_plan(at(record, "plan"))?;
    string(at(record, "journal"), true)?;
    let alpha = at(record, "alpha");
    significance(alpha)?;
    numeric(at(record, "wall_time_s"), &num(0), None, false, false)?;
    let pre = at(record, "pre");
    fields(pre, DECISION_FIELDS)?;
    let inputs = at(pre, "inputs");
    fields(
        inputs,
        "file_size_bytes quantization available_memory_bytes safety_margin",
    )?;
    if canonical(pre) != canonical(&pre_check(inputs, at(pre, "advisory"))?)
        || ["file_size_bytes", "quantization"]
            .iter()
            .any(|k| at(inputs, k) != at(model, k))
    {
        return Err(ValidationError::new(
            "pre decision/model disagrees with inputs",
        ));
    }
    let available = at(inputs, "available_memory_bytes");
    let memory = get(hardware, "memory_bytes");
    if available != &Value::Null
        && memory != &Value::Null
        && int(available).compare(&int(memory)).is_gt()
    {
        return Err(ValidationError::new(
            "available memory exceeds hardware memory",
        ));
    }
    let authorized =
        record_fit_gate(record)? == "already_loaded" || at(pre, "decision") == &s("CHECK");
    let specs = array(at(plan, "benchmarks"));
    let benches = at(record, "benchmarks");
    if !matches!(benches, Value::Array(items) if items.len() == specs.len()) {
        return Err(ValidationError::new("benchmark coverage mismatch"));
    }
    let mut consecutive_errors = 0;
    let mut total = Fraction::from_int(PyInt::from_i128(0));
    for (spec, b) in specs.iter().zip(array(benches)) {
        let Value::Array(observations) = get(b, "observations") else {
            return Err(ValidationError::new(
                "benchmark observations must be an array",
            ));
        };
        let wall = get(b, "wall_time_s");
        numeric(wall, &num(0), None, false, false)?;
        let stop = get(b, "stop_reason");
        let Value::String(reason) = stop else {
            return Err(ValidationError::new("invalid stop reason"));
        };
        if !matches!(
            reason.as_str(),
            Some("complete") | Some("pre") | Some("budget")
        ) && (legacy || reason != "errors")
        {
            return Err(ValidationError::new("invalid stop reason"));
        }
        for o in observations {
            if !legacy && consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                return Err(ValidationError::new(
                    "record continued after three consecutive errors",
                ));
            }
            if legacy && (o.contains_key("parsed_unit") || o.contains_key("attempts")) {
                return Err(ValidationError::new(
                    "schema version 1 observations predate unit and retry evidence",
                ));
            }
            validate_observation(o)?;
            consecutive_errors = if at(o, "outcome") == &s("error") {
                consecutive_errors + 1
            } else {
                0
            };
        }
        let stop = reason;
        if stop == "errors" && consecutive_errors < MAX_CONSECUTIVE_ERRORS {
            return Err(ValidationError::new(
                "error stop requires consecutive error evidence",
            ));
        }
        let ids = array(at(spec, "item_ids"));
        if observations.len() > ids.len()
            || observations
                .iter()
                .zip(ids)
                .any(|(observation, id)| at(observation, "item_id") != id)
        {
            return Err(ValidationError::new(
                "observations must follow frozen sample prefix",
            ));
        }
        if !authorized && (!observations.is_empty() || stop != "pre") {
            return Err(ValidationError::new("pre did not authorize check"));
        }
        let complete = observations.len() == ids.len();
        if legacy {
            if stop == "complete" && !complete {
                return Err(ValidationError::new(
                    "incomplete sample cannot claim completion",
                ));
            }
        } else {
            if (stop == "pre") == authorized {
                return Err(ValidationError::new("pre stop must match the pre decision"));
            }
            if (stop == "complete") != complete {
                return Err(ValidationError::new(
                    "completion stop must match complete sample coverage",
                ));
            }
        }
        if stop == "budget" && at(plan, "wall_budget_s") == &Value::Null {
            return Err(ValidationError::new("budget stop without a budget"));
        }
        let rule = if legacy { _summarize_v1 } else { summarize };
        if canonical(b)
            != canonical(&rule(
                spec,
                at(b, "observations"),
                wall,
                at(b, "stop_reason"),
            )?)
        {
            return Err(ValidationError::new("summary disagrees with observations"));
        }
        total = total.add(&frac(wall));
    }
    if total
        .compare(&frac(at(record, "wall_time_s")).add(&"0.000001".parse().unwrap()))
        .is_gt()
    {
        return Err(ValidationError::new(
            "benchmark time exceeds total wall time",
        ));
    }
    let mut ancestors = seen.to_vec();
    ancestors.push(text(id).to_owned());
    let comparison = comparisons(record, at(record, "baseline"), alpha, &ancestors)?;
    if canonical(at(record, "comparison")) != canonical(&comparison) {
        return Err(ValidationError::new(
            "paired comparison disagrees with verified evidence",
        ));
    }
    let post = at(record, "post");
    fields(post, DECISION_FIELDS)?;
    let inputs = at(post, "inputs");
    fields(
        inputs,
        "evidence min_coverage max_interval_width max_error_rate max_truncation_rate \
         max_unparsed_rate alpha",
    )?;
    if at(inputs, "alpha") != alpha {
        return Err(ValidationError::new("post alpha must match record alpha"));
    }
    let rule = if legacy { _post_check_v1 } else { post_check };
    let evidence = at(inputs, "evidence");
    if canonical(post) != canonical(&rule(evidence, inputs, alpha, at(post, "advisory"))?)
        || canonical(&post_inputs(record)) != canonical(evidence)
    {
        return Err(ValidationError::new(
            "post decision disagrees with evidence",
        ));
    }
    Ok(record)
}

// eci_fast_check.py: def record_fit_gate(record)
pub fn record_fit_gate(record: &Value) -> EciResult<&'static str> {
    fit_gate(
        at(record, "model"),
        at(record, "pre"),
        get(record, "provenance"),
    )
}

// eci_fast_check.py: def pair_verdict(candidate, baseline, alpha="0.05")
pub fn pair_verdict(candidate: &Value, baseline: &Value, alpha: &Value) -> EciResult<Value> {
    validate_record(candidate)?;
    validate_record(baseline)?;
    significance(alpha)?;
    _pair_verdict_validated(candidate, baseline, alpha)
}

// eci_fast_check.py: def screening_baseline_evidence(record)
fn artifact_mismatch(candidate: &Value, baseline: &Value) -> Option<&'static str> {
    let first = at(candidate, "model");
    let second = get(baseline, "model");
    if !at(first, "file_sha256").truthy()
        || baseline != &Value::Null && !at(second, "file_sha256").truthy()
    {
        Some("candidate model artifact identity unknown")
    } else if baseline != &Value::Null
        && at(first, "name") == at(second, "name")
        && at(first, "file_sha256") != at(second, "file_sha256")
    {
        Some("same model name, different model artifact")
    } else {
        None
    }
}

// eci_fast_check.py: def screening_baseline_evidence(record)
fn unverified(tests: &mut Value, reason: &str) {
    let Value::Object(entries) = tests else {
        panic!("AttributeError")
    };
    for (_, test) in entries {
        test.set("verdict", s("INCONCLUSIVE"));
        test.set("verification", s("UNVERIFIED"));
        test.set("reason", s(reason));
        test.set("p_value", Value::Null);
        test.set("p_exact", Value::Null);
    }
}

// eci_fast_check.py: def _pair_verdict_validated(candidate, baseline, alpha)
pub fn _pair_verdict_validated(
    candidate: &Value,
    baseline: &Value,
    alpha: &Value,
) -> EciResult<Value> {
    let mut tests = _comparisons_validated(candidate, baseline, alpha)?;
    if let Some(reason) = artifact_mismatch(candidate, baseline) {
        unverified(&mut tests, reason);
    } else {
        assert!(baseline != &Value::Null, "TypeError");
    }
    let mut directions = BTreeSet::new();
    for (_, test) in pairs(&tests) {
        if at(test, "verification") != &s("VERIFIED")
            || at(test, "reason") == &s("incomplete pairs")
        {
            directions.clear();
            break;
        }
        let verdict = text(at(test, "verdict"));
        if verdict != "INCONCLUSIVE" {
            directions.insert(verdict);
        }
    }
    let verdict = if directions.len() == 1 {
        *directions.first().unwrap()
    } else {
        "INCONCLUSIVE"
    };
    Ok(Value::Array(vec![s(verdict), tests]))
}

// eci_fast_check.py: def screening_evidence(record)
pub fn screening_evidence(record: &Value) -> Value {
    let mut rows = Vec::new();
    for b in array(at(record, "benchmarks")) {
        let mut evidence = subset(
            b,
            "benchmark planned attempted completed correct parsed truncations errors timeouts \
             unknown_finish stop_reason normalized_score normalized_interval95 accuracy interval95",
        );
        let unparsed = int(at(b, "attempted"))
            .sub(&int(at(b, "parsed")))
            .sub(&int(at(b, "errors")));
        let cut_off = array(at(b, "observations"))
            .iter()
            .filter(|o| at(o, "cut_off").truthy())
            .count();
        evidence.set("unparsed", Value::Integer(unparsed.lexeme()));
        evidence.set("retried", get(b, "retried").clone());
        evidence.set("wrong", at(at(b, "outcome_counts"), "wrong").clone());
        evidence.set("cut_off", num(cut_off));
        rows.push(evidence);
    }
    Value::Array(rows)
}

// eci_fast_check.py: def screening_baseline_evidence(record)
pub fn screening_baseline_evidence(record: &Value) -> Value {
    let mut result = at(record, "comparison").clone();
    let baseline = get(at(record, "baseline"), "record");
    if let Some(reason) = artifact_mismatch(record, baseline) {
        unverified(&mut result, reason);
    }
    result
}

// eci_fast_check.py: def screening_mismatches(first, second)
pub fn screening_mismatches(first: &Value, second: &Value) -> EciResult<Value> {
    let mut reasons = Vec::new();
    if !hardware_known(at(first, "hardware")) || !hardware_known(at(second, "hardware")) {
        reasons.push(s("hardware profile unknown"));
    } else if canonical(at(first, "hardware")) != canonical(at(second, "hardware")) {
        reasons.push(s("hardware profile differs"));
    }
    if at(at(first, "plan"), "plan_id") != at(at(second, "plan"), "plan_id") {
        reasons.push(s("frozen plan or dataset artifact differs"));
    }
    if !settings_known(at(first, "runtime_settings"))
        || !settings_known(at(second, "runtime_settings"))
    {
        reasons.push(s("runtime settings unknown"));
    } else if canonical(at(first, "runtime_settings")) != canonical(at(second, "runtime_settings"))
    {
        reasons.push(s("runtime settings differ"));
    }
    if let Some(reason) = artifact_mismatch(first, second) {
        reasons.push(s(reason));
    }
    if at(first, "alpha") != at(second, "alpha") {
        reasons.push(s("alpha differs"));
    }
    let a = at(at(first, "post"), "inputs");
    let b = at(at(second, "post"), "inputs");
    if STANDARD_POST.iter().any(|(k, _)| at(a, k) != at(b, k)) {
        reasons.push(s("admission policy differs"));
    }
    if record_fit_gate(first)? != record_fit_gate(second)? {
        reasons.push(s("fit gate differs: already loaded versus memory estimate"));
    }
    Ok(Value::Array(reasons))
}

// eci_fast_check.py: def rank(records)
fn group_fields(record: &Value) -> Value {
    let inputs = at(at(record, "post"), "inputs");
    Value::object(vec![
        ("hardware", at(record, "hardware").clone()),
        ("plan_id", at(at(record, "plan"), "plan_id").clone()),
        ("runtime_settings", at(record, "runtime_settings").clone()),
        ("alpha", at(record, "alpha").clone()),
        (
            "admission_policy",
            Value::object(
                STANDARD_POST
                    .iter()
                    .map(|&(k, _)| (k, at(inputs, k).clone()))
                    .collect(),
            ),
        ),
    ])
}

// eci_fast_check.py: def rank(records)
fn screening_row(record: &Value) -> Value {
    Value::object(vec![
        ("record_id", at(record, "record_id").clone()),
        ("model", at(at(record, "model"), "name").clone()),
    ])
}

// eci_fast_check.py: def rank(records)
fn screening_reasons(record: &Value) -> Value {
    let mut reasons = array(at(at(record, "pre"), "reasons")).to_vec();
    reasons.extend_from_slice(array(at(at(record, "post"), "reasons")));
    Value::Array(reasons)
}

// eci_fast_check.py: def rank(records)
fn add_baseline(row: &mut Value, record: &Value) {
    row.set(
        "baseline_id",
        get(at(record, "baseline"), "record_id").clone(),
    );
    row.set("baseline_comparison", screening_baseline_evidence(record));
    row.set("created_at", at(record, "created_at").clone());
}

// eci_fast_check.py: def rank(records)
fn ranked_row(record: &Value, eligible: &[&Value]) -> EciResult<Value> {
    let mut ties = Vec::new();
    let mut dominated = false;
    let mut comparisons = Vec::new();
    for &other in eligible {
        if at(record, "record_id") == at(other, "record_id")
            || screening_mismatches(record, other)?.truthy()
        {
            continue;
        }
        let pair = _pair_verdict_validated(record, other, at(record, "alpha"))?;
        let verdict = &array(&pair)[0];
        if verdict == &s("INCONCLUSIVE") {
            ties.push(at(other, "record_id").clone());
        }
        dominated |= verdict == &s("WORSE");
        comparisons.push(Value::object(vec![
            ("record_id", at(other, "record_id").clone()),
            ("model", at(at(other, "model"), "name").clone()),
            ("verdict", verdict.clone()),
            ("benchmarks", array(&pair)[1].clone()),
        ]));
    }
    let benches = array(at(record, "benchmarks"));
    let mean = |endpoint: Option<usize>| -> EciResult<Value> {
        Ok(Value::Float(
            crate::python_sum::try_fsum(benches.iter().map(|b| {
                number(match endpoint {
                    Some(i) => &array(at(b, "normalized_interval95"))[i],
                    None => at(b, "normalized_score"),
                })
            }))? / benches.len() as f64,
        ))
    };
    let model = at(record, "model");
    let verdict = if !ties.is_empty() || comparisons.is_empty() {
        "INCONCLUSIVE"
    } else if dominated {
        "WORSE"
    } else {
        "BETTER"
    };
    let mut row = screening_row(record);
    row.set("artifact_sha256", at(model, "file_sha256").clone());
    add_baseline(&mut row, record);
    row.set("reasons", screening_reasons(record));
    row.set("quantization", at(model, "quantization").clone());
    row.set("label", s("fast check"));
    row.set("normalized_score", mean(None)?);
    row.set(
        "interval",
        Value::Array(vec![mean(Some(0))?, mean(Some(1))?]),
    );
    row.set(
        "interval_basis",
        s("mean of component Wilson 95% endpoints; not a joint 95% interval"),
    );
    row.set("benchmarks", screening_evidence(record));
    row.set("tie_with", Value::Array(ties));
    row.set("verdict", s(verdict));
    row.set("finalist", Value::Bool(!dominated));
    row.set("full_run", s("NOT_RUN"));
    row.set("comparisons", Value::Array(comparisons));
    Ok(row)
}

// eci_fast_check.py: def rank(records)
pub fn rank(records: &Value) -> EciResult<Value> {
    if matches!(records, Value::String(_) | Value::Object(_)) {
        return if records.truthy() {
            Err(ValidationError::new("missing or unexpected fields"))
        } else {
            Ok(Value::Array(Vec::new()))
        };
    }
    let records = array(records);
    let mut groups = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for record in records {
        validate_record(record)?;
        if !seen.insert(text(at(record, "record_id"))) {
            return Err(ValidationError::new("duplicate fast-check record"));
        }
        let group = group_fields(record);
        let key = Value::Array(pairs(&group).iter().map(|(_, v)| v.clone()).collect());
        groups
            .entry(canonical(&key))
            .or_insert_with(|| (group, Vec::new()))
            .1
            .push(record);
    }
    let mut result = Vec::new();
    for (mut group, members) in groups.into_values() {
        let mut pending = Vec::new();
        let mut eligible = Vec::new();
        let mut mismatched = Vec::new();
        let mut latest = None;
        for record in members {
            for other in records {
                if at(record, "record_id") == at(other, "record_id") {
                    continue;
                }
                let reasons = screening_mismatches(record, other)?;
                if reasons.truthy() {
                    mismatched.push(Value::object(vec![
                        ("record_id", at(record, "record_id").clone()),
                        ("other_record_id", at(other, "record_id").clone()),
                        ("reasons", reasons),
                    ]));
                }
            }
            let stamp = at(record, "created_at");
            let instant = timestamp(stamp)?;
            if latest.is_none_or(|(time, _)| instant > time) {
                latest = Some((instant, stamp));
            }
            let known = hardware_known(at(record, "hardware"))
                && settings_known(at(record, "runtime_settings"))
                && at(at(record, "model"), "file_sha256") != &Value::Null
                && array(at(record, "benchmarks")).iter().all(|b| {
                    at(b, "normalized_score") != &Value::Null
                        && at(b, "attempted") == at(b, "planned")
                });
            let loaded = record_fit_gate(record)? == "already_loaded";
            let pre = at(at(record, "pre"), "decision");
            let post = at(at(record, "post"), "decision");
            if loaded || pre != &s("CHECK") || post != &s("ADMIT") || !known {
                let mut row = screening_row(record);
                row.set("label", s("fast check"));
                row.set("pre", pre.clone());
                row.set("post", post.clone());
                let reason = if loaded {
                    "Screening only: the operator stated the model was already loaded and serving; \
                     available memory was not measured, so this record is not ranked."
                } else {
                    "Not eligible: fit, admissibility, hardware, model artifact, settings, complete \
                     coverage or normalized score is unknown or refused."
                };
                row.set("reason", s(reason));
                if loaded {
                    row.set("fit_gate", s("already_loaded"));
                }
                row.set("reasons", screening_reasons(record));
                add_baseline(&mut row, record);
                row.set("benchmarks", screening_evidence(record));
                pending.push(row);
            } else {
                eligible.push(record);
            }
        }
        let mut rows = eligible
            .iter()
            .map(|record| ranked_row(record, &eligible))
            .collect::<EciResult<Vec<_>>>()?;
        rows.sort_by(|a, b| {
            number(at(b, "normalized_score"))
                .unwrap()
                .total_cmp(&number(at(a, "normalized_score")).unwrap())
                .then_with(|| text(at(a, "record_id")).cmp(text(at(b, "record_id"))))
        });
        let finalists = rows
            .iter()
            .filter(|row| at(row, "finalist").truthy())
            .map(|row| at(row, "record_id").clone())
            .collect();
        let (_, as_of) = latest.unwrap();
        group.set("not_comparable", Value::Array(mismatched));
        group.set("as_of", as_of.clone());
        group.set(
            "title",
            s(format!("Screening results as of {}", text(as_of))),
        );
        group.set("label", s("fast check"));
        group.set("rows", Value::Array(rows));
        group.set("pending", Value::Array(pending));
        group.set("finalist_record_ids", Value::Array(finalists));
        group.set(
            "note",
            s("Provisional screening only. INCONCLUSIVE does not establish equivalence. Full ECI NOT_RUN."),
        );
        result.push(group);
    }
    Ok(Value::Array(result))
}

// eci_fast_check.py: def main(argv=None) catching ValueError from Fraction's integer conversions
fn oversized_decimal(value: &Value) -> bool {
    matches!(value, Value::String(digits) if digits.split('.').any(|part| part.len() > json::INT_MAX_STR_DIGITS))
}

// eci_fast_check.py: def main(argv=None) catching ValueError from nested record thresholds
fn oversized_thresholds(mut record: &Value) -> bool {
    for _ in 0..32 {
        let plan = get(record, "plan");
        let inputs = get(get(record, "post"), "inputs");
        if oversized_decimal(get(plan, "wall_budget_s"))
            || oversized_decimal(get(record, "alpha"))
            || oversized_decimal(get(get(get(record, "pre"), "inputs"), "safety_margin"))
            || STANDARD_POST
                .iter()
                .any(|(key, _)| oversized_decimal(get(inputs, key)))
        {
            return true;
        }
        for rows in [get(plan, "benchmarks"), get(inputs, "evidence")] {
            if matches!(rows, Value::Array(items) if items.iter().any(|row| oversized_decimal(get(row, "chance"))))
            {
                return true;
            }
        }
        let Some(next) = get(record, "baseline").get("record") else {
            break;
        };
        record = next;
    }
    false
}

// eci_fast_check.py: def main(argv=None)
pub fn main(argv: &[String], columns: Option<&str>) -> (u8, String, String) {
    use crate::argparse::{self, ArgumentParser, Help, Kind, Parsed, Type};
    use std::io::Write;
    let mut parser = ArgumentParser::new(
        "eci_fast_check.py",
        Some("Offline fast-check plan creation and record validation; no inference."),
    );
    parser.add_subparsers("command", true);
    let plan = parser.add_parser("plan", None);
    plan.add_argument(&["datasets"], Kind::Store).help =
        Help::Text("JSON benchmark descriptors with local items".into());
    let count = plan.add_argument(&["--count"], Kind::Store);
    count.type_func = Type::Int;
    count.default = Some(argparse::Value::Int(PyInt::from_i128(200)));
    plan.add_argument(&["--version"], Kind::Store).default =
        Some(argparse::Value::Str(PLAN_VERSION.into()));
    plan.add_argument(&["--wall-budget-s"], Kind::Store).help =
        Help::Text("exact positive decimal seconds".into());
    plan.add_argument(&["--output"], Kind::Store).required = true;
    parser
        .add_parser("validate", None)
        .add_argument(&["record"], Kind::Store);
    let args = match parser.parse_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout, stderr),
        Parsed::Namespace(args) => args,
    };
    let argument = |key: &str| args[key].as_str().unwrap();
    let failure = || {
        (
            2,
            String::new(),
            "Fast-check operation failed; check the local input contract.\n".to_owned(),
        )
    };
    let planning = argument("command") == "plan";
    let input = argument(if planning { "datasets" } else { "record" });
    let Ok(data) = std::fs::read_to_string(crate::posix_path::pure(input)) else {
        return failure();
    };
    let value = match load_text(&data, 3) {
        Ok(value) => value,
        Err(error) if error.code() == "RECURSIONERROR" => {
            return (1, String::new(), format!("RecursionError: {error}\n"));
        }
        Err(_) => return failure(),
    };
    if planning {
        let requested = Value::Integer(args["count"].as_int().lexeme());
        let budget = args["wall_budget_s"].as_str().map_or(Value::Null, s);
        if oversized_decimal(&budget)
            || matches!(&value, Value::Object(datasets) if datasets.iter().any(|(_, source)| oversized_decimal(get(source, "chance"))))
        {
            return failure();
        }
        let Ok(plan) = make_plan(&value, &requested, &s(argument("version")), &budget) else {
            return failure();
        };
        let Ok(mut output) = std::fs::File::create_new(crate::posix_path::pure(argument("output")))
        else {
            return failure();
        };
        let options = json::Dumps {
            indent: Some(2),
            separators: json::INDENTED,
            sort_keys: false,
        };
        if writeln!(output, "{}", json::dumps(&plan, options)).is_err() {
            return failure();
        }
        (0, String::new(), String::new())
    } else if !oversized_thresholds(&value) && validate_record(&value).is_ok() {
        (
            0,
            "Valid fast check; full ECI NOT_RUN.\n".into(),
            String::new(),
        )
    } else {
        failure()
    }
}
