use super::*;
use std::collections::BTreeSet;

// eci_tuning.py: def decode_cell(value)
pub fn decode_cell(value: &Value) -> Value {
    let Value::String(raw) = value else {
        return value.clone();
    };
    match raw.to_ascii_lowercase().as_str() {
        "" | "null" | "none" => Value::Null,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => json::decode_text(raw, json::LOADS).unwrap_or_else(|_| value.clone()),
    }
}

// eci_tuning.py: def load(path)
pub(super) fn parse_json(data: &str, unique: bool) -> Result<Value> {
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
pub(super) fn read_text(path: &Path, newline: bool) -> Result<String> {
    let bytes = std::fs::read(path).map_err(|e| Error::io(e, path))?;
    let text = python_str::utf8_decode(&bytes).map_err(|e| Error::new("UnicodeDecodeError", e))?;
    Ok(if newline && text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    })
}

// eci_tuning.py: def load(path)
fn csv_row(input: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<Vec<String>> {
    let mut row = Vec::new();
    let mut field = String::new();
    let mut size = 0;
    let mut quoted = false;
    let mut start = true;
    while let Some(c) = input.next() {
        if quoted {
            if c == '"' && input.next_if_eq(&'"').is_none() {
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
                        input.next_if_eq(&'\n');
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
        json::text::push(&mut field, c.into());
        size += 1;
        start = false;
    }
    if !start || !row.is_empty() {
        row.push(field);
    }
    Ok(row)
}

// eci_tuning.py: def load(path)
fn csv(data: &str) -> Result<Value> {
    let mut input = data.chars().peekable();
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
            let value = fields
                .next()
                .map_or(Value::Null, |field| decode_cell(&Value::String(field)));
            entries.push((name.clone(), value));
        }
        if fields.len() > 0 {
            entries.push((
                "null".into(),
                Value::Array(fields.map(Value::String).collect()),
            ));
        }
        records.push(Value::Object(entries));
    }
    Ok(Value::Array(records))
}

// eci_tuning.py: def load(path)
pub fn load(path: &Path) -> Result<Value> {
    let path = PathBuf::from(posix_path::pure(path.to_str().unwrap()));
    let suffix = path.extension().and_then(|x| x.to_str());
    let data = read_text(&path, suffix != Some("csv"))?;
    match suffix {
        Some("csv") => csv(&data),
        Some("jsonl") => python_str::splitlines(&data)
            .into_iter()
            .filter(|line| !python_str::strip(line).is_empty())
            .map(|line| parse_json(line, true))
            .collect::<Result<_>>()
            .map(Value::Array),
        _ => parse_json(&data, true),
    }
}
