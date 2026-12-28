pub mod text;
pub use text::PyStr;
use text::Text;

#[derive(Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Integer(String),
    Float(f64),
    String(PyStr),
    Array(Vec<Value>),
    Object(Vec<(PyStr, Value)>),
}

impl Drop for Value {
    // CPython 3.13, Objects/listobject.c: list_dealloc(PyObject *self)
    fn drop(&mut self) {
        let mut pending = Vec::new();
        let drain = |value: &mut Self, pending: &mut Vec<Self>| match value {
            Self::Array(items) => pending.append(items),
            Self::Object(pairs) => pending.extend(pairs.drain(..).map(|(_, child)| child)),
            _ => {}
        };
        drain(self, &mut pending);
        while let Some(mut child) = pending.pop() {
            drain(&mut child, &mut pending);
        }
    }
}

impl Clone for Value {
    // CPython 3.13, Lib/copy.py: def deepcopy(x, memo=None, _nil=[])
    fn clone(&self) -> Self {
        let mut result = Self::Null;
        let mut pending = Vec::new();
        let mut next = Some((self, &mut result));
        while let Some((source, dest)) = next {
            match source {
                Self::Null => {}
                Self::Bool(v) => *dest = Self::Bool(*v),
                Self::Integer(v) => *dest = Self::Integer(v.clone()),
                Self::Float(v) => *dest = Self::Float(*v),
                Self::String(v) => *dest = Self::String(v.clone()),
                Self::Array(items) => {
                    *dest = Self::Array(items.iter().map(|_| Self::Null).collect());
                    if let Self::Array(copy) = dest {
                        pending.extend(items.iter().zip(copy));
                    }
                }
                Self::Object(pairs) => {
                    *dest =
                        Self::Object(pairs.iter().map(|(k, _)| (k.clone(), Self::Null)).collect());
                    if let Self::Object(copy) = dest {
                        pending.extend(pairs.iter().zip(copy).map(|((_, v), (_, slot))| (v, slot)));
                    }
                }
            }
            next = pending.pop();
        }
        result
    }
}

