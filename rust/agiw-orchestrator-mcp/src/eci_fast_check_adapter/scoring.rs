use super::{AdapterError, AdapterResult};
use crate::eci_fast_check::{self as fast, values::*};
use crate::json::{text::codepoints, Value};
use crate::mem_guard_common::py_str;
use crate::py_int::PyInt;
use crate::python_casefold::casefold;
use crate::python_str::{isspace, lstrip, splitlines, strip};
use crate::url_split::urlsplit;

pub const DEFAULT_MAX_TOKENS: i128 = 16384;
pub const MIN_MAX_TOKENS: i128 = 8192;
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const PROTECTED_PORTS: &[u16] = &[8081, 1234, 1235, 8080, 11434, 18082, 8768, 8769];
pub const SCORER_ID: &str = "fast-check-screening-final-v3";
pub const PARSE_VERSION: &str = "fast-check-parse-v3";
pub const PROMPT_ID: &str = "fast-check-question-choices-v2";
pub const TEMPLATE_VERSION: &str = "fast-check-template-v2";
pub const SYSTEM_MESSAGE: &str = "Reason as needed, then give the final answer in the requested format. Do not put an explanation in the final answer.";
const CHOICE: &str = "{question}\n\n{choices}\n\nEnd with a single final-answer line in this format:\nAnswer: <choice label>";
const GSM8K: &str =
    "{question}\n\nEnd with a single final-answer line in this format:\n#### <number>";
const SHORT: &str =
    "{question}\n\nEnd with a single final-answer line in this format:\nAnswer: <short answer>";
const DEMONSTRATION: &str = "Question: {question}\nAnswer:\n{answer}";
const FEW_SHOT: &str =
    "Worked demonstrations (training examples):\n\n{demonstrations}\n\nTest question:\n{question}";

// eci_fast_check_adapter.py: def validate_base_url(url)
pub fn validate_base_url(url: &str) -> AdapterResult<(&'static str, u16, &'static str)> {
    let invalid = |_| AdapterError::validation("invalid base URL");
    let parsed = urlsplit(url).map_err(invalid)?;
    let port = parsed.port().map_err(invalid)?;
    if port.is_some()
        && parsed
            .netloc
            .rsplit_once(':')
            .is_some_and(|(_, digits)| digits.len() > crate::json::INT_MAX_STR_DIGITS)
    {
        return Err(AdapterError::validation("invalid base URL"));
    }
    let port = port.unwrap_or(0);
    if parsed.scheme != "http"
        || port == 0
        || parsed.netloc != format!("127.0.0.1:{port}")
        || !matches!(parsed.path.as_str(), "" | "/" | "/v1" | "/v1/")
        || url.contains(['?', '#'])
        || url.chars().any(|c| isspace(c) || c < ' ')
    {
        return Err(AdapterError::validation(
            "base URL must be http://127.0.0.1:PORT with optional /v1",
        ));
    }
    if PROTECTED_PORTS.contains(&port) {
        return Err(AdapterError::validation("protected server port"));
    }
    Ok((
        "127.0.0.1",
        port,
        if parsed.path.starts_with("/v1") {
            "/v1"
        } else {
            ""
        },
    ))
}

// eci_fast_check_adapter.py: def safe_text(value)
fn contains_address(value: &str) -> bool {
    let mut dots = 0;
    let mut digit = false;
    for b in value.bytes() {
        if b.is_ascii_digit() {
            if dots == 3 {
                return true;
            }
            digit = true;
        } else {
            dots = if digit && b == b'.' { dots + 1 } else { 0 };
            digit = false;
        }
    }
    false
}

