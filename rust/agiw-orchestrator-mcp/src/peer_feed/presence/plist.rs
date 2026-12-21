use super::MAX_FILE;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const VERSION: &str = "CFBundleShortVersionString";

mod markup;
mod xml;

// CPython 3.13, Lib/plistlib.py: def _read_ints(self, n, size)
fn integer(bytes: &[u8]) -> Option<usize> {
    bytes.first()?;
    bytes.iter().try_fold(0usize, |n, &byte| {
        n.checked_mul(256)?.checked_add(usize::from(byte))
    })
}

// CPython 3.13, Lib/plistlib.py: def _get_size(self, tokenL)
fn header(data: &[u8]) -> Option<(u8, usize, &[u8])> {
    let (&tag, mut rest) = data.split_first()?;
    let mut size = usize::from(tag & 15);
    if size == 15 {
        let (&width, bytes) = rest.split_first()?;
        let n = 1 << (width & 3);
        size = integer(bytes.get(..n)?)?;
        rest = bytes.get(n..)?;
    }
    Some((tag >> 4, size, rest))
}

// CPython 3.13, Lib/plistlib.py: def _read_object(self, ref)
fn binary_string(object: &[u8]) -> Option<String> {
    let (tag, n, bytes) = header(object)?;
    match tag {
        5 if bytes.get(..n)?.is_ascii() => String::from_utf8(bytes[..n].to_vec()).ok(),
        6 => {
            let units = bytes
                .get(..n.checked_mul(2)?)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|unit| u16::from_be_bytes(*unit));
            char::decode_utf16(units).collect::<Result<_, _>>().ok()
        }
        _ => None,
    }
}

// CPython 3.13, Lib/plistlib.py: def _read_object(self, ref)
fn children(object: &[u8], reference: usize) -> Option<(&[u8], usize)> {
    let (&tag, bytes) = object.split_first()?;
    match tag {
        0 | 8 | 9 | 15 | 0x10..=0x1f => {}
        0x22 => {
            bytes.get(..4)?;
        }
        0x23 => {
            bytes.get(..8)?;
        }
        0x33 => {
            let seconds = f64::from_be_bytes(bytes.get(..8)?.try_into().ok()?);
            if !(-63_113_904_000.0..252_423_993_600.0).contains(&seconds) {
                return None;
            }
        }
        0x40..=0x4f => {
            let (_, size, data) = header(object)?;
            data.get(..size)?;
        }
        0x50..=0x6f => {
            binary_string(object)?;
        }
        0x80..=0x8f => {
            let size = (1 + usize::from(tag & 15)).min(bytes.len());
            if bytes[..size.saturating_sub(8)].iter().any(|&b| b != 0) {
                return None;
            }
        }
        0xa0..=0xaf | 0xd0..=0xdf => {
            let (kind, n, refs) = header(object)?;
            let block = n.checked_mul(reference)?;
            let keys = if kind == 13 { block } else { 0 };
            return Some((refs.get(..block.checked_add(keys)?)?, keys));
        }
        _ => return None,
    }
    Some((&[], 0))
}

// CPython 3.13, Lib/plistlib.py: def parse(self, fp)
fn binary_version(data: &[u8]) -> Option<String> {
    let trailer = data.get(data.len().checked_sub(32)?..)?;
    let width = usize::from(trailer[6]);
    let reference = usize::from(trailer[7]);
    if width == 0 || reference == 0 {
        return None;
    }
    let objects = integer(&trailer[8..16])?;
    let root = integer(&trailer[16..24])?;
    let table = integer(&trailer[24..])?;
    let offsets = data.get(table..)?.get(..objects.checked_mul(width)?)?;
    let object = |index: usize| {
        let offset = integer(offsets.get(index.checked_mul(width)?..)?.get(..width)?)?;
        data.get(offset..)
    };
    let top = object(root)?;
    if top.first()? >> 4 != 13 {
        return None;
    }
    let (refs, block) = children(top, reference)?;
    let mut seen = vec![false; data.len()];
    *seen.get_mut(data.len() - top.len())? = true;
    let mut stack = vec![(refs, block)];
    while let Some((remaining, keys)) = stack.last_mut() {
        if remaining.is_empty() {
            stack.pop();
            continue;
        }
        let (next, tail) = remaining.split_at_checked(reference)?;
        *remaining = tail;
        let index = integer(next)?;
        let child = object(index)?;
        if *keys != 0 {
            *keys = keys.checked_sub(reference)?;
            if matches!(child.first()? >> 4, 10 | 13) {
                return None;
            }
        }
        if !std::mem::replace(seen.get_mut(data.len() - child.len())?, true) {
            let nested = children(child, reference)?;
            if !nested.0.is_empty() {
                if stack.len() >= 1000 {
                    return None;
                }
                stack.push(nested);
            }
        }
    }
    let (keys, values) = refs.split_at_checked(block)?;
    let mut version = None;
    for (key, value) in keys
        .chunks_exact(reference)
        .zip(values.chunks_exact(reference))
    {
        let key = object(integer(key)?)?;
        if matches!(key.first()? >> 4, 5 | 6)
            && header(key)?.1 == VERSION.len()
            && binary_string(key)? == VERSION
        {
            version = Some(integer(value)?);
        }
    }
    binary_string(object(version?)?)
}