impl PartialEq for Value {
    // CPython 3.13, Objects/object.c: PyObject_RichCompareBool(PyObject *v, PyObject *w, int op)
    fn eq(&self, other: &Self) -> bool {
        let mut pending = Vec::new();
        let mut next = Some((self, other));
        while let Some(pair) = next {
            match pair {
                (Self::Null, Self::Null) => {}
                (Self::Bool(a), Self::Bool(b)) if a == b => {}
                (Self::Integer(a), Self::Integer(b)) if a == b => {}
                (Self::Float(a), Self::Float(b)) if a == b => {}
                (Self::String(a), Self::String(b)) if a == b => {}
                (Self::Array(a), Self::Array(b)) if a.len() == b.len() => {
                    pending.extend(a.iter().zip(b))
                }
                (Self::Object(a), Self::Object(b)) if a.len() == b.len() => {
                    for ((key, x), (other_key, y)) in a.iter().zip(b) {
                        if key != other_key {
                            return false;
                        }
                        pending.push((x, y));
                    }
                }
                _ => return false,
            }
            next = pending.pop();
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grammar {
    pub constants: bool,
    pub unique_keys: bool,
}

pub const LOADS: Grammar = Grammar {
    constants: true,
    unique_keys: false,
};
pub const LOADS_UNIQUE: Grammar = Grammar {
    constants: true,
    unique_keys: true,
};
pub const LOADS_UNIQUE_FINITE: Grammar = Grammar {
    constants: false,
    unique_keys: true,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Value(Value),
    Invalid,
    TooDeep,
}

const CALLING_PYTHON: &str = " while calling a Python object";
pub const DEPTH_LIMIT: usize = 9998;
pub const INT_MAX_STR_DIGITS: usize = 4300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Separators {
    pub item: &'static str,
    pub key: &'static str,
}

pub const COMPACT: Separators = Separators {
    item: ",",
    key: ":",
};
pub const DEFAULT: Separators = Separators {
    item: ", ",
    key: ": ",
};
pub const INDENTED: Separators = Separators {
    item: ",",
    key: ": ",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dumps {
    pub separators: Separators,
    pub indent: Option<usize>,
    pub sort_keys: bool,
}

pub const DUMPS_COMPACT: Dumps = Dumps {
    separators: COMPACT,
    indent: None,
    sort_keys: false,
};
pub const DUMPS_COMPACT_SORTED: Dumps = Dumps {
    separators: COMPACT,
    indent: None,
    sort_keys: true,
};
pub const DUMPS_DEFAULT_SORTED: Dumps = Dumps {
    separators: DEFAULT,
    indent: None,
    sort_keys: true,
};
pub const DUMPS_INDENT_1: Dumps = Dumps {
    separators: INDENTED,
    indent: Some(1),
    sort_keys: false,
};

impl Value {
    // CPython 3.13, Objects/object.c: int PyObject_IsTrue(PyObject *v)
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Integer(lexeme) => lexeme != "0",
            Value::Float(f) => *f != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(pairs) => !pairs.is_empty(),
        }
    }

    // CPython 3.13, Objects/dictobject.c: PyObject *dict_get(PyDictObject *self, PyObject *key, PyObject *default_value)
    pub fn get<K: ?Sized>(&self, key: &K) -> Option<&Value>
    where
        PyStr: PartialEq<K>,
    {
        match self {
            Value::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    // CPython 3.13, Objects/dictobject.c: int PyDict_Contains(PyObject *op, PyObject *key)
    pub fn contains_key<K: ?Sized>(&self, key: &K) -> bool
    where
        PyStr: PartialEq<K>,
    {
        self.get(key).is_some()
    }

    // CPython 3.13, Objects/dictobject.c: int PyDict_SetItem(PyObject *op, PyObject *key, PyObject *value)
    pub fn set(&mut self, key: impl Into<PyStr>, value: Value) {
        let key = key.into();
        match self {
            Value::Object(pairs) => match pairs.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = value,
                None => pairs.push((key, value)),
            },
            _ => panic!("PyDict_SetItem on a non-object"),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyObject *PyUnicode_FromString(const char *u)
    pub fn string(text: impl Into<PyStr>) -> Value {
        Value::String(text.into())
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromObject(obj)
    pub fn as_pystr(&self) -> Option<&PyStr> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8AndSize(unicode, size)
    pub fn as_str(&self) -> Option<&str> {
        self.as_pystr()?.as_str()
    }

    // CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromLongLong(long long ival)
    pub fn integer(number: i128) -> Value {
        Value::Integer(number.to_string())
    }

    // CPython 3.13, Objects/dictobject.c: PyObject *PyDict_New(void)
    pub fn object(pairs: Vec<(&str, Value)>) -> Value {
        let mut answer = Value::Object(Vec::new());
        for (key, value) in pairs {
            answer.set(key, value);
        }
        answer
    }
}

#[derive(Clone, Copy)]
enum Hooks {
    None,
    ParseConstant,
    Python(usize),
}

struct Scanner<'a> {
    chars: &'a [u32],
    index: usize,
    grammar: Grammar,
    hooks: Hooks,
    depth: usize,
    refusal: &'static str,
    reason: &'static str,
}

impl Scanner<'_> {
    // CPython 3.13, Lib/json/decoder.py: def py_scanstring(s, end, strict=True, ...)
    fn at(&self, index: usize) -> Option<char> {
        char::from_u32(*self.chars.get(index)?)
    }

    // CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
    fn invalid<T>(&mut self, reason: &'static str, position: usize) -> Option<T> {
        self.reason = reason;
        self.index = position;
        None
    }

    // CPython 3.13, Lib/json/decoder.py: WHITESPACE = re.compile(r'[ \t\n\r]*', FLAGS)
    fn skip_whitespace(&mut self) {
        while self.index < self.chars.len()
            && matches!(self.at(self.index), Some(' ' | '\t' | '\n' | '\r'))
        {
            self.index += 1;
        }
    }

    // CPython 3.13, Modules/_json.c: static int _match_literal(...) as used by scan_once_unicode
    fn literal(&mut self, word: &str) -> bool {
        let end = self.index + word.len();
        if end <= self.chars.len()
            && self.chars[self.index..end]
                .iter()
                .copied()
                .eq(word.chars().map(u32::from))
        {
            self.index = end;
            return true;
        }
        false
    }

    // nisi_v02.py: def _json_bytes(raw) and telemetry_records.py: def _json_object(raw, limit)
    fn pairs_hook(&mut self, duplicate: bool) -> Option<()> {
        const PAIRS_HOOK_DEPTH: usize = DEPTH_LIMIT - 1;
        if self.grammar.unique_keys {
            if matches!(self.hooks, Hooks::Python(_)) && self.depth >= PAIRS_HOOK_DEPTH {
                self.refusal = "RECURSIONERROR";
                self.reason = "";
                return None;
            }
            if duplicate {
                self.refusal = "OBJECT_PAIRS_HOOK";
                return None;
            }
        }
        Some(())
    }

    // nisi_v02.py: def _json_bytes(raw) and telemetry_records.py: def _json_object(raw, limit)
    fn failure(&self) -> (&'static str, &'static str, usize) {
        const DUPLICATE_FRAMES: usize = 2;
        const INVALID_CONSTANT_FRAMES: usize = 3;
        if matches!(self.hooks, Hooks::Python(_))
            || matches!(self.refusal, "JSONDECODEERROR" | "VALUEERROR")
        {
            let remaining = DEPTH_LIMIT.saturating_sub(self.depth);
            let suffix = match (self.refusal, self.reason, remaining) {
                ("PARSE_CONSTANT" | "OBJECT_PAIRS_HOOK", _, DUPLICATE_FRAMES)
                | ("JSONDECODEERROR" | "VALUEERROR", _, 0) => Some(CALLING_PYTHON),
                ("JSONDECODEERROR", "Expecting value", _) => None,
                ("JSONDECODEERROR", _, 3) => Some(CALLING_PYTHON),
                ("PARSE_CONSTANT", _, 0..=INVALID_CONSTANT_FRAMES)
                | ("JSONDECODEERROR", _, 1 | 2) => Some(""),
                _ => None,
            };
            if let Some(suffix) = suffix {
                return ("RECURSIONERROR", suffix, self.index);
            }
        }
        (self.refusal, self.reason, self.index)
    }

    // CPython 3.13, Modules/_json.c: static PyObject *scan_once_unicode(...)
    fn value(&mut self) -> Option<Value> {
        use std::collections::HashMap;
        type KeyIndex = Box<HashMap<PyStr, usize>>;
        enum Frame {
            Array(Vec<Value>),
            Object(Vec<(PyStr, Value)>, PyStr, bool, Option<KeyIndex>),
        }
        let frames = match self.hooks {
            Hooks::Python(frames) => frames,
            _ => 0,
        };
        let mut stack = Vec::new();
        // Flat objects need no heap stack.
        let mut active = None;
        'scan: loop {
            self.depth = frames + stack.len() + usize::from(active.is_some());
            let current = self.at(self.index)?;
            let mut value = match current {
                '[' | '{' => {
                    if self.depth >= DEPTH_LIMIT {
                        self.refusal = "RECURSIONERROR";
                        self.reason = if current == '[' { "array" } else { "object" };
                        return None;
                    }
                    self.index += 1;
                    self.skip_whitespace();
                    self.depth += 1;
                    let array = current == '[';
                    if self.at(self.index) != Some(if array { ']' } else { '}' }) {
                        if let Some(parent) = active.replace(if array {
                            Frame::Array(Vec::new())
                        } else {
                            Frame::Object(Vec::with_capacity(4), self.key()?, false, None)
                        }) {
                            stack.push(parent);
                        }
                        continue;
                    }
                    self.index += 1;
                    if !array {
                        self.pairs_hook(false)?;
                    }
                    if array {
                        Value::Array(vec![])
                    } else {
                        Value::Object(vec![])
                    }
                }
                _ => self.scalar(current)?,
            };
            while let Some(frame) = active.take() {
                self.depth = frames + stack.len() + 1;
                self.skip_whitespace();
                match frame {
                    Frame::Array(mut items) => {
                        items.push(value);
                        if self.more(']', "Illegal trailing comma before end of array")? {
                            active = Some(Frame::Array(items));
                            continue 'scan;
                        }
                        value = Value::Array(items);
                    }
                    Frame::Object(mut pairs, key, mut duplicate, mut index) => {
                        // Small objects need no index.
                        let existing = if pairs.len() < 16 {
                            pairs.iter_mut().find(|(k, _)| *k == key)
                        } else {
                            let keys = index.get_or_insert_with(|| {
                                Box::new(
                                    pairs
                                        .iter()
                                        .enumerate()
                                        .map(|(i, (k, _))| (k.clone(), i))
                                        .collect(),
                                )
                            });
                            let i = *keys.entry(key.clone()).or_insert(pairs.len());
                            pairs.get_mut(i)
                        };
                        if let Some((_, slot)) = existing {
                            *slot = value;
                            duplicate = true;
                        } else {
                            pairs.push((key, value));
                        }
                        if self.more('}', "Illegal trailing comma before end of object")? {
                            active = Some(Frame::Object(pairs, self.key()?, duplicate, index));
                            continue 'scan;
                        }
                        self.pairs_hook(duplicate)?;
                        value = Value::Object(pairs);
                    }
                }
                active = stack.pop();
            }
            return Some(value);
        }
    }

    // CPython 3.13, Modules/_json.c: static PyObject *scan_once_unicode(...)
    fn scalar(&mut self, current: char) -> Option<Value> {
        let constants = self.grammar.constants || !matches!(self.hooks, Hooks::None);
        match current {
            '"' => {
                self.index += 1;
                self.string().map(Value::String)
            }
            'n' if self.literal("null") => Some(Value::Null),
            't' if self.literal("true") => Some(Value::Bool(true)),
            'f' if self.literal("false") => Some(Value::Bool(false)),
            'N' if constants && self.literal("NaN") => self.constant(f64::NAN),
            'I' if constants && self.literal("Infinity") => self.constant(f64::INFINITY),
            '-' if constants && self.literal("-Infinity") => self.constant(f64::NEG_INFINITY),
            '-' | '0'..='9' => self.number(),
            _ => None,
        }
    }

    // CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
    fn constant(&mut self, value: f64) -> Option<Value> {
        const DEFAULT_CONSTANT_DEPTH: usize = DEPTH_LIMIT;
        if self.grammar.constants {
            if self.depth >= DEFAULT_CONSTANT_DEPTH {
                self.refusal = "RECURSIONERROR";
                self.reason = CALLING_PYTHON;
                return None;
            }
            Some(Value::Float(value))
        } else {
            self.refusal = "PARSE_CONSTANT";
            None
        }
    }

    // CPython 3.13, Modules/_json.c: static PyObject *_match_number_unicode(PyScannerObject *s, PyObject *pystr, Py_ssize_t start, Py_ssize_t *next_idx_ptr)
    fn number(&mut self) -> Option<Value> {
        let start = self.index;
        let digit = |scanner: &Self, at: usize| scanner.at(at).is_some_and(|c| c.is_ascii_digit());
        if self.at(self.index) == Some('-') {
            self.index += 1;
        }
        if !digit(self, self.index) {
            self.index = start;
            return None;
        }
        if self.at(self.index) == Some('0') {
            self.index += 1;
        } else {
            while digit(self, self.index) {
                self.index += 1;
            }
        }
        let mut float = false;
        if self.at(self.index) == Some('.') && digit(self, self.index + 1) {
            float = true;
            self.index += 1;
            while digit(self, self.index) {
                self.index += 1;
            }
        }
        if matches!(self.at(self.index), Some('e' | 'E')) {
            let mut cursor = self.index + 1;
            if matches!(self.at(cursor), Some('+' | '-')) {
                cursor += 1;
            }
            if digit(self, cursor) {
                float = true;
                self.index = cursor;
                while digit(self, self.index) {
                    self.index += 1;
                }
            }
        }
        let lexeme: String = self.chars[start..self.index]
            .iter()
            .map(|&c| char::from_u32(c).expect("numeric character"))
            .collect();
        if float {
            return Some(Value::Float(
                lexeme
                    .parse::<f64>()
                    .expect("float lexeme matched the number grammar"),
            ));
        }
        let digits = lexeme.trim_start_matches('-');
        if digits.len() > INT_MAX_STR_DIGITS {
            self.refusal = "VALUEERROR";
            return None;
        }
        if digits == "0" {
            return Some(Value::Integer("0".to_string()));
        }
        Some(Value::Integer(lexeme))
    }

    // CPython 3.13, Lib/json/decoder.py: def py_scanstring(s, end, strict=True, ...)
    fn string(&mut self) -> Option<PyStr> {
        let start = self.index - 1;
        let mut answer = PyStr::new();
        loop {
            let Some(&code) = self.chars.get(self.index) else {
                return self.invalid("Unterminated string starting at", start);
            };
            self.index += 1;
            let Some(current) = char::from_u32(code) else {
                answer.push_codepoint(code);
                continue;
            };
            match current {
                '"' => return Some(answer),
                '\\' => {
                    let Some(escape) = self.at(self.index) else {
                        if self.index < self.chars.len() {
                            return self.invalid(r"Invalid \escape", self.index - 1);
                        }
                        return self.invalid("Unterminated string starting at", start);
                    };
                    self.index += 1;
                    match escape {
                        '"' => answer.push('"'),
                        '\\' => answer.push('\\'),
                        '/' => answer.push('/'),
                        'b' => answer.push('\u{8}'),
                        'f' => answer.push('\u{c}'),
                        'n' => answer.push('\n'),
                        'r' => answer.push('\r'),
                        't' => answer.push('\t'),
                        'u' => match self.unicode_escape() {
                            Some(code) => answer.push_codepoint(code),
                            None => return self.invalid(r"Invalid \uXXXX escape", self.index - 1),
                        },
                        _ => return self.invalid(r"Invalid \escape", self.index - 2),
                    }
                }
                c if (c as u32) < 0x20 => {
                    return self.invalid("Invalid control character at", self.index - 1)
                }
                c => answer.push(c),
            }
        }
    }

    // CPython 3.13, Modules/_json.c: static Py_UCS4 scanstring_unicode(...) \uXXXX branch
    fn hex4(&mut self) -> Option<u32> {
        let end = self.index + 4;
        if end > self.chars.len() {
            return None;
        }
        let mut code = 0u32;
        for c in &self.chars[self.index..end] {
            code = code * 16 + char::from_u32(*c)?.to_digit(16)?;
        }
        self.index = end;
        Some(code)
    }

    // CPython 3.13, Lib/json/decoder.py: def py_scanstring(s, end, strict=True, ...)
    fn unicode_escape(&mut self) -> Option<u32> {
        let first = self.hex4()?;
        if (0xD800..0xDC00).contains(&first)
            && self.at(self.index) == Some('\\')
            && self.at(self.index + 1) == Some('u')
        {
            let saved = self.index;
            self.index += 2;
            let second = self.hex4()?;
            if (0xDC00..0xE000).contains(&second) {
                let combined = 0x10000 + (((first - 0xD800) << 10) | (second - 0xDC00));
                return Some(combined);
            }
            self.index = saved;
        }
        Some(first)
    }

    // CPython 3.13, Modules/_json.c: static PyObject *_parse_object_unicode(PyScannerObject *s, PyObject *memo, PyObject *pystr, Py_ssize_t idx, Py_ssize_t *next_idx_ptr)
    fn key(&mut self) -> Option<PyStr> {
        if self.at(self.index) != Some('"') {
            return self.invalid(
                "Expecting property name enclosed in double quotes",
                self.index,
            );
        }
        self.index += 1;
        let key = self.string()?;
        self.skip_whitespace();
        if self.at(self.index) != Some(':') {
            return self.invalid("Expecting ':' delimiter", self.index);
        }
        self.index += 1;
        self.skip_whitespace();
        Some(key)
    }

    // CPython 3.13, Modules/_json.c: static PyObject *_parse_array_unicode(...)
    fn more(&mut self, end: char, trailing: &'static str) -> Option<bool> {
        match self.at(self.index) {
            Some(c) if c == end => {
                self.index += 1;
                Some(false)
            }
            Some(',') => {
                let comma = self.index;
                self.index += 1;
                self.skip_whitespace();
                if self.at(self.index) == Some(end) {
                    return self.invalid(trailing, comma);
                }
                Some(true)
            }
            _ => self.invalid("Expecting ',' delimiter", self.index),
        }
    }
}

// CPython 3.13, Lib/json/decoder.py: def decode(self, s, _w=WHITESPACE.match)
pub fn loads(text: &(impl Text + ?Sized), grammar: Grammar) -> Parsed {
    parsed(decode(text, grammar))
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
pub(crate) fn parsed(result: Result<Value, &'static str>) -> Parsed {
    match result {
        Ok(value) => Parsed::Value(value),
        Err("RECURSIONERROR") => Parsed::TooDeep,
        Err("JSONDECODEERROR" | "VALUEERROR" | "OBJECT_PAIRS_HOOK") => Parsed::Invalid,
        Err(code) => panic!("unexpected JSON refusal {code}"),
    }
}

// CPython 3.13, Lib/json/decoder.py: def decode(self, s, _w=WHITESPACE.match)
pub(crate) fn decode(text: &(impl Text + ?Sized), grammar: Grammar) -> Result<Value, &'static str> {
    scan(text, grammar, Hooks::None).map_err(|(code, _, _)| code)
}

// CPython 3.13, Lib/json/decoder.py: def decode(self, s, _w=WHITESPACE.match)
pub(crate) fn decode_at(
    text: &str,
    grammar: Grammar,
) -> Result<Value, (&'static str, &'static str, usize)> {
    scan(text, grammar, Hooks::None)
}

// durable_model_journal.py: def _read_locked(self)
pub(crate) fn decode_journal(text: &(impl Text + ?Sized)) -> Result<Value, &'static str> {
    scan(text, LOADS_UNIQUE_FINITE, Hooks::ParseConstant).map_err(|(code, _, _)| code)
}

// CPython 3.13, Lib/json/decoder.py: def decode(self, s, _w=WHITESPACE.match)
fn scan(
    text: &(impl Text + ?Sized),
    grammar: Grammar,
    hooks: Hooks,
) -> Result<Value, (&'static str, &'static str, usize)> {
    let (utf8, points) = text.parts();
    let decoded: Vec<u32>;
    let chars = if points.is_empty() {
        decoded = utf8.chars().map(u32::from).collect();
        decoded.as_slice()
    } else {
        points
    };
    let mut scanner = Scanner {
        chars,
        index: 0,
        grammar,
        hooks,
        depth: 0,
        refusal: "JSONDECODEERROR",
        reason: "Expecting value",
    };
    scanner.skip_whitespace();
    let value = scanner.value().ok_or_else(|| scanner.failure())?;
    scanner.skip_whitespace();
    if scanner.index != chars.len() {
        return Err(("JSONDECODEERROR", "Extra data", scanner.index));
    }
    Ok(value)
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, *, cls=None, object_hook=None, parse_float=None, parse_int=None, parse_constant=None, object_pairs_hook=None, **kw)
pub(crate) fn decode_with_hooks(
    text: &str,
    grammar: Grammar,
    extra_frames: usize,
) -> Result<Value, (&'static str, String)> {
    scan(text, grammar, Hooks::Python(extra_frames)).map_err(|(code, reason, _)| {
        let message = if code == "RECURSIONERROR" {
            recursion_message(reason)
        } else {
            String::new()
        };
        (code, message)
    })
}

// CPython 3.13, Modules/_json.c: static PyObject *scan_once_unicode(...)
fn recursion_message(reason: &str) -> String {
    match reason {
        "array" | "object" => format!(
            "maximum recursion depth exceeded while decoding a JSON {reason} from a unicode string"
        ),
        _ => format!("maximum recursion depth exceeded{reason}"),
    }
}

// CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
pub fn loads_with_message(text: &(impl Text + ?Sized)) -> Result<Value, String> {
    decode_with_message(text, LOADS, false).map_err(|(_, message)| message)
}

// CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
pub(crate) fn decode_with_message(
    text: &(impl Text + ?Sized),
    grammar: Grammar,
    bytes: bool,
) -> Result<Value, (&'static str, String)> {
    decode_detailed(text, grammar, bytes, Hooks::ParseConstant)
}

// vendor-sync.py: def unique_keys(items)
pub(crate) fn decode_with_pairs_hook(text: &PyStr) -> Result<Value, (&'static str, String)> {
    decode_detailed(text, LOADS_UNIQUE, true, Hooks::Python(0))
}

// CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
fn decode_detailed(
    text: &(impl Text + ?Sized),
    grammar: Grammar,
    bytes: bool,
    hooks: Hooks,
) -> Result<Value, (&'static str, String)> {
    scan(text, grammar, hooks).map_err(|(code, reason, at)| {
        let prefix: Vec<_> = text::codepoints(text).take(at).collect();
        let message = match code {
            "OBJECT_PAIRS_HOOK" => String::new(),
            "PARSE_CONSTANT" => ["NaN", "-Infinity", "Infinity"]
                .into_iter()
                .find(|name| prefix.iter().rev().take(name.len()).copied().eq(name.chars().rev().map(u32::from)))
                .expect("JSON constant")
                .to_owned(),
            "VALUEERROR" => {
                let count = prefix.iter().rev().take_while(|&&c| (48..=57).contains(&c)).count();
                format!("Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has {count} digits; use sys.set_int_max_str_digits() to increase the limit")
            }
            "RECURSIONERROR" => recursion_message(reason),
            "JSONDECODEERROR" => {
                let reason = if !bytes && text::codepoints(text).next() == Some(0xfeff) { "Unexpected UTF-8 BOM (decode using utf-8-sig)" } else { reason };
                let line = prefix.iter().filter(|&&c| c == 10).count()+1;
                let col = prefix.iter().rev().take_while(|&&c| c != 10).count()+1;
                format!("{reason}: line {line} column {col} (char {at})")
            }
            _ => panic!("unexpected JSON refusal {code}"),
        };
        (code, message)
    })
}

// David M. Gay, Correctly Rounded Binary-Decimal and Decimal-Binary Conversions (1990): exact decimal expansion of a finite double
pub fn exact_digits(number: f64) -> (String, i64) {
    let bits = number.abs().to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), biased - 1075)
    };
    let mut limbs: Vec<u64> = vec![
        mantissa % 1_000_000_000,
        mantissa / 1_000_000_000 % 1_000_000_000,
        mantissa / 1_000_000_000_000_000_000,
    ];
    let multiply = |limbs: &mut Vec<u64>, factor: u64| {
        let mut carry = 0u64;
        for limb in limbs.iter_mut() {
            let product = *limb * factor + carry;
            *limb = product % 1_000_000_000;
            carry = product / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    };
    let (factor, count, shift) = if exponent >= 0 {
        (2, exponent, 0)
    } else {
        (5, -exponent, -exponent)
    };
    for _ in 0..count {
        multiply(&mut limbs, factor);
    }
    let mut text = String::new();
    for (position, limb) in limbs.iter().rev().enumerate() {
        if position == 0 {
            text.push_str(&limb.to_string());
        } else {
            text.push_str(&format!("{limb:09}"));
        }
    }
    let digits = text.trim_start_matches('0').to_string();
    let decpt = digits.len() as i64 - shift;
    (digits, decpt)
}