// eci_fast_check_adapter.py: def safe_text(value)
pub fn safe_text(value: &Value) -> Value {
    let Value::String(raw) = value else {
        return Value::Null;
    };
    let value = strip(raw);
    if value.is_empty()
        || codepoints(raw).count() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_ .()+,:-".contains(&b))
        || value.contains("::")
        || contains_address(value)
        || value
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|run| run.len() >= 12)
    {
        return Value::Null;
    }
    let normalized = value.trim_end_matches('.').to_ascii_lowercase();
    let local = casefold(
        agiw_posix_sys::gethostname()
            .expect("gethostname")
            .trim_end_matches('.'),
    );
    if normalized == local
        || Some(normalized.as_str()) == local.split('.').next()
        || [".local", ".lan", ".home"]
            .iter()
            .any(|suffix| normalized.ends_with(suffix))
        || ["serial", "uuid", "hostname", "deviceid"]
            .iter()
            .any(|word| normalized.contains(word))
        || normalized.match_indices("device").any(|(i, _)| {
            normalized[i + 6..]
                .get(1..)
                .is_some_and(|rest| rest.starts_with("id"))
        })
    {
        return Value::Null;
    }
    s(value)
}

// eci_fast_check_adapter.py: def positive_int(value)
pub fn positive_int(value: &Value) -> Value {
    match value {
        Value::Integer(digits) if !digits.starts_with('-') && digits != "0" => value.clone(),
        _ => Value::Null,
    }
}

// eci_fast_check_adapter.py: def reported_memory(hardware, key, low)
pub fn reported_memory(hardware: &Value, key: &str, low: i128) -> AdapterResult<Value> {
    let value = get(hardware, key);
    if value != &Value::Null
        && (!matches!(value, Value::Integer(_))
            || int(value).compare(&PyInt::from_i128(low)).is_lt())
    {
        return Err(AdapterError::response("invalid server-reported memory"));
    }
    Ok(value.clone())
}

// eci_fast_check_adapter.py: def source_hardware(source)
pub fn source_hardware(source: &Value) -> AdapterResult<Value> {
    match source.get("hardware") {
        None => Ok(Value::Object(vec![])),
        Some(hardware @ Value::Object(_)) => Ok(hardware.clone()),
        _ => Err(AdapterError::response("invalid hardware metadata")),
    }
}

// eci_fast_check_adapter.py: def agreed_memory(sources, key, low)
pub fn agreed_memory(sources: &[Value], key: &str, low: i128) -> AdapterResult<Value> {
    let mut reading = Value::Null;
    let mut conflict = false;
    for source in sources {
        let value = reported_memory(source, key, low)?;
        if value != Value::Null {
            conflict |= reading != Value::Null && reading != value;
            reading = value;
        }
    }
    if conflict {
        Err(AdapterError::response("conflicting server-reported memory"))
    } else {
        Ok(reading)
    }
}

// eci_fast_check_adapter.py: def first_reported(sources, key)
pub fn first_reported<'a>(sources: &'a [Value], key: &str) -> &'a Value {
    sources
        .iter()
        .map(|source| get(source, key))
        .find(|v| **v != Value::Null)
        .unwrap_or(&Value::Null)
}

// eci_fast_check_adapter.py: def reports_available_memory(*documents)
pub fn reports_available_memory(documents: &[&Value]) -> bool {
    let mut pending = documents.to_vec();
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(entries) => {
                if get(value, "available_memory_bytes") != &Value::Null {
                    return true;
                }
                pending.extend(entries.iter().map(|(_, value)| value));
            }
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    false
}

// eci_fast_check_adapter.py: def quantization_name(value)
pub fn quantization_name(value: &Value) -> Value {
    let Value::String(value) = safe_text(value) else {
        return Value::Null;
    };
    let upper = value.to_ascii_uppercase();
    if let Some((name, description)) = upper.split_once(" - ") {
        if matches!(name.as_bytes(), [b'Q', b'0'..=b'9', b'_', b'K'])
            && matches!(description, "SMALL" | "MEDIUM" | "LARGE")
        {
            return Value::String(format!("{name}_{}", &description[..1]));
        }
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            if let Some(bits) = description
                .strip_suffix(" BPW")
                .or_else(|| description.strip_suffix(" BPW TERNARY"))
            {
                if bits.split_once('.').map_or_else(
                    || digits(bits),
                    |(whole, frac)| digits(whole) && digits(frac),
                ) {
                    return s(name);
                }
            }
        }
    }
    Value::String(upper.replace('-', "_"))
}

