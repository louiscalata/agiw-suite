use crate::json::{self, Parsed, PyStr, Value};
use crate::python_str::{decimal_value, is_word, isspace};

// CPython 3.13, Modules/_sre/sre_lib.h: SRE(match) with SRE_OP_LITERAL_IGNORE and Lib/re/_casefix.py: _EXTRA_CASES
fn literal_ignore(pattern: char, c: char) -> bool {
    c.to_ascii_lowercase() == pattern && c.is_ascii()
        || matches!(
            (pattern, c),
            ('i', '\u{130}' | '\u{131}') | ('s', '\u{17f}') | ('k', '\u{212a}')
        )
}

// CPython 3.13, Modules/_sre/sre_lib.h: SRE(match) with SRE_OP_IN_IGNORE over [A-Za-z0-9/+_=-]
fn assignment_value_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '/' | '+' | '_' | '=' | '-' | '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}'
        )
}

fn run_length(chars: &[char], at: usize, accept: fn(char) -> bool) -> usize {
    chars[at.min(chars.len())..]
        .iter()
        .take_while(|c| accept(**c))
        .count()
}

fn starts_with(chars: &[char], at: usize, word: &str) -> bool {
    let wanted: Vec<char> = word.chars().collect();
    chars.get(at..at + wanted.len()) == Some(&wanted[..])
}

fn starts_with_ignore(chars: &[char], at: usize, word: &str) -> Option<usize> {
    let mut cursor = at;
    for w in word.chars() {
        if !literal_ignore(w, *chars.get(cursor)?) {
            return None;
        }
        cursor += 1;
    }
    Some(cursor)
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn github_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn upper_digit(c: char) -> bool {
    c.is_ascii_digit() || c.is_ascii_uppercase()
}

fn bearer_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '~' | '+' | '/' | '_' | '=' | '-')
}

fn pem_label_char(c: char) -> bool {
    c.is_ascii_uppercase() || c == ' '
}

// agiw-suite, agiw/free_pool_lane.py: _SECRET = re.compile(...) matched at one position
fn secret_at(chars: &[char], at: usize) -> bool {
    if starts_with(chars, at, "sk-")
        && (run_length(chars, at + 3, token_char) >= 20 || starts_with(chars, at, "sk-proj-"))
    {
        return true;
    }
    for prefix in ["ghp_", "gho_", "ghs_", "github_pat_"] {
        if starts_with(chars, at, prefix) && run_length(chars, at + prefix.len(), github_char) >= 1
        {
            return true;
        }
    }
    for prefix in ["AKIA", "ASIA"] {
        if starts_with(chars, at, prefix) && run_length(chars, at + 4, upper_digit) >= 16 {
            return true;
        }
    }
    if starts_with(chars, at, "xox")
        && matches!(chars.get(at + 3), Some('a' | 'b' | 'p' | 'r'))
        && chars.get(at + 4) == Some(&'-')
    {
        return true;
    }
    if starts_with(chars, at, "xapp-") {
        return true;
    }
    if starts_with(chars, at, "-----BEGIN ") {
        let label = at + 11;
        let run = run_length(chars, label, pem_label_char);
        let label_text: String = chars[label..label + run].iter().collect();
        if label_text.ends_with("PRIVATE KEY") && starts_with(chars, label + run, "-----") {
            return true;
        }
    }
    if let Some(after) = starts_with_bearer(chars, at) {
        let blanks = run_length(chars, after, |c| c == ' ' || c == '\t');
        if blanks >= 1 && run_length(chars, after + blanks, bearer_char) >= 20 {
            return true;
        }
    }
    starts_with(chars, at, "AIza") && run_length(chars, at + 4, token_char) >= 35
}

// agiw-suite, agiw/free_pool_lane.py: (?i:Bearer)
fn starts_with_bearer(chars: &[char], at: usize) -> Option<usize> {
    let mut cursor = at;
    for w in "bearer".chars() {
        let c = *chars.get(cursor)?;
        if !(c.is_ascii() && c.to_ascii_lowercase() == w) {
            return None;
        }
        cursor += 1;
    }
    Some(cursor)
}

const ASSIGNMENT_KEYWORDS: [&str; 8] = [
    "api",
    "secret",
    "token",
    "password",
    "passwd",
    "auth",
    "credential",
    "private",
];