// David M. Gay, dtoa.c: mode 0 shortest digits with ROUND_EVEN on an exact half-way tie
fn shortest_digits(number: f64) -> (String, i64) {
    let scientific = format!("{:e}", number.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("LowerExp always writes an exponent");
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let decpt = exponent
        .parse::<i64>()
        .expect("LowerExp exponent is an integer")
        + 1;
    if number == 0.0 {
        return (digits, decpt);
    }
    let (exact, exact_decpt) = exact_digits(number);
    let count = digits.len();
    if exact_decpt != decpt || exact.len() <= count {
        return (digits, decpt);
    }
    let remainder = &exact[count..];
    if !(remainder.starts_with('5') && remainder[1..].bytes().all(|b| b == b'0')) {
        return (digits, decpt);
    }
    let truncated = exact[..count].to_string();
    let mut bumped: Vec<u8> = truncated.clone().into_bytes();
    let mut index = bumped.len();
    while index > 0 && bumped[index - 1] == b'9' {
        bumped[index - 1] = b'0';
        index -= 1;
    }
    if index == 0 {
        return (digits, decpt);
    }
    bumped[index - 1] += 1;
    let bumped = String::from_utf8(bumped).expect("ASCII digits");
    let even = if truncated.as_bytes()[count - 1] % 2 == 0 {
        truncated
    } else {
        bumped
    };
    let round_trips = format!("0.{even}e{decpt}")
        .parse::<f64>()
        .expect("digits parse")
        == number.abs();
    if round_trips {
        (even.trim_end_matches('0').to_string(), decpt)
    } else {
        (digits, decpt)
    }
}

// CPython 3.13, Python/pystrtod.c: char *PyOS_double_to_string(double val, char format_code, int precision, int flags, int *type)
pub fn float_repr(number: f64) -> String {
    if number.is_nan() {
        return "NaN".to_string();
    }
    if number.is_infinite() {
        return if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }
        .to_string();
    }
    let (digits, decpt) = shortest_digits(number);
    let count = digits.len() as i64;
    let mut answer = String::new();
    if number.is_sign_negative() {
        answer.push('-');
    }
    if decpt <= -4 || decpt > 16 {
        answer.push_str(&digits[..1]);
        if count > 1 {
            answer.push('.');
            answer.push_str(&digits[1..]);
        }
        let shown = decpt - 1;
        answer.push('e');
        answer.push(if shown < 0 { '-' } else { '+' });
        answer.push_str(&format!("{:02}", shown.abs()));
    } else if decpt <= 0 {
        answer.push_str("0.");
        answer.push_str(&"0".repeat((-decpt) as usize));
        answer.push_str(&digits);
    } else if decpt >= count {
        answer.push_str(&digits);
        answer.push_str(&"0".repeat((decpt - count) as usize));
        answer.push_str(".0");
    } else {
        answer.push_str(&digits[..decpt as usize]);
        answer.push('.');
        answer.push_str(&digits[decpt as usize..]);
    }
    answer
}