// eci_fast_check_adapter.py: def model_name(value)
pub fn model_name(value: &Value) -> AdapterResult<&str> {
    fast::string(value, false)?;
    let name = text(value);
    if name.len() > 256
        || name.starts_with(['/', '.', '\\'])
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:-".contains(&b))
        || name.contains("://")
        || contains_address(name)
    {
        return Err(AdapterError::validation(
            "model id must be a public model identifier, not a path or address",
        ));
    }
    Ok(name)
}

// eci_fast_check_adapter.py: def choices_for(row)
pub fn choices_for(row: &Value) -> AdapterResult<Vec<(char, &str)>> {
    let values = match get(row, "choices") {
        Value::Null => return Ok(vec![]),
        Value::Array(values) if (2..=26).contains(&values.len()) => values,
        _ => {
            return Err(AdapterError::validation(
                "choices must contain 2 to 26 options",
            ))
        }
    };
    let mut result = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let (label, choice) = match value {
            Value::String(_) => (char::from(b'A' + index as u8), value),
            Value::Object(pairs)
                if pairs.len() == 2
                    && value.contains_key("label")
                    && value.contains_key("text") =>
            {
                let label = match at(value, "label") {
                    Value::String(v) if matches!(v.as_bytes(), [b'A'..=b'Z' | b'0'..=b'9']) => {
                        char::from(v.as_bytes()[0])
                    }
                    _ => {
                        return Err(AdapterError::validation(
                            "choice label must be one uppercase letter or digit",
                        ))
                    }
                };
                (label, at(value, "text"))
            }
            _ => {
                return Err(AdapterError::validation(
                    "choice must be text or a label/text object",
                ))
            }
        };
        fast::string(choice, false)?;
        result.push((label, text(choice)));
    }
    if result
        .iter()
        .enumerate()
        .any(|(i, (label, _))| result[..i].iter().any(|(previous, _)| label == previous))
    {
        return Err(AdapterError::validation("duplicate choice label"));
    }
    Ok(result)
}

// eci_fast_check_adapter.py: def unwrap_formatting(text)
pub fn unwrap_formatting(mut value: &str) -> &str {
    value = strip(value);
    while let Some(wrapper) = ["**", "__", "`", "\"", "'", "*", "_"]
        .iter()
        .find(|&&w| value.len() > w.len() * 2 && value.starts_with(w) && value.ends_with(w))
    {
        value = strip(&value[wrapper.len()..value.len() - wrapper.len()]);
    }
    value
}

