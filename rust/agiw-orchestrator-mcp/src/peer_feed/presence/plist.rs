use super::MAX_FILE;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const VERSION: &str = "CFBundleShortVersionString";

// CPython 3.13, Lib/plistlib.py: def _read_ints(self, n, size)
fn integer(bytes: &[u8]) -> Option<usize> {
    if !matches!(bytes.len(), 1 | 2 | 4 | 8) {
        return None;
    }
    let mut value = [0; 8];
    value[8 - bytes.len()..].copy_from_slice(bytes);
    usize::try_from(u64::from_be_bytes(value)).ok()
}

// CPython 3.13, Lib/plistlib.py: def _get_size(self, tokenL)
fn header(data: &[u8]) -> Option<(u8, usize, &[u8])> {
    let (&tag, mut rest) = data.split_first()?;
    let mut size = usize::from(tag & 15);
    if size == 15 {
        let (&width, bytes) = rest.split_first()?;
        if width >> 4 != 1 {
            return None;
        }
        let n = 1 << (width & 15);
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

// CPython 3.13, Lib/plistlib.py: def parse(self, fp)
fn binary_version(data: &[u8]) -> Option<String> {
    let (body, trailer) = data.split_at(data.len().checked_sub(32)?);
    let width = usize::from(trailer[6]);
    let reference = usize::from(trailer[7]);
    if !matches!(width, 1 | 2 | 4 | 8) || !matches!(reference, 1 | 2 | 4 | 8) {
        return None;
    }
    let objects = integer(&trailer[8..16])?;
    let root = integer(&trailer[16..24])?;
    let table = integer(&trailer[24..])?;
    let offsets = body.get(table..)?.get(..objects.checked_mul(width)?)?;
    let object = |index: usize| {
        let offset = integer(offsets.get(index.checked_mul(width)?..)?.get(..width)?)?;
        body.get(offset..table)
    };
    let (13, n, refs) = header(object(root)?)? else {
        return None;
    };
    let block = n.checked_mul(reference)?;
    let keys = refs.get(..block)?.chunks_exact(reference);
    let values = refs.get(block..)?.get(..block)?.chunks_exact(reference);
    let mut version = None;
    for (key, value) in keys.zip(values) {
        if binary_string(object(integer(key)?)?)? == VERSION {
            version = binary_string(object(integer(value)?)?);
        }
    }
    version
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
            _ if name.starts_with("#x") => {
                char::from_u32(u32::from_str_radix(&name[2..], 16).ok()?)?
            }
            _ => char::from_u32(name.strip_prefix('#')?.parse().ok()?)?,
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
    let source = crate::json::text::utf8(&decoded).ok()?;
    let mut xml = source.as_ref();
    if !xml.starts_with("<?xml") && !xml.starts_with("<plist") {
        return None;
    }
    let mut stack = Vec::new();
    let mut version = None;
    let mut key = None;
    let mut content = String::new();
    let mut finished = false;
    while let Some((plain, rest)) = xml.split_once('<') {
        if matches!(stack.last(), Some(&"key" | &"string")) {
            content.push_str(&xml_text(plain)?);
        } else if stack.is_empty() && !plain.trim().is_empty() {
            return None;
        }
        if let Some(comment) = rest.strip_prefix("!--") {
            xml = comment.split_once("-->")?.1;
            continue;
        }
        if let Some(cdata) = rest.strip_prefix("![CDATA[") {
            let (part, tail) = cdata.split_once("]]>")?;
            content.push_str(part);
            xml = tail;
            continue;
        }
        let (token, tail) = rest.split_once('>')?;
        xml = tail;
        if token.starts_with('?') || token.starts_with("!DOCTYPE") && !token.contains('[') {
            continue;
        }
        if finished || token.starts_with('!') {
            return None;
        }
        let close = token.starts_with('/');
        let empty = token.ends_with('/');
        let tag = token.trim_matches('/').split_ascii_whitespace().next()?;
        if !close {
            if stack.is_empty() && tag != "plist" || stack.as_slice() == ["plist"] && tag != "dict"
            {
                return None;
            }
            stack.push(tag);
            content.clear();
        }
        if close || empty {
            if stack.pop()? != tag {
                return None;
            }
            if stack.as_slice() == ["plist", "dict"] {
                if tag == "key" {
                    if key.is_some() {
                        return None;
                    }
                    key = Some(content == VERSION);
                } else if key.take()? {
                    version = (tag == "string").then(|| content.clone());
                }
            }
            finished = stack.is_empty();
        }
    }
    if finished && key.is_none() && xml.trim().is_empty() {
        version
    } else {
        None
    }
}

// peer_feed.py: def app_version(here=None)
pub fn app_version(here: Option<&Path>) -> Option<String> {
    let here = here.unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("repository root")
    });
    [here, here.parent().unwrap_or(here)]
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