// CPython 3.13, Lib/json/encoder.py: def py_encode_basestring_ascii(s)
pub fn encode_basestring_ascii(text: &(impl Text + ?Sized), out: &mut String) {
    let mut encoded = PyStr::new();
    encode_string(text, true, &mut encoded);
    out.push_str(encoded.as_str().expect("ASCII"));
}

// CPython 3.13, Lib/json/encoder.py: def py_encode_basestring(s)
fn encode_string(text: &(impl Text + ?Sized), ascii: bool, out: &mut PyStr) {
    out.push('"');
    for code in text::codepoints(text) {
        if !ascii && code >= 0x7f {
            out.push_codepoint(code);
            continue;
        }
        let Some(c) = char::from_u32(code) else {
            out.push_str(&format!("\\u{code:04x}"));
            continue;
        };
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

// CPython 3.13, Lib/json/encoder.py: def _make_iterencode(...) _iterencode(o, _current_indent_level)
fn encode(value: &Value, options: Dumps, ascii: bool, out: &mut PyStr) {
    let newline = |out: &mut PyStr, level: usize| {
        if let Some(width) = options.indent {
            out.push('\n');
            out.push_str(&" ".repeat(width * level));
        }
    };
    enum Step<'a> {
        Item(usize, Option<&'a PyStr>, &'a Value),
        End(char),
    }
    let mut pending = Vec::new();
    let mut level = 0;
    let mut next = Some(Step::Item(0, None, value));
    while let Some(step) = next {
        match step {
            Step::End(end) => {
                level -= 1;
                newline(out, level);
                out.push(end);
            }
            Step::Item(position, key, item) => {
                if position > 0 {
                    out.push_str(options.separators.item);
                }
                if level > 0 {
                    newline(out, level);
                }
                if let Some(key) = key {
                    encode_string(key, ascii, out);
                    out.push_str(options.separators.key);
                }
                match item {
                    Value::Null => out.push_str("null"),
                    Value::Bool(true) => out.push_str("true"),
                    Value::Bool(false) => out.push_str("false"),
                    Value::Integer(lexeme) => out.push_str(lexeme),
                    Value::Float(number) => out.push_str(&float_repr(*number)),
                    Value::String(text) => encode_string(text, ascii, out),
                    Value::Array(items) if items.is_empty() => out.push_str("[]"),
                    Value::Object(pairs) if pairs.is_empty() => out.push_str("{}"),
                    Value::Array(items) => {
                        out.push('[');
                        level += 1;
                        pending.push(Step::End(']'));
                        pending.extend(
                            items
                                .iter()
                                .enumerate()
                                .rev()
                                .map(|(i, v)| Step::Item(i, None, v)),
                        );
                    }
                    Value::Object(pairs) => {
                        let mut ordered: Vec<_> = pairs.iter().collect();
                        if options.sort_keys {
                            ordered.sort_by(|a, b| a.0.cmp(&b.0));
                        }
                        out.push('{');
                        level += 1;
                        pending.push(Step::End('}'));
                        pending.extend(
                            ordered
                                .into_iter()
                                .enumerate()
                                .rev()
                                .map(|(i, (k, v))| Step::Item(i, Some(k), v)),
                        );
                    }
                }
            }
        }
        next = pending.pop();
    }
}

// CPython 3.13, Lib/json/__init__.py: def dumps(obj, *, skipkeys=False, ensure_ascii=True, check_circular=True, allow_nan=True, cls=None, indent=None, separators=None, default=None, sort_keys=False, **kw)
pub fn dumps(value: &Value, options: Dumps) -> String {
    let mut out = PyStr::new();
    encode(value, options, true, &mut out);
    out.into_string().expect("ASCII")
}

// CPython 3.13, Lib/json/__init__.py: def dumps(obj, *, ensure_ascii=False, **kw)
pub fn dumps_unicode(value: &Value, options: Dumps) -> PyStr {
    let mut out = PyStr::new();
    encode(value, options, false, &mut out);
    out
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
pub fn loads_unicode(text: &(impl Text + ?Sized), grammar: Grammar) -> Parsed {
    loads(text, grammar)
}

#[cfg(test)]
mod tests {
    use super::*;

    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn value(text: &str) -> Value {
        match loads(text, LOADS) {
            Parsed::Value(v) => v,
            other => panic!("{text:?} parsed as {other:?}"),
        }
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn loads_scalars() {
        assert_eq!(value(" null "), Value::Null);
        assert_eq!(value("true"), Value::Bool(true));
        assert_eq!(value("-0"), Value::Integer("0".into()));
        assert_eq!(value("-12"), Value::Integer("-12".into()));
        assert_eq!(value("1.5e3"), Value::Float(1500.0));
        assert_eq!(value("1E400"), Value::Float(f64::INFINITY));
        assert_eq!(
            value("\"\\ud83d\\ude00\""),
            Value::String("\u{1F600}".into())
        );
        let lone = value(r#""\ud800x""#);
        assert_ne!(lone, Value::string("�x"));
        assert_eq!(dumps(&lone, DUMPS_COMPACT), r#""\ud800x""#);
    }

    #[test]
    // CPython 3.13, Objects/dictobject.c: PyDict_SetItem(op, key, value)
    fn surrogate_keys_keep_their_identity() {
        let mut obj = value(r#"{"\ud800":1,"\ud801":2,"\ud7ff\udbff\udfff":3,"\ue000":4}"#);
        let Value::String(ref key) = value(r#""\ud800""#) else {
            unreachable!()
        };
        assert!(obj.contains_key(key));
        obj.set(key, Value::integer(5));
        let raw = "\u{d7ff}\u{10ffff}";
        let literal = PyStr::from(raw);
        assert_eq!(text::utf8(&literal).unwrap(), raw);
        assert_eq!(obj.get(&literal), Some(&Value::integer(3)));
        assert_eq!(obj.get("\u{e000}"), Some(&Value::integer(4)));
        assert_eq!(text::utf8(key), Err("UNICODEENCODEERROR"));
        assert_eq!(
            dumps(&obj, DUMPS_COMPACT_SORTED),
            r#"{"\ud7ff\udbff\udfff":3,"\ud800":5,"\ud801":2,"\ue000":4}"#
        );
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn loads_rejects() {
        for text in [
            "",
            "01",
            "1.",
            "[1,]",
            "{\"a\" 1}",
            "\"\u{1}\"",
            "\u{feff}1",
            "{1:2}",
            "nul",
            "[] x",
            "\"\\x\"",
        ] {
            assert_eq!(loads(text, LOADS), Parsed::Invalid, "{text:?}");
        }
        assert_eq!(loads("NaN", LOADS_UNIQUE_FINITE), Parsed::Invalid);
        assert_eq!(loads("{\"a\":1,\"a\":2}", LOADS_UNIQUE), Parsed::Invalid);
        assert_eq!(
            loads(&"1".repeat(INT_MAX_STR_DIGITS + 1), LOADS),
            Parsed::Invalid
        );
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn loads_depth() {
        let ok = "[".repeat(DEPTH_LIMIT) + &"]".repeat(DEPTH_LIMIT);
        assert!(matches!(loads(&ok, LOADS), Parsed::Value(_)));
        let deep = "[".repeat(DEPTH_LIMIT + 1) + &"]".repeat(DEPTH_LIMIT + 1);
        assert_eq!(loads(&deep, LOADS), Parsed::TooDeep);
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn depth_round_trip_across_threads() {
        for (open, close) in [("[", "]"), (r#"{"a":"#, "}")] {
            let raw = format!("{}0{}", open.repeat(DEPTH_LIMIT), close.repeat(DEPTH_LIMIT));
            let parsed = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let parsed = value(&raw);
                        let copy = parsed.clone();
                        assert!(copy == parsed);
                        copy
                    })
                    .join()
                    .unwrap()
            });
            assert_eq!(dumps(&parsed, DUMPS_COMPACT), raw);
            assert_eq!(loads(&(raw + "x"), LOADS), Parsed::Invalid);
        }
    }

    #[test]
    // CPython 3.13, Lib/json/decoder.py: def JSONObject(s_and_end, strict, scan_once, object_hook, object_pairs_hook, ...)
    fn duplicate_keys_keep_first_position_last_value() {
        assert_eq!(
            dumps(&value("{\"a\":1,\"b\":2,\"a\":3}"), DUMPS_COMPACT),
            "{\"a\":3,\"b\":2}"
        );
    }

    #[test]
    // CPython 3.13, Lib/json/encoder.py: def floatstr(o, ...)
    fn float_repr_matches_cpython() {
        let cases = [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-7, "1.5e-07"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123.456, "123.456"),
            (1e300, "1e+300"),
            (f64::NAN, "NaN"),
            (f64::from_bits(0xc304_b5b1_dc55_d502), "-728659380583072.2"),
            (f64::from_bits(0xc2ea_e15e_d227_3724), "-236442086357433.12"),
            (5e-324, "5e-324"),
        ];
        for (number, text) in cases {
            assert_eq!(float_repr(number), text);
        }
    }

    #[test]
    // CPython 3.13, Lib/json/encoder.py: def floatstr(o, ...)
    fn exact_digits_of_small_values() {
        assert_eq!(
            (
                exact_digits(0.5).0.trim_end_matches('0'),
                exact_digits(0.5).1
            ),
            ("5", 0)
        );
        assert_eq!(
            (
                exact_digits(1024.0).0.trim_end_matches('0'),
                exact_digits(1024.0).1
            ),
            ("1024", 4)
        );
        assert_eq!(exact_digits(0.1).0.trim_end_matches('0').len(), 55);
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def dumps(obj, ...)
    fn dumps_indent_and_ascii() {
        let v = value("{\"a\":[1,{}],\"b\":[],\"c\":\"\u{e9}\u{1F600}\u{7f}\"}");
        assert_eq!(
            dumps(&v, DUMPS_INDENT_1),
            "{\n \"a\": [\n  1,\n  {}\n ],\n \"b\": [],\n \"c\": \"\\u00e9\\ud83d\\ude00\\u007f\"\n}"
        );
        assert_eq!(
            dumps(&value("{\"b\":1,\"a\":[2,3]}"), DUMPS_DEFAULT_SORTED),
            "{\"a\": [2, 3], \"b\": 1}"
        );
    }

    #[test]
    // CPython 3.13, Objects/object.c: int PyObject_IsTrue(PyObject *v)
    fn truthiness() {
        for (text, truth) in [
            ("0", false),
            ("0.0", false),
            ("NaN", true),
            ("\"\"", false),
            ("[]", false),
            ("{}", false),
            ("1", true),
        ] {
            assert_eq!(value(text).truthy(), truth, "{text}");
        }
    }
}

// Optional Kani harness. CI does not run Kani.
#[cfg(kani)]
mod verification {
    use super::*;

    #[kani::proof]
    #[kani::unwind(4)]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, ...)
    fn loads_never_panics_on_short_ascii() {
        let bytes: [u8; 2] = kani::any();
        kani::assume(bytes.iter().all(|b| b.is_ascii()));
        let text: String = bytes.iter().map(|b| *b as char).collect();
        let _ = loads(&text, LOADS);
    }
}
