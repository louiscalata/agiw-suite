use super::*;
use std::collections::{BTreeSet, VecDeque};
use std::io::Read;

pub fn decode_cell(value: &Value) -> Result<Value> {
    decode_field("", value)
}

fn decode_field(name: &str, value: &Value) -> Result<Value> {
    let Value::String(raw) = value else {
        return Ok(value.clone());
    };
    Ok(match raw.as_str().map(str::to_ascii_lowercase).as_deref() {
        Some("" | "null" | "none") => Value::Null,
        _ if csv_identifier(name) => value.clone(),
        Some("true") => Value::Bool(true),
        Some("false") => Value::Bool(false),
        _ => match json::decode_with_message(raw, json::LOADS, false) {
            Ok(parsed) => parsed,
            Err(("RECURSIONERROR", message)) => return Err(Error::new("RecursionError", message)),
            Err(_) => value.clone(),
        },
    })
}

// eci_tuning.py: def load(path)
pub(crate) fn parse_json(data: &str, unique: bool) -> Result<Value> {
    let grammar = if unique {
        json::LOADS_UNIQUE
    } else {
        json::LOADS
    };
    match json::decode(data, grammar) {
        Ok(value) => Ok(value),
        Err("OBJECT_PAIRS_HOOK") => Err(Error::validation("duplicate JSON key")),
        Err(code) => {
            let class = match code {
                "JSONDECODEERROR" => "JSONDecodeError",
                "VALUEERROR" => "ValueError",
                "RECURSIONERROR" => "RecursionError",
                _ => panic!("unexpected JSON refusal {code}"),
            };
            Err(Error::new(
                class,
                json::loads_with_message(data).unwrap_err(),
            ))
        }
    }
}

// eci_tuning.py: def load(path)
pub(crate) fn read_text(path: &Path, newline: bool) -> Result<String> {
    let bytes = std::fs::read(path).map_err(|e| Error::io(e, path))?;
    let text = python_str::utf8_decode(&bytes).map_err(|e| Error::new("UnicodeDecodeError", e))?;
    Ok(if newline && text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    })
}

// eci_tuning.py: def load(path)
fn csv_chars(path: &Path) -> Result<impl Iterator<Item = Result<char>> + '_> {
    let mut file = std::fs::File::open(path).map_err(|e| Error::io(e, path))?;
    let mut bytes = Vec::new();
    let mut chars = VecDeque::new();
    let mut ready = 0;
    let mut eof = false;
    Ok(std::iter::from_fn(move || {
        while ready == 0 && !eof {
            let mut chunk = [0; 8192];
            let n = match file.read(&mut chunk) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Some(Err(Error::io(e, path))),
                Ok(n) => n,
            };
            bytes.extend_from_slice(&chunk[..n]);
            let end = match std::str::from_utf8(&bytes) {
                Err(e) if n != 0 && e.error_len().is_none() => e.valid_up_to(),
                _ => bytes.len(),
            };
            let text = match python_str::utf8_decode(&bytes[..end]) {
                Ok(text) => text,
                Err(e) => return Some(Err(Error::new("UnicodeDecodeError", e))),
            };
            bytes.drain(..end);
            if n == 0 {
                eof = true;
                ready = chars.len();
                break;
            }
            for c in text.chars() {
                if c == '\n' || chars.back() == Some(&'\r') {
                    ready = chars.len() + 1;
                }
                chars.push_back(c);
            }
        }
        let c = chars.pop_front()?;
        ready -= 1;
        Some(Ok(c))
    }))
}

// eci_tuning.py: def load(path)
fn csv_row(
    input: &mut std::iter::Peekable<impl Iterator<Item = Result<char>>>,
) -> Result<Vec<String>> {
    let mut row = Vec::new();
    let mut field = String::new();
    let mut size = 0;
    let mut quoted = false;
    let mut start = true;
    while let Some(c) = input.next().transpose()? {
        if quoted {
            if c == '"' && input.next_if_eq(&Ok('"')).is_none() {
                quoted = false;
                continue;
            }
        } else {
            match c {
                '"' if start => {
                    quoted = true;
                    start = false;
                    continue;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    start = true;
                    size = 0;
                    continue;
                }
                '\n' | '\r' => {
                    if c == '\r' {
                        input.next_if_eq(&Ok('\n'));
                    }
                    break;
                }
                _ => {}
            }
        }
        if size == 131072 {
            return Err(Error::new(
                "Error",
                "field larger than field limit (131072)",
            ));
        }
        field.push(c);
        size += 1;
        start = false;
    }
    if !start || !row.is_empty() {
        row.push(field);
    }
    Ok(row)
}

fn csv_identifier(name: &str) -> bool {
    IDENTITY.contains(&name)
        || COMPARISON_IDS.contains(&name)
        || matches!(
            name,
            "run_id"
                | "model"
                | "model_id"
                | "protocol"
                | "protocol_id"
                | "host"
                | "benchmark"
                | "item_id"
                | "inference_id"
                | "split"
                | "scorer_id"
                | "prompt_template_id"
        )
}

// eci_tuning.py: def load(path)
fn csv(path: &Path) -> Result<Value> {
    let mut input = csv_chars(path)?.peekable();
    let names = csv_row(&mut input)?;
    if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return Err(Error::validation("duplicate CSV column"));
    }
    let mut records = Vec::new();
    while input.peek().is_some() {
        let mut fields = csv_row(&mut input)?.into_iter();
        if fields.len() == 0 {
            continue;
        }
        let mut entries = Vec::with_capacity(names.len());
        for name in &names {
            let value = fields.next().map_or(Ok(Value::Null), |field| {
                decode_field(name, &Value::string(field))
            })?;
            entries.push((name.into(), value));
        }
        if fields.len() > 0 {
            entries.push((
                "null".into(),
                Value::Array(fields.map(Value::string).collect()),
            ));
        }
        records.push(Value::Object(entries));
    }
    Ok(Value::Array(records))
}

// eci_tuning.py: def load(path)
pub fn load(path: &Path) -> Result<Value> {
    let path = crate::bundle_nisi::pure_path(path);
    let suffix = path.extension().and_then(|x| x.to_str());
    if suffix == Some("csv") {
        return csv(&path);
    }
    let data = read_text(&path, true)?;
    match suffix {
        Some("jsonl") => python_str::splitlines(&data)
            .into_iter()
            .filter(|line| !python_str::strip(line).is_empty())
            .map(|line| parse_json(line, true))
            .collect::<Result<_>>()
            .map(Value::Array),
        _ => parse_json(&data, true),
    }
}