// eci_fast_check_adapter.py: def final_marker(line)
fn ascii_ignore_case(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            'ı' | 'İ' => 'i',
            'ſ' => 's',
            'K' => 'k',
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

// eci_fast_check_adapter.py: def final_marker(line)
fn answer_suffix(line: &str, allow_final: bool) -> Option<&str> {
    let (label, suffix) = line.split_once(':')?;
    if codepoints(label).count() > 12 {
        return None;
    }
    match ascii_ignore_case(label).as_str() {
        "answer" => Some(suffix),
        "final answer" if allow_final => Some(suffix),
        _ => None,
    }
}

// eci_fast_check_adapter.py: def final_marker(line)
pub fn final_marker(line: &str) -> Option<&str> {
    let line = strip(line);
    let emphasized = |v: &str| v.starts_with("**") || v.starts_with("__");
    let answer = emphasized(line)
        .then(|| answer_suffix(&line[2..], true))
        .flatten()
        .filter(|tail| emphasized(tail))
        .map(|tail| &tail[2..])
        .or_else(|| {
            let line = unwrap_formatting(line);
            line.strip_prefix("####")
                .or_else(|| answer_suffix(line, true))
        })?;
    let answer = lstrip(answer);
    (!answer.is_empty() && !answer.contains('\n')).then(|| unwrap_formatting(answer))
}

// eci_fast_check_adapter.py: def numeric_final(text)
fn boxed(value: &str) -> Option<&str> {
    value
        .strip_prefix(r"\boxed{")?
        .strip_suffix('}')
        .filter(|v| !v.is_empty() && !v.contains(['{', '}']))
}

const MATH_DELIMITERS: &[(&str, &str)] =
    &[("$$", "$$"), ("$", "$"), (r"\(", r"\)"), (r"\[", r"\]")];

// eci_fast_check_adapter.py: def numeric_final(text)
pub fn numeric_final(value: &str) -> Option<(&str, &'static str)> {
    let lines = splitlines(strip(value));
    let line = lines.last()?;
    if let Some(marked) = final_marker(line) {
        return Some((marked, "numeric_marked_final"));
    }
    let last = unwrap_formatting(line);
    let inner = last.strip_suffix('.').unwrap_or(last);
    let inner = MATH_DELIMITERS
        .iter()
        .find_map(|(left, _)| inner.strip_prefix(left))
        .unwrap_or(inner);
    let inner = MATH_DELIMITERS
        .iter()
        .find_map(|(_, right)| inner.strip_suffix(right))
        .unwrap_or(inner);
    if boxed(strip(inner)).is_some() {
        return Some((last, "numeric_boxed_final"));
    }
    (lines.len() == 1).then_some((last, "numeric_complete"))
}

const CURRENCIES: [char; 4] = ['$', '£', '€', '¥'];

// eci_fast_check_adapter.py: def number_parts(text)
fn unit_allowed(value: &str) -> bool {
    const WORDS: &[&str] = &[
        "dollar",
        "dollars",
        "cent",
        "cents",
        "euro",
        "euros",
        "pound",
        "pounds",
        "yen",
        "usd",
        "eur",
        "gbp",
        "percent",
        "hour",
        "hours",
        "minute",
        "minutes",
        "second",
        "seconds",
        "day",
        "days",
        "week",
        "weeks",
        "month",
        "months",
        "year",
        "years",
        "mile",
        "miles",
        "kilometer",
        "kilometers",
        "meter",
        "meters",
        "metre",
        "metres",
        "centimeter",
        "centimeters",
        "centimetre",
        "centimetres",
        "feet",
        "foot",
        "inches",
        "inch",
        "kilogram",
        "kilograms",
        "gram",
        "grams",
        "ounce",
        "ounces",
        "liter",
        "liters",
        "litre",
        "litres",
        "gallon",
        "gallons",
        "kg",
        "km",
        "cm",
        "mm",
        "mg",
        "ml",
        "people",
        "person",
        "persons",
        "item",
        "items",
        "apple",
        "apples",
        "book",
        "books",
        "ticket",
        "tickets",
        "cookie",
        "cookies",
        "marble",
        "marbles",
        "coin",
        "coins",
    ];
    matches!(value, "m" | "g" | "l" | "L") || WORDS.contains(&ascii_ignore_case(value).as_str())
}

// eci_fast_check_adapter.py: def number_parts(text)
fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

// eci_fast_check_adapter.py: def number_parts(text)
fn number_syntax(value: &str) -> bool {
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let mantissa = if let Some((mantissa, exp)) = unsigned.split_once(['e', 'E']) {
        if !digits(exp.strip_prefix(['+', '-']).unwrap_or(exp)) {
            return false;
        }
        mantissa
    } else {
        unsigned
    };
    let whole = if let Some((whole, fraction)) = mantissa.split_once('.') {
        if !digits(fraction) {
            return false;
        }
        if whole.is_empty() {
            return true;
        }
        whole
    } else {
        mantissa
    };
    if let Some((left, rest)) = whole.split_once(',') {
        digits(left)
            && left.len() <= 3
            && rest
                .split(',')
                .all(|group| group.len() == 3 && digits(group))
    } else {
        digits(whole)
    }
}

// eci_fast_check_adapter.py: def number_parts(text)
fn fixed_decimal(value: &str) -> Option<String> {
    if value.len() > 128 {
        return None;
    }
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (mantissa, exp) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let coefficient = format!("{whole}{fraction}");
    let significant = coefficient.trim_start_matches('0');
    let adjusted = exp
        .parse::<i32>()
        .ok()?
        .checked_add(significant.len().max(1) as i32 - 1 - fraction.len() as i32)?;
    if !(-100..=100).contains(&adjusted) {
        return None;
    }
    if significant.is_empty() {
        return Some("0".into());
    }
    let significant = significant.trim_end_matches('0');
    let point = adjusted + 1;
    let mut result = if value.starts_with('-') {
        String::from("-")
    } else {
        String::new()
    };
    if point <= 0 {
        result.push_str("0.");
        result.push_str(&"0".repeat((-point) as usize));
        result.push_str(significant);
    } else if (point as usize) < significant.len() {
        let (left, right) = significant.split_at(point as usize);
        result.push_str(left);
        result.push('.');
        result.push_str(right);
    } else {
        result.push_str(significant);
        result.push_str(&"0".repeat(point as usize - significant.len()));
    }
    (result.len() <= 128).then_some(result)
}

// eci_fast_check_adapter.py: def number_parts(text)
fn trim_stop(value: &str) -> &str {
    let value = strip(value);
    value
        .strip_suffix('.')
        .unwrap_or(value)
        .trim_end_matches(isspace)
}

// eci_fast_check_adapter.py: def number_parts(text)
pub fn number_parts(value: &str) -> (Value, Value) {
    let Some((token, _)) = numeric_final(value) else {
        return (Value::Null, Value::Null);
    };
    let mut token = trim_stop(token);
    for &(left, right) in MATH_DELIMITERS {
        if token.starts_with(left)
            && token.ends_with(right)
            && token.len() > left.len() + right.len()
        {
            token = strip(&token[left.len()..token.len() - right.len()]);
            break;
        }
    }
    if let Some(inner) = boxed(token) {
        token = trim_stop(inner);
    }
    if token.starts_with(r"\$") {
        token = &token[1..];
    }
    let mut unit = Value::Null;
    let mut sign = "";
    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    if let Some(rest) = unsigned.strip_prefix(CURRENCIES) {
        unit = s(&unsigned[..unsigned.len() - rest.len()]);
        sign = &token[..token.len() - unsigned.len()];
        token = lstrip(rest);
        if sign.is_empty() && token.starts_with(['+', '-']) {
            sign = &token[..1];
            token = &token[1..];
        }
    }
    if let Some(rest) = token.strip_suffix(['%', '$', '£', '€', '¥']) {
        unit = s(&token[rest.len()..]);
        token = rest.trim_end_matches(isspace);
    } else if let Some((number, word)) = token.rsplit_once(isspace) {
        if !unit_allowed(word) {
            return (Value::Null, Value::Null);
        }
        unit = Value::String(casefold(word));
        token = number.trim_end_matches(isspace);
    }
    if !number_syntax(token) {
        return (Value::Null, Value::Null);
    }
    if !sign.is_empty() && token.starts_with(['+', '-']) {
        return (Value::Null, unit);
    }
    let normalized = fixed_decimal(&format!("{sign}{}", token.replace(',', "")));
    (normalized.map_or(Value::Null, Value::String), unit)
}

// eci_fast_check_adapter.py: def number_answer(text)
pub fn number_answer(value: &str) -> Value {
    number_parts(value).0
}

// eci_fast_check_adapter.py: def reference(row, benchmark)
pub fn reference(row: &Value, benchmark: &str) -> AdapterResult<String> {
    fast::string(get(row, "question"), false)?;
    let answer = get(row, "answer");
    fast::string(answer, false)?;
    let mut answer = text(answer).to_owned();
    let options = choices_for(row)?;
    if !options.is_empty() {
        if !options.iter().any(|(label, _)| answer == label.to_string()) {
            return Err(AdapterError::validation(
                "reference answer must be a choice label",
            ));
        }
    } else if benchmark == "gsm8k" {
        let Value::String(normalized) = number_answer(&answer) else {
            return Err(AdapterError::validation(
                "GSM8K reference requires a numeric final answer",
            ));
        };
        answer = normalized;
    }
    if codepoints(&answer).count() > 128
        || answer != strip(&answer)
        || codepoints(&answer).any(|c| c < 32)
    {
        return Err(AdapterError::validation(
            "reference must be a short canonical answer",
        ));
    }
    Ok(answer)
}

// eci_fast_check_adapter.py: def demonstrations_for(datasets)
pub fn demonstrations_for(datasets: &Value) -> AdapterResult<Value> {
    let mut result = Value::Object(vec![]);
    for (benchmark, source) in pairs(datasets) {
        let demos = fast::demonstrations_for(&s(benchmark), source)?;
        let mut rendered = Vec::new();
        for demo in array(&demos) {
            let raw = text(at(demo, "answer"));
            let Value::String(answer) = number_answer(raw) else {
                return Err(AdapterError::validation(
                    "GSM8K demonstration requires a numeric final answer",
                ));
            };
            let mut lines = splitlines(strip(raw));
            lines.pop();
            let reasoning = lines.join("\n");
            let rationale = demo.get("rationale").map_or("", text);
            let mut parts: Vec<_> = [rationale, &reasoning]
                .into_iter()
                .filter(|v| !v.is_empty())
                .collect();
            let result = format!("#### {answer}");
            parts.push(&result);
            rendered.push(Value::object(vec![
                ("question", at(demo, "question").clone()),
                ("answer", Value::String(parts.join("\n"))),
            ]));
        }
        if !rendered.is_empty() {
            result.set(benchmark, Value::Array(rendered));
        }
    }
    Ok(result)
}

// eci_fast_check_adapter.py: def template_manifest(demonstrations)
pub fn template_manifest(demonstrations: &Value) -> Value {
    let template = Value::object(vec![
        ("system_message", s(SYSTEM_MESSAGE)),
        ("choice", s(CHOICE)),
        ("gsm8k", s(GSM8K)),
        ("short", s(SHORT)),
        ("demonstration", s(DEMONSTRATION)),
        ("few_shot", s(FEW_SHOT)),
    ]);
    Value::object(vec![
        ("template", template),
        ("demonstrations", demonstrations.clone()),
    ])
}

// eci_fast_check_adapter.py: def prompt_for(row, benchmark, demonstrations=())
fn render(mut template: &str, fields: &[(&str, &str)]) -> String {
    let mut result = String::new();
    for &(name, value) in fields {
        let (left, right) = template.split_once(name).expect("template placeholder");
        result.push_str(left);
        result.push_str(value);
        template = right;
    }
    result.push_str(template);
    result
}

// eci_fast_check_adapter.py: def prompt_for(row, benchmark, demonstrations=())
pub fn prompt_for(row: &Value, benchmark: &str, demonstrations: &Value) -> AdapterResult<String> {
    let options = choices_for(row)?;
    let question = row
        .get("question")
        .ok_or_else(|| AdapterError::new("KeyError", "'question'"))?;
    let question = py_str(Some(question));
    if !options.is_empty() {
        let choices = options
            .into_iter()
            .map(|(label, value)| format!("{label}. {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(render(
            CHOICE,
            &[("{question}", &question), ("{choices}", &choices)],
        ));
    }
    if benchmark != "gsm8k" {
        return Ok(SHORT.replace("{question}", &question));
    }
    let question = GSM8K.replace("{question}", &question);
    if !demonstrations.truthy() {
        return Ok(question);
    }
    let block = array(demonstrations)
        .iter()
        .map(|demo| {
            render(
                DEMONSTRATION,
                &[
                    ("{question}", &py_str(Some(at(demo, "question")))),
                    ("{answer}", &py_str(Some(at(demo, "answer")))),
                ],
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(render(
        FEW_SHOT,
        &[("{demonstrations}", &block), ("{question}", &question)],
    ))
}

#[derive(Clone, Copy)]
enum Rule {
    Label,
    LabelText,
    Text,
}

// eci_fast_check_adapter.py: def resolve(candidate)
fn choice_label(candidate: &str) -> Option<(char, &str)> {
    let mut chars = candidate.chars();
    let label = chars.next()?;
    if !label.is_ascii_alphanumeric() && !matches!(label, 'İ' | 'ı' | 'ſ' | 'K') {
        return None;
    }
    Some((label.to_uppercase().next().unwrap(), chars.as_str()))
}

// eci_fast_check_adapter.py: def resolve(candidate)
fn resolve(candidate: &str, options: &[(char, &str)]) -> Option<(char, Rule)> {
    let candidate = unwrap_formatting(candidate);
    let plain = candidate.strip_suffix('.').unwrap_or(candidate);
    let label = plain
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(plain);
    if let Some((label, "")) = choice_label(label) {
        if options.iter().any(|(key, _)| *key == label) {
            return Some((label, Rule::Label));
        }
    }
    if let Some((label, tail)) = choice_label(candidate) {
        if let Some(tail) = tail
            .strip_prefix(['.', ')'])
            .filter(|v| v.starts_with(isspace))
        {
            let value = unwrap_formatting(tail);
            let folded = casefold(value);
            let plain = folded.strip_suffix('.').unwrap_or(&folded);
            return options
                .iter()
                .any(|(key, value)| {
                    let value = casefold(value);
                    *key == label && (value == folded || value == plain)
                })
                .then_some((label, Rule::LabelText));
        }
    }
    for value in [candidate, plain] {
        let folded = casefold(value);
        let mut matches = options.iter().filter(|(_, v)| casefold(v) == folded);
        if let Some(&(label, _)) = matches.next() {
            return matches.next().is_none().then_some((label, Rule::Text));
        }
    }
    None
}

// eci_fast_check_adapter.py: def parse_answer(content, row, benchmark)
fn parse_choice(content: &str, options: &[(char, &str)]) -> Option<(char, &'static str)> {
    let lines = splitlines(content);
    let last = strip(lines.last()?);
    let mut explicit = None;
    for line in lines {
        if let Some(marked) = final_marker(line) {
            let (label, rule) = resolve(marked, options)?;
            if explicit.is_some_and(|(previous, _)| previous != label) {
                return None;
            }
            explicit = Some((label, rule));
        }
    }
    if let Some((label, rule)) = explicit {
        final_marker(last)?;
        return Some((
            label,
            match rule {
                Rule::Label => "mc_explicit_label",
                Rule::LabelText => "mc_explicit_label_choice_text",
                Rule::Text => "mc_explicit_choice_text",
            },
        ));
    }
    let (label, rule) = resolve(last, options)?;
    Some((
        label,
        match rule {
            Rule::Label => "mc_last_standalone_label",
            Rule::LabelText => "mc_last_label_choice_text",
            Rule::Text => "mc_exact_choice_text",
        },
    ))
}

// eci_fast_check_adapter.py: def parse_answer(content, row, benchmark)
pub fn parse_answer(content: &str, row: &Value, benchmark: &str) -> AdapterResult<(Value, Value)> {
    let options = choices_for(row)?;
    let content = strip(content);
    let missing = (Value::Null, Value::Null);
    if !options.is_empty() {
        return Ok(parse_choice(content, &options)
            .map_or(missing, |(label, rule)| (s(&label.to_string()), s(rule))));
    }
    if benchmark == "gsm8k" {
        let (value, unit) = number_parts(content);
        let reference_unit = match get(row, "answer") {
            Value::String(answer) => number_parts(answer).1,
            _ => Value::Null,
        };
        let cents =
            |v: &Value| matches!(v, Value::String(v) if matches!(v.as_str(),"cent"|"cents"));
        if value == Value::Null
            || unit != reference_unit && (cents(&unit) || cents(&reference_unit))
        {
            return Ok(missing);
        }
        return Ok((value, s(numeric_final(content).expect("parsed number").1)));
    }
    let marked = splitlines(content)
        .last()
        .and_then(|line| answer_suffix(line, false))
        .filter(|v| !v.is_empty());
    let value = marked.map_or(content, strip);
    if value.is_empty() || codepoints(value).count() > 128 || codepoints(value).any(|c| c < 32) {
        return Ok(missing);
    }
    Ok((
        s(value),
        s(if marked.is_some() {
            "short_explicit"
        } else {
            "short_exact"
        }),
    ))
}

// eci_fast_check_adapter.py: def extract_answer(content, row, benchmark)
pub fn extract_answer(content: &str, row: &Value, benchmark: &str) -> AdapterResult<Value> {
    Ok(parse_answer(content, row, benchmark)?.0)
}

// eci_fast_check_adapter.py: def prompt_size_estimate(messages)
pub fn prompt_size_estimate(messages: &Value) -> usize {
    16 + array(messages)
        .iter()
        .map(|message| text(at(message, "content")).len() + 8)
        .sum::<usize>()
}
