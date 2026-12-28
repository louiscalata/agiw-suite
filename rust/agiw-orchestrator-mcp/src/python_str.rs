use crate::json::text::{self, PyStr, Text};
use crate::unicode_15_1::{
    ALNUM_RANGES, DECIMAL_ZEROS, DIGIT_RANGES, PRINTABLE_RANGES, SPACE_RANGES,
};
pub(crate) use repr as fs_repr;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

// CPython 3.13, Objects/unicodeobject.c: static int bisect_ranges(...) as used by _PyUnicode_IsAlpha
fn in_ranges(ranges: &[(u32, u32)], c: char) -> bool {
    let code = c as u32;
    let at = ranges.partition_point(|(_, high)| *high < code);
    at < ranges.len() && ranges[at].0 <= code
}

// CPython 3.13, Objects/unicodectype.c: int _PyUnicode_ToDecimalDigit(Py_UCS4 ch)
pub fn decimal_value(c: char) -> Option<u32> {
    let code = c as u32;
    let at = DECIMAL_ZEROS.partition_point(|zero| *zero <= code);
    if at == 0 {
        return None;
    }
    let zero = DECIMAL_ZEROS[at - 1];
    (code - zero < 10).then_some(code - zero)
}

// CPython 3.13, Objects/unicodectype.c: int _PyUnicode_IsDigit(Py_UCS4 ch)
pub fn isdigit(c: char) -> bool {
    in_ranges(&DIGIT_RANGES, c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_isspace_impl(PyObject *self)
pub fn isspace(c: char) -> bool {
    in_ranges(&SPACE_RANGES, c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_isalnum_impl(PyObject *self)
pub fn isalnum(c: char) -> bool {
    in_ranges(&ALNUM_RANGES, c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_isprintable_impl(PyObject *self)
pub fn isprintable(c: char) -> bool {
    in_ranges(&PRINTABLE_RANGES, c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_isprintable_impl(PyObject *self)
pub fn text_isprintable(value: &(impl Text + ?Sized)) -> bool {
    text::codepoints(value).all(|code| char::from_u32(code).is_some_and(isprintable))
}

// CPython 3.13, Lib/os.py: def fsencode(filename), PEP 383 surrogateescape
pub fn fsencode(text: &(impl Text + ?Sized)) -> Result<OsString, &'static str> {
    fsencode_with_message(text).map_err(|(code, _)| code)
}

// CPython 3.13, Lib/os.py: def fsencode(filename), PEP 383 surrogateescape
pub fn fsencode_with_message(
    text: &(impl Text + ?Sized),
) -> Result<OsString, (&'static str, String)> {
    let (utf8, codes) = text.parts();
    if codes.is_empty() {
        return Ok(OsString::from(utf8));
    }
    let mut bytes = Vec::with_capacity(codes.len());
    let mut points = codes.iter().copied().enumerate();
    while let Some((start, code)) = points.next() {
        if (0xdc80..=0xdcff).contains(&code) {
            bytes.push(code as u8);
        } else if let Some(c) = char::from_u32(code) {
            bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            return Err(text::encode_error(start, code, points.map(|(_, c)| c)));
        }
    }
    Ok(OsString::from_vec(bytes))
}

// CPython 3.13, Lib/os.py: def fsdecode(filename), PEP 383 surrogateescape
pub fn fsdecode(name: &OsStr) -> PyStr {
    let mut s = PyStr::new();
    for chunk in name.as_bytes().utf8_chunks() {
        s.push_str(chunk.valid());
        for &b in chunk.invalid() {
            s.push_codepoint(0xdc00 + u32::from(b));
        }
    }
    s
}

// CPython 3.13, Lib/os.py: def fsdecode(filename), PEP 383 surrogateescape
pub(crate) fn fs_text(text: &(impl Text + ?Sized), replacement: Option<char>) -> String {
    let mut result = String::new();
    for code in text::codepoints(text) {
        if let Some(c) = char::from_u32(code).or(replacement) {
            result.push(c);
        } else {
            result.push_str(&format!("\\u{code:04x}"));
        }
    }
    result
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_repr(PyObject *unicode)
pub fn repr(text: &(impl Text + ?Sized)) -> String {
    let quote =
        if text::codepoints(text).any(|c| c == 39) && !text::codepoints(text).any(|c| c == 34) {
            '"'
        } else {
            '\''
        };
    let mut out = String::from(quote);
    for code in text::codepoints(text) {
        let Some(c) = char::from_u32(code) else {
            out.push_str(&format!("\\u{code:04x}"));
            continue;
        };
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ if c == quote => {
                out.push('\\');
                out.push(c);
            }
            _ if isprintable(c) => out.push(c),
            _ if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
            _ if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push(quote);
    out
}

// CPython 3.13, Modules/_sre/sre.c: #define SRE_UNI_IS_WORD(ch) (SRE_UNI_IS_ALNUM(ch) || (ch) == '_')
pub fn is_word(c: char) -> bool {
    c == '_' || isalnum(c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_strip_impl(PyObject *self, PyObject *chars)
pub fn strip(text: &str) -> &str {
    text.trim_matches(isspace)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_lstrip_impl(PyObject *self, PyObject *chars)
pub fn lstrip(text: &str) -> &str {
    text.trim_start_matches(isspace)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_splitlines_impl(PyObject *self, int keepends)
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let boundary = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        lines.push(&text[start..at]);
        let mut end = at + c.len_utf8();
        if c == '\r' && chars.peek().map(|(_, next)| *next) == Some('\n') {
            chars.next();
            end += 1;
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

// CPython 3.13, Modules/_io/textio.c: PyObject *_PyIncrementalNewlineDecoder_decode(PyObject *myself, PyObject *input, int final)
pub fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

// CPython 3.13, Objects/unicodeobject.c: PyObject *_PyUnicode_TransformDecimalAndSpaceToASCII(PyObject *unicode) then Py_ISSPACE
fn int_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r') || (!c.is_ascii() && isspace(c))
}

// CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromUnicodeObject(PyObject *u, int base) as sign and ASCII digits
pub fn int_digits(text: &str) -> Option<(bool, String)> {
    int_digits_unbounded(text).filter(|(_, digits)| digits.len() <= crate::json::INT_MAX_STR_DIGITS)
}

// CPython 3.13, Objects/longobject.c: PyLong_FromUnicodeObject as used by server.py: def parse_port(value)
pub(crate) fn int_digits_unbounded(text: &str) -> Option<(bool, String)> {
    let body = text.trim_matches(int_space);
    let (negative, digits) = match body.chars().next() {
        Some('-') => (true, &body[1..]),
        Some('+') => (false, &body[1..]),
        _ => (false, body),
    };
    let mut ascii = String::new();
    let mut previous_underscore = true;
    for c in digits.chars() {
        if c == '_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        let digit = decimal_value(c)?;
        previous_underscore = false;
        ascii.push(char::from(b'0' + digit as u8));
    }
    if ascii.is_empty() || previous_underscore {
        return None;
    }
    Some((negative, ascii))
}

// CPython 3.13, Objects/longobject.c: PyObject *PyLong_FromUnicodeObject(PyObject *u, int base) saturated to i128
pub fn int_from_str(text: &str) -> Option<i128> {
    let (negative, digits) = int_digits(text)?;
    let sign = if negative { -1 } else { 1 };
    Some(digits.bytes().fold(0i128, |value, digit| {
        value
            .saturating_mul(10)
            .saturating_add(sign * i128::from(digit - b'0'))
    }))
}

// CPython 3.13, Objects/unicodeobject.c: PyObject *_PyUnicode_TransformDecimalAndSpaceToASCII(PyObject *unicode)
pub(crate) fn transform_decimal_and_space_to_ascii(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            _ if c.is_ascii() => c,
            _ if isspace(c) => ' ',
            _ => decimal_value(c).map_or('?', |digit| char::from(b'0' + digit as u8)),
        })
        .collect()
}

// CPython 3.13, Python/pystrtod.c: const char *_Py_string_to_number_with_underscores(const char *s, Py_ssize_t orig_len, const char *what, PyObject *obj, void *arg, PyObject *(*innerfunc)(const char *, Py_ssize_t, void *))
fn remove_underscores(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev = '\0';
    for c in text.chars() {
        if c == '_' {
            if !prev.is_ascii_digit() {
                return None;
            }
        } else {
            out.push(c);
            if prev == '_' && !c.is_ascii_digit() {
                return None;
            }
        }
        prev = c;
    }
    (prev != '_').then_some(out)
}

// CPython 3.13, Objects/floatobject.c: PyObject *PyFloat_FromString(PyObject *v)
pub fn float_from_str(text: &str) -> Option<f64> {
    if text.contains('\0') {
        return None;
    }
    let ascii = transform_decimal_and_space_to_ascii(text);
    let digits = if ascii.contains('_') {
        remove_underscores(&ascii)?
    } else {
        ascii
    };
    let body = digits.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
    if body.is_empty() {
        return None;
    }
    body.parse::<f64>().ok()
}

// CPython 3.13, Objects/exceptions.c: static PyObject * UnicodeDecodeError_str(PyObject *self)
pub fn utf8_decode(bytes: &[u8]) -> Result<String, String> {
    let error = match std::str::from_utf8(bytes) {
        Ok(text) => return Ok(text.to_string()),
        Err(error) => error,
    };
    let start = error.valid_up_to();
    let (end, reason) = match error.error_len() {
        None => (bytes.len(), "unexpected end of data"),
        Some(length) if matches!(bytes[start], 0x80..=0xC1 | 0xF5..=0xFF) => {
            (start + length, "invalid start byte")
        }
        Some(length) => (start + length, "invalid continuation byte"),
    };
    if end - start == 1 {
        return Err(format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes[start]
        ));
    }
    Err(format!(
        "'utf-8' codec can't decode bytes in position {start}-{}: {reason}",
        end - 1
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // CPython 3.13, Objects/unicodeobject.c: unicode_splitlines_impl(self, keepends)
    fn splitlines_matches_cpython() {
        assert_eq!(
            splitlines("a\r\nb\rc\nd\u{2028}e\u{c}"),
            vec!["a", "b", "c", "d", "e"]
        );
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("\n"), vec![""]);
        assert_eq!(splitlines("x\n\ny"), vec!["x", "", "y"]);
    }

    #[test]
    // CPython 3.13, Objects/longobject.c: PyLong_FromUnicodeObject(u, base)
    fn int_from_str_matches_cpython() {
        assert_eq!(int_from_str(" 12 "), Some(12));
        assert_eq!(int_from_str("+1_000"), Some(1000));
        assert_eq!(int_from_str("-\u{663}"), Some(-3));
        assert_eq!(int_from_str("\u{85}7\u{a0}"), Some(7));
        assert_eq!(int_from_str("12\u{1c}"), None);
        for bad in ["", "1__0", "_1", "1_", "1.0", "0x10", "- 1"] {
            assert_eq!(int_from_str(bad), None, "{bad:?}");
        }
    }

    #[test]
    // CPython 3.13, Objects/unicodeobject.c: unicode_isspace_impl(self) and unicode_isalnum_impl(self)
    fn character_classes() {
        assert!(isspace('\u{1c}'));
        assert!(!isspace('\u{200b}'));
        assert_eq!(decimal_value('\u{ff19}'), Some(9));
        assert_eq!(decimal_value('a'), None);
        assert!(is_word('_') && is_word('\u{e9}') && !is_word('-'));
    }
}

// Optional Kani harness. CI does not run Kani.
#[cfg(kani)]
mod verification {
    use super::*;

    #[kani::proof]
    // CPython 3.13, Objects/unicodectype.c: _PyUnicode_ToDecimalDigit(ch)
    fn decimal_value_is_below_ten() {
        let code: u32 = kani::any();
        if let Some(c) = char::from_u32(code) {
            if let Some(digit) = decimal_value(c) {
                assert!(digit < 10);
            }
        }
    }
}
