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

// CPython 3.13, Objects/unicodeobject.c: PyObject *PyUnicode_DecodeUTF16Stateful(const char *s, Py_ssize_t size, const char *errors, int *byteorder, Py_ssize_t *consumed) with errors="surrogatepass"
fn utf16(bytes: &[u8], big_endian: bool) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes([pair[0], pair[1]])
            } else {
                u16::from_le_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    Some(
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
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
        match char::from_u32(code) {
            Some(c) => text.push(c),
            None if (0xD800..0xE000).contains(&code) => text.push(char::REPLACEMENT_CHARACTER),
            None => return None,
        }
    }
    Some(text)
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...) with bytes input
pub(crate) fn decode(bytes: &[u8]) -> Option<String> {
    match detect_encoding(bytes) {
        Encoding::Utf8 => String::from_utf8(bytes.to_vec()).ok(),
        Encoding::Utf8Sig => String::from_utf8(bytes[3..].to_vec()).ok(),
        Encoding::Utf16 => utf16(&bytes[2..], bytes[0] == 0xFE),
        Encoding::Utf16Be => utf16(bytes, true),
        Encoding::Utf16Le => utf16(bytes, false),
        Encoding::Utf32 => utf32(&bytes[4..], bytes[0] == 0),
        Encoding::Utf32Be => utf32(bytes, true),
        Encoding::Utf32Le => utf32(bytes, false),
    }
}

// CPython 3.13, Lib/json/__init__.py: def loads(s, ...) with bytes input
pub fn loads(bytes: &[u8], grammar: Grammar) -> Parsed {
    match decode(bytes) {
        Some(text) => json::loads(&text, grammar),
        None => Parsed::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
