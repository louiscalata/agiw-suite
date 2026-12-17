use std::borrow::Cow;

const PREFIX: char = '\u{d7ff}';
const QUOTE: char = '\u{10f7ff}';

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_WriteChar(unicode, index, character)
pub(crate) fn push(text: &mut String, code: u32) {
    if let Some(c) = char::from_u32(code) {
        if c >= QUOTE && text.ends_with(PREFIX) {
            text.push(QUOTE);
        }
        text.push(c);
    } else {
        text.push(PREFIX);
        let selector = u32::from(QUOTE) + (code - u32::from(PREFIX));
        text.push(char::from_u32(selector).expect("surrogate selector"));
    }
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
pub fn from_utf8(s: &str) -> Cow<'_, str> {
    if !s.contains(PREFIX) {
        return Cow::Borrowed(s);
    }
    let mut text = String::with_capacity(s.len());
    for c in s.chars() {
        push(&mut text, c.into());
    }
    Cow::Owned(text)
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_ReadChar(unicode, index)
pub(super) fn unquote(c: char, next: Option<char>) -> Option<u32> {
    if c != PREFIX {
        return None;
    }
    let selector = next.filter(|q| *q >= QUOTE)?;
    Some(u32::from(PREFIX) + (u32::from(selector) - u32::from(QUOTE)))
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub(crate) fn split_first(text: &str) -> Option<(u32, &str)> {
    let mut chars = text.chars();
    let first = chars.next()?;
    if first == PREFIX {
        if let Some(code) = unquote(first, chars.clone().next()) {
            chars.next();
            return Some((code, chars.as_str()));
        }
    }
    Some((first.into(), chars.as_str()))
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub fn codepoints(mut text: &str) -> impl Iterator<Item = u32> + '_ {
    std::iter::from_fn(move || {
        let (code, rest) = split_first(text)?;
        text = rest;
        Some(code)
    })
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub fn characters(text: &str) -> impl Iterator<Item = String> + '_ {
    codepoints(text).map(|code| {
        let mut s = String::new();
        push(&mut s, code);
        s
    })
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
pub fn take(text: &str, n: usize) -> String {
    let mut out = String::new();
    for code in codepoints(text).take(n) {
        push(&mut out, code);
    }
    out
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8String(unicode)
pub fn utf8(text: &str) -> Result<Cow<'_, str>, &'static str> {
    utf8_with_message(text).map_err(|(code, _)| code)
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8String(unicode)
pub fn utf8_with_message(text: &str) -> Result<Cow<'_, str>, (&'static str, String)> {
    if !text.contains(PREFIX) {
        return Ok(Cow::Borrowed(text));
    }
    let mut result = String::new();
    let mut points = codepoints(text).enumerate();
    while let Some((start, code)) = points.next() {
        if let Some(c) = char::from_u32(code) {
            result.push(c);
            continue;
        }
        return Err(encode_error(start, code, points.map(|(_, c)| c)));
    }
    Ok(Cow::Owned(result))
}

// CPython 3.13, Objects/exceptions.c: UnicodeEncodeError_str(self)
pub(crate) fn encode_error(
    start: usize,
    code: u32,
    rest: impl Iterator<Item = u32>,
) -> (&'static str, String) {
    let end = start + rest.take_while(|c| char::from_u32(*c).is_none()).count();
    let which = if start == end {
        format!("character '\\u{code:04x}' in position {start}")
    } else {
        format!("characters in position {start}-{end}")
    };
    (
        "UNICODEENCODEERROR",
        format!("'utf-8' codec can't encode {which}: surrogates not allowed"),
    )
}
