use crate::json::Value;
use crate::mem_guard_common::{clean_text, encode};

pub const JOURNAL_MAX: usize = 1 << 20;
const APPLESCRIPT: [&str; 3] = [
    "on run argv",
    "display notification (item 2 of argv) with title (item 1 of argv)",
    "end run",
];

// mem_guard_events.py: def write(self, event)
pub fn journal_line(event: &Value, now: f64) -> Result<String, &'static str> {
    let Value::Object(fields) = event else {
        return Err("TYPEERROR");
    };
    let at = format!("{now:.3}").parse().expect("rounded clock");
    let mut record = Value::object(vec![("at", Value::Float(at))]);
    for (key, value) in fields {
        record.set(key, value.clone());
    }
    let mut line = encode(&record, false)?;
    line.push('\n');
    Ok(line)
}

// mem_guard_events.py: def write(self, event)
pub fn should_rotate(size: Option<usize>, max_bytes: usize) -> bool {
    size.is_some_and(|n| n >= max_bytes)
}

// mem_guard_events.py: def _arg(text, limit)
pub fn arg(text: &Value, limit: usize) -> String {
    let clean = clean_text(Some(text), limit);
    match clean.trim_start_matches(['-', ' ']) {
        "" => "(no text)".into(),
        s => s.to_string(),
    }
}

// mem_guard_events.py: def __call__(self, title, body)
pub fn osascript_args(title: &Value, body: &Value) -> Vec<String> {
    let mut args = vec!["/usr/bin/osascript".into()];
    for line in APPLESCRIPT {
        args.extend(["-e".into(), line.into()]);
    }
    args.extend([arg(title, 80), arg(body, 400)]);
    args
}
