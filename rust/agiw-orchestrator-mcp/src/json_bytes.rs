use crate::json::{self, Grammar, Parsed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Sig,
    Utf16,
    Utf16Be,
    Utf16Le,
    Utf32,
    Utf32Be,
    Utf32Le,
}

// CPython 3.13, Lib/json/__init__.py: def detect_encoding(b)
pub fn detect_encoding(b: &[u8]) -> Encoding {
    if b.starts_with(&[0, 0, 0xFE, 0xFF]) || b.starts_with(&[0xFF, 0xFE, 0, 0]) {
        return Encoding::Utf32;
    }
    if b.starts_with(&[0xFE, 0xFF]) || b.starts_with(&[0xFF, 0xFE]) {
        return Encoding::Utf16;
    }
    if b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Encoding::Utf8Sig;
    }
    if b.len() >= 4 {
        if b[0] == 0 {
            return if b[1] != 0 {
                Encoding::Utf16Be
            } else {
                Encoding::Utf32Be
            };
        }
        if b[1] == 0 {
            return if b[2] != 0 || b[3] != 0 {
                Encoding::Utf16Le
            } else {
                Encoding::Utf32Le
            };
        }
    } else if b.len() == 2 {
        if b[0] == 0 {
            return Encoding::Utf16Be;
        }
        if b[1] == 0 {
            return Encoding::Utf16Le;
        }
    }
    Encoding::Utf8
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_DecodeUTF8Stateful(s, size, errors, consumed) with errors="surrogatepass"
fn utf8(mut bytes: &[u8]) -> Option<String> {
    let mut text = String::new();
    loop {
        let error = match std::str::from_utf8(bytes) {
            Ok(rest) => {
                text.push_str(&json::text::from_utf8(rest));
                return Some(text);
            }
            Err(error) => error,
        };
        let (valid, invalid) = bytes.split_at(error.valid_up_to());
        text.push_str(&json::text::from_utf8(
            std::str::from_utf8(valid).expect("valid prefix"),
        ));
        let [0xed, high @ 0xa0..=0xbf, low @ 0x80..=0xbf, rest @ ..] = invalid else {
            return None;
        };
        json::text::push(
            &mut text,
            0xd000 | (u32::from(high & 63) << 6) | u32::from(low & 63),
        );
        bytes = rest;
    }
}

// CPython 3.13, Objects/unicodeobject.c: PyObject *PyUnicode_DecodeUTF16Stateful(const char *s, Py_ssize_t size, const char *errors, int *byteorder, Py_ssize_t *consumed) with errors="surrogatepass"
fn utf16(bytes: &[u8], big_endian: bool) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes.chunks(2).map(|pair| {
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    let mut text = String::new();
    for unit in char::decode_utf16(units) {
        let code = unit.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from);
        json::text::push(&mut text, code);
    }
    Some(text)
}

// CPython 3.13, Objects/unicodeobject.c: PyObject *PyUnicode_DecodeUTF32Stateful(const char *s, Py_ssize_t size, const char *errors, int *byteorder, Py_ssize_t *consumed) with errors="surrogatepass"
fn utf32(bytes: &[u8], big_endian: bool) -> Option<String> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut text = String::new();
    for quad in bytes.chunks(4) {
        let array = [quad[0], quad[1], quad[2], quad[3]];
        let code = if big_endian {
            u32::from_be_bytes(array)
        } else {
            u32::from_le_bytes(array)
        };
        if code > 0x10ffff {
            return None;
        }
        json::text::push(&mut text, code);
    }
    Some(text)
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...) with bytes input
pub(crate) fn decode(bytes: &[u8], grammar: Grammar) -> Result<json::Value, &'static str> {
    let text = match detect_encoding(bytes) {
        Encoding::Utf8 => utf8(bytes),
        Encoding::Utf8Sig => utf8(&bytes[3..]),
        Encoding::Utf16 => utf16(&bytes[2..], bytes[0] == 0xFE),
        Encoding::Utf16Be => utf16(bytes, true),
        Encoding::Utf16Le => utf16(bytes, false),
        Encoding::Utf32 => utf32(&bytes[4..], bytes[0] == 0),
        Encoding::Utf32Be => utf32(bytes, true),
        Encoding::Utf32Le => utf32(bytes, false),
    }
    .ok_or("UNICODEDECODEERROR")?;
    json::decode_text(&text, grammar)
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...) with bytes input
pub fn loads(bytes: &[u8], grammar: Grammar) -> Parsed {
    match decode(bytes, grammar) {
        Err("UNICODEDECODEERROR") => Parsed::Invalid,
        result => json::parsed(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def loads(s, *, object_pairs_hook=None, **kw)
    fn surrogatepass_keys_match_escaped_keys() {
        let bytes = b"{\"\\ud800\":1,\"\xed\xa0\x80\":2}";
        assert_eq!(loads(bytes, json::LOADS_UNIQUE), Parsed::Invalid);
        assert_eq!(
            loads(bytes, json::LOADS),
            json::loads(r#"{"\ud800":2}"#, json::LOADS)
        );
    }

    #[test]
    // CPython 3.13, Lib/json/__init__.py: def detect_encoding(b)
    fn decodes_every_detected_encoding() {
        let text = "{\"a\":\"\u{e9}\"}";
        let mut encodings: Vec<Vec<u8>> = vec![
            text.as_bytes().to_vec(),
            [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        ];
        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        encodings.push(be.clone());
        encodings.push(le.clone());
        encodings.push([&[0xFE, 0xFF][..], &be].concat());
        encodings.push([&[0xFF, 0xFE][..], &le].concat());
        let be32: Vec<u8> = text
            .chars()
            .flat_map(|c| (c as u32).to_be_bytes())
            .collect();
        let le32: Vec<u8> = text
            .chars()
            .flat_map(|c| (c as u32).to_le_bytes())
            .collect();
        encodings.push(be32.clone());
        encodings.push(le32.clone());
        encodings.push([&[0, 0, 0xFE, 0xFF][..], &be32].concat());
        encodings.push([&[0xFF, 0xFE, 0, 0][..], &le32].concat());
        for bytes in encodings {
            assert!(
                matches!(loads(&bytes, json::LOADS), Parsed::Value(_)),
                "{bytes:?}"
            );
        }
        assert_eq!(loads(b"\xff", json::LOADS), Parsed::Invalid);
    }
}