// agiw-suite, agiw/free_pool_lane.py: _ASSIGNMENT keyword alternation
fn assignment_keyword(chars: &[char], at: usize) -> Option<usize> {
    for keyword in ASSIGNMENT_KEYWORDS {
        let Some(mut cursor) = starts_with_ignore(chars, at, keyword) else {
            continue;
        };
        if keyword == "api" || keyword == "private" {
            if matches!(chars.get(cursor), Some('_' | '-'))
                && starts_with_ignore(chars, cursor + 1, "key").is_some()
            {
                cursor += 1;
            }
            cursor = starts_with_ignore(chars, cursor, "key")?;
        }
        return Some(cursor);
    }
    None
}

// agiw-suite, agiw/free_pool_lane.py: _ASSIGNMENT after the keyword, returning the group span
fn assignment_tail(chars: &[char], at: usize) -> Option<(usize, usize)> {
    let mut cursor = at;
    if matches!(chars.get(cursor), Some('\'' | '"')) {
        cursor += 1;
    }
    cursor += run_length(chars, cursor, isspace);
    if !matches!(chars.get(cursor), Some(':' | '=')) {
        return None;
    }
    cursor += 1;
    cursor += run_length(chars, cursor, isspace);
    if matches!(chars.get(cursor), Some('\'' | '"')) {
        cursor += 1;
    }
    let run = run_length(chars, cursor, assignment_value_char);
    (run >= 16).then_some((cursor, cursor + run))
}

// agiw-suite, agiw/free_pool_lane.py: _ASSIGNMENT = re.compile(...) matched at one position
fn assignment_at(chars: &[char], at: usize) -> Option<(usize, usize)> {
    let boundary = chars.get(at).is_some_and(|c| is_word(*c)) != (at > 0 && is_word(chars[at - 1]));
    if boundary {
        if let Some(span) =
            assignment_keyword(chars, at).and_then(|end| assignment_tail(chars, end))
        {
            return Some(span);
        }
    }
    if chars.get(at) == Some(&'_') {
        return assignment_keyword(chars, at + 1).and_then(|end| assignment_tail(chars, end));
    }
    None
}