// CPython 3.13, Lib/plistlib.py: def handle_data(self, data)
fn xml_text(raw: &str) -> Option<String> {
    let mut parts = raw.split('&');
    let mut value = parts.next()?.to_owned();
    for part in parts {
        let (name, tail) = part.split_once(';')?;
        value.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = name.strip_prefix('#')?;
                let (digits, radix) = number.strip_prefix('x').map_or((number, 10), |s| (s, 16));
                if !digits.chars().all(|c| c.is_digit(radix)) {
                    return None;
                }
                char::from_u32(u32::from_str_radix(digits, radix).ok()?)
                    .filter(markup::character)?
            }
        });
        value.push_str(tail);
    }
    Some(value)
}

// CPython 3.13, Lib/plistlib.py: def parse(self, fileobj)
fn xml_version(data: &[u8]) -> Option<String> {
    use crate::json_bytes::{self, Encoding};
    if !matches!(
        json_bytes::detect_encoding(data),
        Encoding::Utf8 | Encoding::Utf8Sig | Encoding::Utf16
    ) {
        return None;
    }
    let decoded = json_bytes::decode_unicode(data).ok()?;
    let mut xml = crate::json::text::utf8(&decoded).ok()?;
    if (!xml.starts_with("<?xml") && !xml.starts_with("<plist"))
        || !xml.chars().all(|c| markup::character(&c))
    {
        return None;
    }
    xml = markup::declaration(xml)?;
    let mut stack = Vec::new();
    let mut parser = xml::Parser::default();
    let mut finished = false;
    let mut doctype = false;
    while let Some((plain, rest)) = xml.split_once('<') {
        if plain.contains("]]>") || stack.is_empty() && !plain.trim_ascii().is_empty() {
            return None;
        }
        parser.content.push_str(&xml_text(plain)?);
        if let Some(comment) = rest.strip_prefix("!--") {
            xml = comment.split_once("--")?.1.strip_prefix('>')?;
            continue;
        }
        if let Some(cdata) = rest.strip_prefix("![CDATA[") {
            stack.last()?;
            let (part, tail) = cdata.split_once("]]>")?;
            parser.content.push_str(part);
            xml = tail;
            continue;
        }
        if let Some(instruction) = rest.strip_prefix('?') {
            xml = markup::instruction(instruction)?;
            continue;
        }
        if !finished && !doctype && stack.is_empty() && rest.starts_with("!DOCTYPE") {
            xml = markup::doctype(rest)?;
            doctype = true;
            continue;
        }
        if finished {
            return None;
        }
        let close = rest.starts_with('/');
        let (tag, empty, tail) = markup::element(rest)?;
        xml = tail;
        if !close {
            stack.push(tag);
            parser.begin(tag)?;
        }
        if close || empty {
            if stack.pop()? != tag {
                return None;
            }
            parser.end(tag)?;
            finished = stack.is_empty();
        }
    }
    if finished && xml.trim_ascii().is_empty() {
        parser.version
    } else {
        None
    }
}

// peer_feed.py: def app_version(here=None)
pub fn app_version(root: &Path) -> Option<String> {
    [root, root.parent().unwrap_or(root)]
        .into_iter()
        .find_map(|root| {
            let mut data = Vec::new();
            File::open(root.join("Info.plist"))
                .ok()?
                .take(MAX_FILE as u64)
                .read_to_end(&mut data)
                .ok()?;
            let value = if data.starts_with(b"bplist00") {
                binary_version(&data)
            } else {
                xml_version(&data)
            }?;
            ((1..=24).contains(&value.len())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b)))
            .then_some(value)
        })
}
