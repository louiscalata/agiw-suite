use super::{Failure, Value};
use crate::client_models::fromisoformat;
use crate::json::INT_MAX_STR_DIGITS;
use crate::python_str::repr;
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

const RECURSION_LIMIT: usize = 1000;
const COLLECTOR_VALUE_FRAMES: usize = 7;

enum Item {
    Text(String),
    Scalar(&'static str),
    Array,
    Inline(usize),
    Implicit(usize),
    Dotted(usize, usize),
    Table(usize),
    Rows(usize),
}

enum Rule {
    Table,
    Rows,
    Pair(Item),
    Inline(Item),
}

struct Parser<'a> {
    text: &'a str,
    rest: &'a str,
    tables: Vec<HashMap<String, Item>>,
    frames: usize,
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub(crate) fn project_field(text: &str, field: &str) -> Result<Value, Failure> {
    project_field_at(text, field, 0)
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub(super) fn project_field_at(text: &str, field: &str, callers: usize) -> Result<Value, Failure> {
    let mut parser = Parser {
        text,
        rest: text,
        tables: vec![HashMap::new()],
        frames: COLLECTOR_VALUE_FRAMES + callers,
    };
    parser.document()?;
    let ty = match parser.tables[0].get("project") {
        None => return Ok(Value::Null),
        Some(Item::Table(id) | Item::Dotted(id, _) | Item::Implicit(id) | Item::Inline(id)) => {
            return Ok(match parser.tables[*id].get(field) {
                Some(Item::Text(value)) => Value::string(value.as_str()),
                _ => Value::Null,
            });
        }
        Some(Item::Array | Item::Rows(_)) => "list",
        Some(Item::Scalar(ty)) => ty,
        Some(Item::Text(_)) => "str",
    };
    Err((
        "AttributeError",
        format!("'{ty}' object has no attribute 'get'"),
    ))
}

// CPython 3.13, Lib/tomllib/_parser.py: def create_dict_rule(src, pos, out)
fn namespace(header: &[String], key: &[String]) -> String {
    let parts = header.iter().chain(key).map(repr).collect::<Vec<_>>();
    let comma = if parts.len() == 1 { "," } else { "" };
    format!("({}{comma})", parts.join(", "))
}

// CPython 3.13, Lib/tomllib/_parser.py: def parse_key_part(src, pos)
fn bare(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

impl Parser<'_> {
    // CPython 3.13, Lib/tomllib/_parser.py: def parse_value(src, pos, parse_float)
    fn check_depth(&self, extra: usize) -> Result<(), Failure> {
        if self.frames + extra > RECURSION_LIMIT {
            return Err(("RecursionError", "maximum recursion depth exceeded".into()));
        }
        Ok(())
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_value(src, pos, parse_float)
    fn with_frames<T>(
        &mut self,
        extra: usize,
        parse: impl FnOnce(&mut Self) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        self.check_depth(extra)?;
        self.frames += extra;
        let result = parse(self);
        self.frames -= extra;
        result
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def suffixed_err(src, pos, msg)
    fn error(&self, message: &str) -> Failure {
        if let Err(err) = self.check_depth(2) {
            return err;
        }
        let location = if self.rest.is_empty() {
            "end of document".to_string()
        } else {
            let prefix = &self.text[..self.text.len() - self.rest.len()];
            let line = prefix.matches('\n').count() + 1;
            let column = prefix.chars().rev().take_while(|&c| c != '\n').count() + 1;
            format!("line {line}, column {column}")
        };
        ("TOMLDecodeError", format!("{message} (at {location})"))
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def skip_chars(src, pos, chars)
    fn take(&mut self, token: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def skip_chars(src, pos, chars)
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def skip_comment(src, pos)
    fn comment(&mut self) -> Result<(), Failure> {
        if self.take("#") {
            self.rest = self
                .rest
                .trim_start_matches(|c: char| !c.is_ascii_control() || c == '\t');
            if let Some(c) = self.rest.chars().next().filter(|&c| c != '\n') {
                return Err(
                    self.error(&format!("Found invalid character {}", repr(&c.to_string())))
                );
            }
        }
        Ok(())
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def skip_comments_and_array_ws(src, pos)
    fn array_space(&mut self) -> Result<(), Failure> {
        self.check_depth(1)?;
        loop {
            self.rest = self.rest.trim_start_matches([' ', '\t', '\n']);
            if !self.rest.starts_with('#') {
                return Ok(());
            }
            self.with_frames(2, Self::comment)?;
        }
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def loads(s, *, parse_float=float)
    fn document(&mut self) -> Result<(), Failure> {
        let mut header = Vec::new();
        let mut table = 0;
        loop {
            self.space();
            match self.rest.chars().next() {
                None => return Ok(()),
                Some('\n' | '#') => (),
                Some('[') => {
                    self.take("[");
                    let rows = self.take("[");
                    header = self.key()?;
                    table =
                        self.define(0, &[], &header, if rows { Rule::Rows } else { Rule::Table })?;
                    if rows && !self.take("]]") {
                        return Err(self.error("Expected ']]' at the end of an array declaration"));
                    }
                    if !rows && !self.take("]") {
                        return Err(self.error("Expected ']' at the end of a table declaration"));
                    }
                }
                Some(c) if bare(c) || matches!(c, '"' | '\'') => {
                    let key = self.assignment()?;
                    let value = self.value()?;
                    self.define(table, &header, &key, Rule::Pair(value))?;
                }
                _ => return Err(self.error("Invalid statement")),
            }
            self.space();
            self.comment()?;
            if !self.rest.is_empty() && !self.take("\n") {
                return Err(self.error("Expected newline or end of document after a statement"));
            }
        }
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_key(src, pos)
    fn key(&mut self) -> Result<Vec<String>, Failure> {
        let mut key = Vec::new();
        loop {
            self.space();
            key.push(self.with_frames(1, Self::key_part)?);
            if key.len() > RECURSION_LIMIT {
                return Err((
                    "RecursionError",
                    format!("TOML key has more than the allowed {RECURSION_LIMIT} parts"),
                ));
            }
            self.space();
            if !self.take(".") {
                return Ok(key);
            }
        }
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_key_part(src, pos)
    fn key_part(&mut self) -> Result<String, Failure> {
        if self.rest.starts_with(['"', '\'']) {
            return self.with_frames(2, |p| p.string(false));
        }
        self.check_depth(1)?;
        let rest = self.rest.trim_start_matches(bare);
        if rest.len() == self.rest.len() {
            return Err(self.error("Invalid initial character for a key part"));
        }
        let part = &self.rest[..self.rest.len() - rest.len()];
        self.rest = rest;
        Ok(part.to_string())
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_key_value_pair(src, pos, parse_float)
    fn assignment(&mut self) -> Result<Vec<String>, Failure> {
        let key = self.key()?;
        if !self.take("=") {
            return Err(self.error("Expected '=' after a key in a key/value pair"));
        }
        self.space();
        Ok(key)
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def get_or_create_nest(self, key, *, access_lists=True)
    fn new_table(&mut self) -> usize {
        let id = self.tables.len();
        self.tables.push(HashMap::new());
        id
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def key_value_rule(src, pos, out, header, parse_float)
    fn define(
        &mut self,
        base: usize,
        header: &[String],
        key: &[String],
        rule: Rule,
    ) -> Result<usize, Failure> {
        let Some((name, parents)) = key.split_last() else {
            return Err(self.error("Invalid initial character for a key part"));
        };
        let mut table = base;
        let duplicate = || format!("Cannot declare {} twice", namespace(header, key));
        let frozen = |path: &[String]| {
            format!(
                "Cannot mutate immutable namespace {}",
                namespace(header, path)
            )
        };
        for (i, part) in parents.iter().enumerate() {
            let parent = self.tables[table].get(part);
            let child = match parent {
                Some(Item::Array | Item::Inline(_)) => {
                    let message = match rule {
                        Rule::Table => duplicate(),
                        Rule::Pair(_) => frozen(parents),
                        _ => frozen(key),
                    };
                    return Err(self.error(&message));
                }
                Some(Item::Table(id) | Item::Rows(id) | Item::Dotted(id, _)) => {
                    if matches!(rule, Rule::Pair(_))
                        && !matches!(parent, Some(Item::Dotted(_, owner)) if *owner == base)
                    {
                        return Err(self.error(&format!(
                            "Cannot redefine namespace {}",
                            namespace(header, &key[..=i])
                        )));
                    }
                    *id
                }
                Some(Item::Implicit(id)) => *id,
                None => self.new_table(),
                _ => return Err(self.error("Cannot overwrite a value")),
            };
            if matches!(rule, Rule::Pair(_)) {
                self.tables[table].insert(part.clone(), Item::Dotted(child, base));
            } else {
                self.tables[table]
                    .entry(part.clone())
                    .or_insert(Item::Implicit(child));
            }
            table = child;
        }
        let (value, current) = match (rule, self.tables[table].get(name)) {
            (Rule::Table, None) => {
                let id = self.new_table();
                (Item::Table(id), id)
            }
            (Rule::Table, Some(Item::Implicit(id))) => (Item::Table(*id), *id),
            (Rule::Table, Some(Item::Text(_) | Item::Scalar(_))) => {
                return Err(self.error("Cannot overwrite a value"));
            }
            (Rule::Table, _) => return Err(self.error(&duplicate())),
            (Rule::Rows, None | Some(Item::Rows(_))) => {
                let id = self.new_table();
                (Item::Rows(id), id)
            }
            (Rule::Rows | Rule::Inline(_), Some(Item::Array | Item::Inline(_))) => {
                return Err(self.error(&frozen(key)));
            }
            (Rule::Pair(value) | Rule::Inline(value), None) => (value, base),
            (Rule::Inline(_), _) => {
                return Err(self.error(&format!("Duplicate inline table key {}", repr(name))));
            }
            _ => return Err(self.error("Cannot overwrite a value")),
        };
        self.tables[table].insert(name.clone(), value);
        Ok(current)
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_basic_str(src, pos, *, multiline)
    fn string(&mut self, allow_multiline: bool) -> Result<String, Failure> {
        let literal = self.rest.starts_with('\'');
        let triple = if literal { "'''" } else { "\"\"\"" };
        let multi = allow_multiline && self.rest.starts_with(triple);
        let delim = if multi { triple } else { &triple[..1] };
        self.take(delim);
        if multi {
            self.take("\n");
        }
        if literal && !self.rest.contains(delim) {
            self.rest = "";
            return Err(self.error(&format!("Expected {}", repr(delim))));
        }
        let mut value = String::new();
        while !self.take(delim) {
            let Some(c) = self.rest.chars().next() else {
                return Err(self.error("Unterminated string"));
            };
            if c.is_ascii_control() && c != '\t' && !(multi && c == '\n') {
                let msg = if literal {
                    "Found invalid character"
                } else {
                    "Illegal character"
                };
                return Err(self.error(&format!("{msg} {}", repr(&c.to_string()))));
            }
            self.rest = &self.rest[c.len_utf8()..];
            if c == '\\' && !literal {
                self.with_frames(1 + usize::from(multi), |p| p.escape(multi, &mut value))?;
            } else {
                value.push(c);
            }
        }
        if multi {
            for _ in 0..2 {
                if self.take(&triple[..1]) {
                    value.push_str(&triple[..1]);
                }
            }
        }
        Ok(value)
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_basic_str_escape(src, pos, *, multiline=False)
    fn escape(&mut self, multi: bool, value: &mut String) -> Result<(), Failure> {
        let invalid = "Unescaped '\\' in a string";
        let Some(c) = self.rest.chars().next() else {
            return Err(self.error(invalid));
        };
        self.rest = &self.rest[c.len_utf8()..];
        value.push(match c {
            '"' | '\\' => c,
            'b' => '\x08',
            't' => '\t',
            'n' => '\n',
            'f' => '\x0c',
            'r' => '\r',
            'u' => self.with_frames(1, |p| p.hex_char(4))?,
            'U' => self.with_frames(1, |p| p.hex_char(8))?,
            ' ' | '\t' | '\n' if multi => {
                self.check_depth(1)?;
                self.space();
                if c != '\n' && !self.rest.is_empty() && !self.rest.starts_with('\n') {
                    return Err(self.error(invalid));
                }
                self.rest = self.rest.trim_start_matches([' ', '\t', '\n']);
                return Ok(());
            }
            _ => return Err(self.error(invalid)),
        });
        Ok(())
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_hex_char(src, pos, hex_len)
    fn hex_char(&mut self, len: usize) -> Result<char, Failure> {
        let code = self
            .rest
            .get(..len)
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or_else(|| self.error("Invalid hex value"))?;
        self.rest = &self.rest[len..];
        self.check_depth(1)?;
        char::from_u32(code)
            .ok_or_else(|| self.error("Escaped character is not a Unicode scalar value"))
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_value(src, pos, parse_float)
    fn value(&mut self) -> Result<Item, Failure> {
        enum Frame {
            Array,
            Inline(usize, Vec<String>),
        }
        let mut stack = Vec::new();
        'value: loop {
            self.check_depth(1)?;
            let mut item = if self.take("[") {
                self.frames += 2;
                self.array_space()?;
                if !self.take("]") {
                    stack.push(Frame::Array);
                    continue;
                }
                self.frames -= 2;
                Item::Array
            } else if self.take("{") {
                self.check_depth(3)?;
                let id = self.new_table();
                self.space();
                if !self.take("}") {
                    self.frames += 3;
                    stack.push(Frame::Inline(id, self.assignment()?));
                    continue;
                }
                Item::Inline(id)
            } else if self.rest.starts_with(['"', '\'']) {
                Item::Text(self.with_frames(2, |p| p.string(true))?)
            } else {
                self.scalar()?
            };
            while let Some(frame) = stack.pop() {
                match frame {
                    Frame::Array => {
                        self.array_space()?;
                        if self.take(",") {
                            self.array_space()?;
                            if !self.rest.starts_with(']') {
                                stack.push(Frame::Array);
                                continue 'value;
                            }
                        }
                        self.frames -= 2;
                        if !self.take("]") {
                            return Err(self.error("Unclosed array"));
                        }
                        item = Item::Array;
                    }
                    Frame::Inline(id, key) => {
                        self.define(id, &[], &key, Rule::Inline(item))?;
                        self.space();
                        if self.take(",") {
                            stack.push(Frame::Inline(id, self.assignment()?));
                            continue 'value;
                        }
                        if !self.take("}") {
                            return Err(self.error("Unclosed inline table"));
                        }
                        item = Item::Inline(id);
                        self.frames -= 3;
                    }
                }
            }
            return Ok(item);
        }
    }

    // CPython 3.13, Lib/tomllib/_parser.py: def parse_value(src, pos, parse_float)
    fn scalar(&mut self) -> Result<Item, Failure> {
        if self.take("true") || self.take("false") {
            return Ok(Item::Scalar("bool"));
        }
        for literal in ["inf", "nan", "+inf", "-inf", "+nan", "-nan"] {
            if self.take(literal) {
                return Ok(Item::Scalar("float"));
            }
        }
        let value = self.rest;
        if let Some(date) = value.get(..10).filter(|date| {
            date.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && date.as_bytes()[4] == b'-'
                && date.as_bytes()[7] == b'-'
                && pair(date, 5, 1, 12)
                && pair(date, 8, 1, 31)
        }) {
            let mut rest = &value[10..];
            let mut ty = "datetime.date";
            if let Some((clock, len)) = rest
                .strip_prefix(['T', 't', ' '])
                .and_then(|s| time_len(s).map(|len| (s, len)))
            {
                ty = "datetime.datetime";
                rest = &clock[len..];
                if rest.starts_with(['Z', 'z']) {
                    rest = &rest[1..];
                } else if rest.starts_with(['+', '-']) && hour_minute(&rest[1..]) {
                    self.cached_tz(&rest[..6])?;
                    rest = &rest[6..];
                }
            }
            if fromisoformat(date).is_none() {
                return Err(self.error("Invalid date or datetime"));
            }
            self.rest = rest;
            return Ok(Item::Scalar(ty));
        }
        if let Some(len) = time_len(value) {
            self.rest = &value[len..];
            return Ok(Item::Scalar("datetime.time"));
        }
        let Some(len) = number_len(value) else {
            return Err(self.error("Invalid value"));
        };
        let (number, rest) = value.split_at(len);
        self.rest = rest;
        if !number.starts_with("0x") && number.contains(['.', 'e', 'E']) {
            return Ok(Item::Scalar("float"));
        }
        if len > INT_MAX_STR_DIGITS && !number.starts_with('0') {
            let count = number.bytes().filter(u8::is_ascii_digit).count();
            if count > INT_MAX_STR_DIGITS {
                return Err(("ValueError", format!(
                    "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: \
                     value has {count} digits; use sys.set_int_max_str_digits() to increase the limit"
                )));
            }
        }
        Ok(Item::Scalar("int"))
    }

    // CPython 3.13, Lib/tomllib/_re.py: def cached_tz(hour_str, minute_str, sign_str)
    fn cached_tz(&self, offset: &str) -> Result<(), Failure> {
        static OFFSETS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let mut offsets = match OFFSETS.lock() {
            Ok(offsets) => offsets,
            Err(err) => err.into_inner(),
        };
        if !offsets.contains(offset) {
            self.check_depth(2)?;
            offsets.insert(offset.to_string());
        }
        Ok(())
    }
}

// CPython 3.13, Lib/tomllib/_re.py: def match_to_datetime(match)
fn pair(text: &str, at: usize, min: u8, max: u8) -> bool {
    text.get(at..at + 2).is_some_and(|s| {
        s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u8>().is_ok_and(|v| (min..=max).contains(&v))
    })
}

// CPython 3.13, Lib/tomllib/_re.py: def match_to_datetime(match)
fn hour_minute(text: &str) -> bool {
    text.as_bytes().get(2) == Some(&b':') && pair(text, 0, 0, 23) && pair(text, 3, 0, 59)
}

// CPython 3.13, Lib/tomllib/_re.py: def match_to_localtime(match)
fn time_len(text: &str) -> Option<usize> {
    if !hour_minute(text) || text.as_bytes().get(5) != Some(&b':') || !pair(text, 6, 0, 59) {
        return None;
    }
    let digits = text[8..]
        .strip_prefix('.')
        .map_or(0, |s| s.bytes().take_while(u8::is_ascii_digit).count());
    Some(if digits == 0 { 8 } else { 9 + digits })
}

// CPython 3.13, Lib/tomllib/_re.py: def match_to_number(match, parse_float)
fn scalar_digits(value: &str, radix: u32) -> usize {
    let mut end = 0;
    for (index, c) in value.char_indices() {
        if c.is_digit(radix) {
            end = index + 1;
        } else if c != '_' || index == 0 || index != end {
            break;
        }
    }
    end
}

// CPython 3.13, Lib/tomllib/_re.py: def match_to_number(match, parse_float)
fn number_len(value: &str) -> Option<usize> {
    for (prefix, base) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = value.strip_prefix(prefix) {
            let digits = scalar_digits(rest, base);
            return Some(if digits == 0 { 1 } else { 2 + digits });
        }
    }
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let whole = scalar_digits(unsigned, 10);
    if whole == 0 {
        return None;
    }
    let mut end = value.len() - unsigned.len() + if unsigned.starts_with('0') { 1 } else { whole };
    if let Some(fraction) = value[end..].strip_prefix('.') {
        let digits = scalar_digits(fraction, 10);
        if digits > 0 {
            end += 1 + digits;
        }
    }
    if let Some(exponent) = value[end..].strip_prefix(['e', 'E']) {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        let digits = scalar_digits(exponent, 10);
        if digits > 0 {
            end = value.len() - exponent.len() + digits;
        }
    }
    Some(end)
}
