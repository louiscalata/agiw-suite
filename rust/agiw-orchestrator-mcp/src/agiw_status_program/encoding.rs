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
        let setting = std::env::var("PYTHONIOENCODING").unwrap_or_default();
        let (name, errors) = setting.split_once(':').unwrap_or((&setting, ""));
        let normalized = name.to_ascii_lowercase().replace(['-', '_', ' '], "");
        let native = cfg!(target_endian = "big");
        let mut bom: &[u8] = &[];
        let codec = match normalized.as_str() {
            "" | "utf8" | "utf" | "u8" | "cp65001" => Codec::Utf8,
            "utf8sig" => {
                bom = b"\xef\xbb\xbf";
                Codec::Utf8
            }
            "utf16" | "u16" => {
                bom = if native { b"\xfe\xff" } else { b"\xff\xfe" };
                Codec::Utf16 { big: native }
            }
            "utf16le" => Codec::Utf16 { big: false },
            "utf16be" => Codec::Utf16 { big: true },
            "utf32" | "u32" => {
                bom = if native {
                    b"\0\0\xfe\xff"
                } else {
                    b"\xff\xfe\0\0"
                };
                Codec::Utf32 { big: native }
            }
            "utf32le" => Codec::Utf32 { big: false },
            "utf32be" => Codec::Utf32 { big: true },
            "ascii" | "usascii" | "646" => Codec::Single { limit: 128 },
            "latin1" | "latin" | "iso88591" | "8859" => Codec::Single { limit: 256 },
            _ => return Err(format!("LookupError: unknown encoding: {name}")),
        };
        let errors = match (name, errors) {
            ("", "") => "surrogateescape",
            (_, "") => "strict",
            (_, errors) => errors,
        };
        Ok(Self {
            codec,
            bom,
            errors: errors.into(),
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
        if matches!(self.codec, Codec::Utf8)
            && self.errors == "surrogateescape"
            && self.bom.is_empty()
        {
            return fsencode_with_message(text)
                .map(OsStringExt::into_vec)
                .map_err(|(_, message)| format!("UnicodeEncodeError: {message}"));
        }
        let mut bytes = self.bom.to_vec();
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
                "backslashreplace" | "xmlcharrefreplace" => {
                    let replacement = if self.errors == "backslashreplace" {
                        escape(point)
                    } else {
                        format!("&#{point};")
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
                "strict" | "surrogateescape" => {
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
        self.bom = &[];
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
                if let Some(c) = char::from_u32(point) {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        bytes.extend(if big {
                            unit.to_be_bytes()
                        } else {
                            unit.to_le_bytes()
                        });
                    }
                }
            }
            Codec::Utf8 => {
                if let Some(c) = char::from_u32(point) {
                    bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
        }
    }
}