// agiw-suite, agiw/free_pool_lane.py: def _contains_secret(text)
pub fn contains_secret(text: &(impl json::text::Text + ?Sized)) -> bool {
    let chars: Vec<char> = json::text::codepoints(text)
        .map(|c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if (0..chars.len()).any(|at| secret_at(&chars, at)) {
        return true;
    }
    let mut at = 0;
    while at <= chars.len() {
        match assignment_at(&chars, at) {
            Some((start, end)) => {
                if chars[start..end].iter().any(|c| !matches!(c, 'x' | 'X')) {
                    return true;
                }
                at = end;
            }
            None => at += 1,
        }
    }
    false
}

fn digits(chars: &[char], at: usize, count: usize) -> bool {
    (at..at + count).all(|i| chars.get(i).is_some_and(|c| decimal_value(*c).is_some()))
}

fn decimal_run(chars: &[char], at: usize) -> usize {
    chars[at.min(chars.len())..]
        .iter()
        .take_while(|c| decimal_value(**c).is_some())
        .count()
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

// agiw-suite, agiw/free_pool_lane.py: _LOG_LINE stamp and level alternation
fn log_stamp(chars: &[char], at: usize) -> bool {
    if digits(chars, at, 4)
        && chars.get(at + 4) == Some(&'-')
        && digits(chars, at + 5, 2)
        && chars.get(at + 7) == Some(&'-')
        && digits(chars, at + 8, 2)
        && matches!(chars.get(at + 10), Some('T' | 't' | ' '))
        && digits(chars, at + 11, 2)
        && chars.get(at + 13) == Some(&':')
        && digits(chars, at + 14, 2)
    {
        return true;
    }
    for month in MONTHS {
        let Some(cursor) = starts_with_ignore(chars, at, month) else {
            continue;
        };
        let spaces = run_length(chars, cursor, |c| c == ' ');
        let day = decimal_run(chars, cursor + spaces);
        let after_day = cursor + spaces + day;
        let spaces_after = run_length(chars, after_day, |c| c == ' ');
        let clock = after_day + spaces_after;
        if spaces >= 1
            && (1..=2).contains(&day)
            && spaces_after >= 1
            && digits(chars, clock, 2)
            && chars.get(clock + 2) == Some(&':')
            && digits(chars, clock + 3, 2)
            && chars.get(clock + 5) == Some(&':')
            && digits(chars, clock + 6, 2)
        {
            return true;
        }
    }
    for level in ["info", "warning", "warn", "error", "debug"] {
        if let Some(end) = starts_with_ignore(chars, at, level) {
            if !chars.get(end).is_some_and(|c| is_word(*c)) {
                return true;
            }
        }
    }
    false
}

// agiw-suite, agiw/free_pool_lane.py: _LOG_LINE after the optional syslog priority
fn log_body(chars: &[char], at: usize) -> bool {
    let cursor = if chars.get(at) == Some(&'[') {
        at + 1
    } else {
        at
    };
    log_stamp(chars, cursor)
}

// agiw-suite, agiw/free_pool_lane.py: _LOG_LINE = re.compile(...).match(line)
pub fn log_line_match(line: &(impl json::text::Text + ?Sized)) -> bool {
    let chars: Vec<char> = json::text::codepoints(line)
        .map(|c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    let start = run_length(&chars, 0, isspace);
    if chars.get(start) == Some(&'<') {
        let priority = decimal_run(&chars, start + 1);
        if (1..=3).contains(&priority) && chars.get(start + 1 + priority) == Some(&'>') {
            let after = start + 2 + priority;
            let sequence = decimal_run(&chars, after);
            if sequence >= 1
                && chars.get(after + sequence) == Some(&' ')
                && log_body(&chars, after + sequence + 1)
            {
                return true;
            }
            if log_body(&chars, after) {
                return true;
            }
        }
    }
    log_body(&chars, start)
}

const LOG_KEYS: [&str; 5] = ["level", "severity", "ts", "timestamp", "time"];

// agiw/free_pool_lane.py: def _is_log_line(line), agiw/free_pool_call.py: def _is_log_line(line)
pub fn is_log_line(line: impl Into<PyStr>) -> bool {
    let line = line.into();
    if log_line_match(&line) {
        return true;
    }
    if !line.strip().starts_with("{") {
        return false;
    }
    match json::loads_unicode(&line, json::LOADS) {
        Parsed::Value(row @ Value::Object(_)) => LOG_KEYS.iter().any(|key| row.contains_key(key)),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRefusal {
    SecretValue,
    RawLog,
}

// agiw-suite, agiw/free_pool_lane.py: def _check_text(text)
pub fn check_text(text: impl Into<PyStr>) -> Option<TextRefusal> {
    let text = text.into();
    if contains_secret(&text) {
        return Some(TextRefusal::SecretValue);
    }
    let traceback = text.contains("Traceback (most recent call last):");
    let mut log_lines = 0;
    let mut frames = 0;
    let body: PyStr = text.codepoints().skip_while(|&c| c == 0xfeff).collect();
    for line in body.splitlines() {
        frames += usize::from(line.starts_with("  File \""));
        log_lines += usize::from(is_log_line(line));
        if log_lines >= 5 || (traceback && frames >= 3) {
            return Some(TextRefusal::RawLog);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets() {
        for text in [
            "key sk-abcdefghijklmnopqrstuvwxyz",
            "sk-proj-",
            "ghp_x",
            "AKIAABCDEFGHIJKLMNOP",
            "xoxb-",
            "-----BEGIN RSA PRIVATE KEY-----",
            "bEaReR \tabcdefghijklmnopqrstuvwxyz",
            // Split so the source holds no key-shaped string; the value is made up.
            concat!("AIza", "abcdefghijklmnopqrstuvwxyz012345678"),
            "api_key = 'abcdefghijklmnop1'",
            "MY_TOKEN: abcdefghijklmnopq",
            "\u{17f}ecret=abcdefghijklmnopq",
        ] {
            assert!(contains_secret(text), "{text:?}");
        }
        for text in [
            "token=xxxxxxxxxxxxxxxxxxxx",
            "mytoken=abcdefghijklmnopq",
            "sk-short",
            "-----BEGIN PUBLIC KEY-----",
            "",
        ] {
            assert!(!contains_secret(text), "{text:?}");
        }
    }

    #[test]
    fn log_lines() {
        for line in [
            "2024-01-01T10:00 x",
            "<13>1 2024-01-01 10:00",
            "[Jan  3 10:00:00",
            " WARNING x",
            "{\"level\": 1}",
        ] {
            assert!(is_log_line(line), "{line:?}");
        }
        for line in ["WARNINGS", "Jan 123 10:00:00", "{\"x\": 1}", "hello"] {
            assert!(!is_log_line(line), "{line:?}");
        }
    }

    #[test]
    fn check_text_counts() {
        assert_eq!(check_text("INFO a\n".repeat(5)), Some(TextRefusal::RawLog));
        assert_eq!(check_text("INFO a\n".repeat(4)), None);
        let frames =
            "Traceback (most recent call last):\n".to_string() + &"  File \"x\"\n".repeat(3);
        assert_eq!(check_text(&frames), Some(TextRefusal::RawLog));
    }
}
