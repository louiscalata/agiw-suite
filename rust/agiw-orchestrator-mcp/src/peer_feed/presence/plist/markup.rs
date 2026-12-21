use super::xml_text;
use crate::json_bytes::{self, Encoding};
use std::borrow::Cow;
use std::collections::HashSet;

// CPython 3.13, Lib/plistlib.py: def handle_data(self, data)
pub(super) fn character(c: &char) -> bool {
    matches!(*c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..)
}

// CPython 3.13, Lib/plistlib.py: def handle_begin_element(self, element, attrs)
fn name(text: &str) -> Option<(&str, &str)> {
    let start = |c: char| c.is_alphabetic() || matches!(c, '_' | ':');
    if !start(text.chars().next()?) {
        return None;
    }
    let end = text
        .find(|c: char| {
            !start(c)
                && !c.is_numeric()
                && !matches!(c, '-' | '.' | '\u{b7}' | '\u{300}'..='\u{36f}')
        })
        .unwrap_or(text.len());
    text.split_at_checked(end)
}

// CPython 3.13, Lib/plistlib.py: def handle_begin_element(self, element, attrs)
fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    text.strip_prefix(quote)?.split_once(quote)
}

// CPython 3.13, Lib/plistlib.py: def handle_begin_element(self, element, attrs)
fn attribute(text: &str) -> Option<(&str, &str, &str)> {
    let (key, rest) = name(text)?;
    let (raw, tail) = quoted(
        rest.trim_ascii_start()
            .strip_prefix('=')?
            .trim_ascii_start(),
    )?;
    if raw.contains('<') {
        return None;
    }
    Some((key, raw, tail))
}

// CPython 3.13, Lib/plistlib.py: def parse(self, fileobj)
fn declaration(xml: &str) -> Option<(&str, Option<&str>)> {
    let Some(mut rest) = xml
        .strip_prefix("<?xml")
        .filter(|s| s.starts_with(char::is_whitespace))
    else {
        return Some((xml, None));
    };
    let mut stage = 0;
    let mut encoding = None;
    loop {
        let trimmed = rest.trim_ascii_start();
        if let Some(tail) = trimmed.strip_prefix("?>") {
            return (stage > 0).then_some((tail, encoding));
        }
        if trimmed == rest {
            return None;
        }
        let (key, raw, tail) = attribute(trimmed)?;
        stage = match (stage, key) {
            (0, "version")
                if raw.strip_prefix("1.").is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                }) =>
            {
                1
            }
            (1, "encoding") => {
                encoding = Some(raw);
                2
            }
            (1 | 2, "standalone") if matches!(raw, "yes" | "no") => 3,
            _ => return None,
        };
        rest = tail;
    }
}

// CPython 3.13, Lib/plistlib.py: def parse(self, fileobj)
pub(super) fn decode(data: &[u8]) -> Option<Cow<'_, str>> {
    let bytes = match json_bytes::detect_encoding(data) {
        Encoding::Utf8 => data,
        Encoding::Utf8Sig => data.get(3..)?,
        Encoding::Utf16 => {
            let xml = json_bytes::decode_unicode(data).ok()?.into_string().ok()?;
            if !xml.starts_with("<?xml") && !xml.starts_with("<plist") {
                return None;
            }
            let (body, encoding) = declaration(&xml)?;
            return encoding
                .is_none_or(|s| s.eq_ignore_ascii_case("utf-16"))
                .then(|| Cow::Owned(body.to_owned()));
        }
        _ => return None,
    };
    let (body, encoding) = if bytes.starts_with(b"<?xml") {
        let end = bytes.windows(2).position(|pair| pair == b"?>")? + 2;
        let (header, rest) = bytes.split_at_checked(end)?;
        let header = std::str::from_utf8(header).ok()?;
        if !header.chars().all(|c| character(&c)) {
            return None;
        }
        let (tail, encoding) = declaration(header)?;
        (if tail.is_empty() { rest } else { bytes }, encoding)
    } else if bytes.starts_with(b"<plist") {
        (bytes, None)
    } else {
        return None;
    };
    match encoding.map(str::to_ascii_lowercase).as_deref() {
        Some("iso-8859-1") => Some(Cow::Owned(crate::http::latin1(body))),
        Some("us-ascii") if !body.is_ascii() => None,
        None | Some("utf-8" | "us-ascii") => Some(Cow::Borrowed(std::str::from_utf8(body).ok()?)),
        _ => None,
    }
}

// CPython 3.13, Lib/plistlib.py: def parse(self, fileobj)
pub(super) fn instruction(text: &str) -> Option<&str> {
    let (target, rest) = name(text)?;
    if target.eq_ignore_ascii_case("xml")
        || !(rest.starts_with("?>") || rest.starts_with(char::is_whitespace))
    {
        return None;
    }
    Some(rest.split_once("?>")?.1)
}

// CPython 3.13, Lib/plistlib.py: def handle_entity_decl(self, entity_name, is_parameter_entity, value, base, system_id, public_id, notation_name)
pub(super) fn doctype(text: &str) -> Option<&str> {
    let space = [' ', '\t', '\r', '\n'];
    let root = text.strip_prefix("!DOCTYPE")?.strip_prefix(space)?;
    let (_, rest) = name(root.trim_ascii_start())?;
    let rest = rest.trim_ascii_start();
    let tail = if let Some(public) = rest.strip_prefix("PUBLIC") {
        let (_, system) = quoted(public.strip_prefix(space)?.trim_ascii_start())?;
        quoted(system.strip_prefix(space)?.trim_ascii_start())?.1
    } else if let Some(system) = rest.strip_prefix("SYSTEM") {
        quoted(system.strip_prefix(space)?.trim_ascii_start())?.1
    } else {
        rest
    };
    let mut tail = tail.trim_ascii_start();
    if let Some(subset) = tail.strip_prefix('[') {
        tail = subset
            .trim_ascii_start()
            .strip_prefix(']')?
            .trim_ascii_start();
    }
    tail.strip_prefix('>')
}

// CPython 3.13, Lib/plistlib.py: def handle_begin_element(self, element, attrs)
pub(super) fn element(text: &str) -> Option<(&str, bool, &str)> {
    if let Some(end) = text.strip_prefix('/') {
        let (tag, rest) = name(end)?;
        return Some((tag, false, rest.trim_ascii_start().strip_prefix('>')?));
    }
    let (tag, mut rest) = name(text)?;
    let mut names = HashSet::new();
    loop {
        let trimmed = rest.trim_ascii_start();
        if let Some(tail) = trimmed.strip_prefix('>') {
            return Some((tag, false, tail));
        }
        if let Some(tail) = trimmed.strip_prefix("/>") {
            return Some((tag, true, tail));
        }
        if trimmed == rest {
            return None;
        }
        let (key, raw, tail) = attribute(trimmed)?;
        if !names.insert(key) {
            return None;
        }
        xml_text(raw)?;
        rest = tail;
    }
}
