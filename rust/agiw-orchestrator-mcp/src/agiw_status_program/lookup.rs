use crate::json::text::utf8_with_message;
use crate::python_str::fsdecode;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

// encodings/__init__.py: def normalize_encoding(encoding)
fn normalize_encoding(encoding: &str) -> String {
    let mut name = String::new();
    let mut punct = false;
    for byte in encoding.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'.' {
            if punct && !name.is_empty() {
                name.push('_');
            }
            name.push(byte.to_ascii_lowercase().into());
            punct = false;
        } else {
            punct = true;
        }
    }
    name
}

// encodings/__init__.py: def search_function(encoding)
fn alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "646" | "ansi_x3.4_1968" | "ansi_x3_4_1968" | "ansi_x3.4_1986" | "cp367" | "csascii"
        | "ibm367" | "iso646_us" | "iso_646.irv_1991" | "iso_ir_6" | "us" | "us_ascii" => "ascii",
        "8859" | "cp819" | "csisolatin1" | "ibm819" | "iso8859" | "iso8859_1" | "iso_8859_1"
        | "iso_8859_1_1987" | "iso_ir_100" | "l1" | "latin" | "latin1" => "latin_1",
        "u8" | "utf" | "utf8" | "utf8_ucs2" | "utf8_ucs4" | "cp65001" => "utf_8",
        "u16" | "utf16" => "utf_16",
        "unicodebigunmarked" | "utf_16be" => "utf_16_be",
        "unicodelittleunmarked" | "utf_16le" => "utf_16_le",
        "u32" | "utf32" => "utf_32",
        "utf_32be" => "utf_32_be",
        "utf_32le" => "utf_32_le",
        _ => return None,
    })
}

// encodings/__init__.py: def search_function(encoding)
pub(super) fn search_function(encoding: &str) -> String {
    let name = normalize_encoding(encoding);
    if let Some(module) = alias(&name).or_else(|| alias(&name.replace('.', "_"))) {
        return module.into();
    }
    name
}

// agiw_status.py: def main(argv=None)
pub(super) fn setting(input: &OsStr) -> Result<(&str, &[u8]), String> {
    let mut parts = input.as_bytes().splitn(2, |&b| b == b':');
    let name = std::str::from_utf8(parts.next().unwrap_or_default())
        .map_err(|_| codec_error("RuntimeError: cannot encode stdio_encoding"))?;
    Ok((name, parts.next().unwrap_or_default()))
}

// agiw_status.py: def main(argv=None)
pub(super) fn errors(name: &str, handler: &[u8]) -> Result<String, String> {
    if handler.is_empty() {
        return Ok(if name.is_empty() {
            "surrogateescape"
        } else {
            "strict"
        }
        .into());
    }
    let text = fsdecode(OsStr::from_bytes(handler));
    utf8_with_message(&text)
        .map(str::to_owned)
        .map_err(|(_, message)| format!("Fatal Python error: init_sys_streams: can't initialize sys standard streams\nPython runtime state: core initialized\nUnicodeEncodeError: {message}"))
}

// agiw_status.py: def main(argv=None)
pub(super) fn codec_error(message: &str) -> String {
    format!("Fatal Python error: init_stdio_encoding: failed to get the Python codec name of the stdio encoding\nPython runtime state: core initialized\n{message}")
}
