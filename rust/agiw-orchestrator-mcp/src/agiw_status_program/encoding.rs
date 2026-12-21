mod codec_names;

use super::lookup;
use crate::json::PyStr;
use crate::python_str::fsencode_with_message;
use std::fs::File;
use std::io::Seek;
use std::os::unix::ffi::OsStringExt;

#[derive(Clone, Copy)]
enum Codec {
    Utf8,
    Utf16 { big: bool },
    Utf32 { big: bool },
    Single { limit: u32 },
}

#[derive(Clone)]
pub(super) struct Encoder {
    codec: Codec,
    bom: &'static [u8],
    errors: String,
}

// agiw_status.py: def main(argv=None)
fn escape(point: u32) -> String {
    match point {
        0..=255 => format!("\\x{point:02x}"),
        256..=65535 => format!("\\u{point:04x}"),
        _ => format!("\\U{point:08x}"),
    }
}

impl Encoder {
    // agiw_status.py: def main(argv=None)
    pub(super) fn from_env() -> Result<Self, String> {
        let setting = std::env::var_os("PYTHONIOENCODING").unwrap_or_default();
        let (name, handler) = lookup::setting(&setting)?;
        let normalized = lookup::search_function(if name.is_empty() { "utf_8" } else { name });
        let native = cfg!(target_endian = "big");
        let mut bom: &[u8] = &[];
        let codec = match normalized.as_str() {
            "utf_8" => Codec::Utf8,
            "utf_8_sig" => {
                bom = b"\xef\xbb\xbf";
                Codec::Utf8
            }
            "utf_16" => {
                bom = if native { b"\xfe\xff" } else { b"\xff\xfe" };
                Codec::Utf16 { big: native }
            }
            "utf_16_le" => Codec::Utf16 { big: false },
            "utf_16_be" => Codec::Utf16 { big: true },
            "utf_32" => {
                bom = if native {
                    b"\0\0\xfe\xff"
                } else {
                    b"\xff\xfe\0\0"
                };
                Codec::Utf32 { big: native }
            }
            "utf_32_le" => Codec::Utf32 { big: false },
            "utf_32_be" => Codec::Utf32 { big: true },
            "ascii" => Codec::Single { limit: 128 },
            "latin_1" => Codec::Single { limit: 256 },
            _ => {
                return Err(lookup::codec_error(&format!(
                    "LookupError: unknown encoding: {name}"
                )))
            }
        };
        Ok(Self {
            codec,
            bom,
            errors: lookup::errors(name, handler)?,
        })
    }

    // agiw_status.py: def main(argv=None)
    pub(super) fn for_stream(mut self, mut file: &File, stderr: bool) -> Self {
        if !self.bom.is_empty() {
            let position = file.stream_position();
            if !matches!(position, Ok(0))
                && (position.is_ok() || !matches!(self.codec, Codec::Utf8))
            {
                self.bom = &[];
            }
        }
        if stderr {
            self.errors = "backslashreplace".into();
        }
        self
    }

    // agiw_status.py: def main(argv=None)
    pub(super) fn encode(&mut self, text: &PyStr) -> Result<Vec<u8>, String> {
        let mut bytes = std::mem::take(&mut self.bom).to_vec();
        if matches!(self.codec, Codec::Utf8) && self.errors == "surrogateescape" {
            let encoded = fsencode_with_message(text)
                .map(OsStringExt::into_vec)
                .map_err(|(_, message)| format!("UnicodeEncodeError: {message}"))?;
            if bytes.is_empty() {
                return Ok(encoded);
            }
            bytes.extend(encoded);
            return Ok(bytes);
        }
        let mut points = text.codepoints().enumerate();
        while let Some((index, point)) = points.next() {
            let invalid = |p: u32| match self.codec {
                Codec::Single { limit } => p >= limit,
                _ => char::from_u32(p).is_none(),
            };
            if !invalid(point) {
                self.push(point, &mut bytes);
                continue;
            }
            match self.errors.as_str() {
                "ignore" => {}
                "replace" => self.push(63, &mut bytes),
                "backslashreplace" | "xmlcharrefreplace" | "namereplace" => {
                    let replacement = match self.errors.as_str() {
                        "namereplace" => codec_names::name(point)
                            .map_or_else(|| escape(point), |name| format!("\\N{{{name}}}")),
                        "xmlcharrefreplace" => format!("&#{point};"),
                        _ => escape(point),
                    };
                    for byte in replacement.bytes() {
                        self.push(byte.into(), &mut bytes);
                    }
                }
                "surrogateescape"
                    if matches!(self.codec, Codec::Single { .. })
                        && (0xdc80..=0xdcff).contains(&point) =>
                {
                    bytes.push(point as u8)
                }
                "surrogatepass" if !matches!(self.codec, Codec::Single { .. }) => {
                    self.push(point, &mut bytes);
                }
                "strict" | "surrogateescape" | "surrogatepass" => {
                    let (name, reason) = match self.codec {
                        Codec::Utf8 => ("utf-8", "surrogates not allowed"),
                        Codec::Utf16 { .. } => ("utf-16", "surrogates not allowed"),
                        Codec::Utf32 { .. } => ("utf-32", "surrogates not allowed"),
                        Codec::Single { limit: 128 } => ("ascii", "ordinal not in range(128)"),
                        Codec::Single { .. } => ("latin-1", "ordinal not in range(256)"),
                    };
                    let end = index + points.take_while(|&(_, p)| invalid(p)).count();
                    let which = if end == index {
                        format!("character '{}' in position {index}", escape(point))
                    } else {
                        format!("characters in position {index}-{end}")
                    };
                    return Err(format!(
                        "UnicodeEncodeError: '{name}' codec can't encode {which}: {reason}"
                    ));
                }
                other => return Err(format!("LookupError: unknown error handler name '{other}'")),
            }
        }
        Ok(bytes)
    }

    // agiw_status.py: def main(argv=None)
    fn push(&self, point: u32, bytes: &mut Vec<u8>) {
        match self.codec {
            Codec::Single { .. } => bytes.push(point as u8),
            Codec::Utf32 { big } => bytes.extend(if big {
                point.to_be_bytes()
            } else {
                point.to_le_bytes()
            }),
            Codec::Utf16 { big } => {
                let mut buffer = [point as u16, 0];
                let units = match char::from_u32(point) {
                    Some(c) => c.encode_utf16(&mut buffer),
                    None => &mut buffer[..1],
                };
                for unit in units {
                    bytes.extend(if big {
                        unit.to_be_bytes()
                    } else {
                        unit.to_le_bytes()
                    });
                }
            }
            Codec::Utf8 => {
                if let Some(c) = char::from_u32(point) {
                    bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                } else {
                    bytes.extend([
                        0xed,
                        0x80 | ((point >> 6) & 63) as u8,
                        0x80 | (point & 63) as u8,
                    ]);
                }
            }
        }
    }
}
