use super::VERSION;
use crate::{http_client, python_datetime, python_str};

#[derive(Default)]
pub(super) struct Parser {
    dictionaries: Vec<bool>,
    key: Option<String>,
    pub content: String,
    pub version: Option<String>,
}

impl Parser {
    // CPython 3.13, Lib/plistlib.py: def add_object(self, value)
    fn add(&mut self, text: Option<String>) -> Option<()> {
        match (self.dictionaries.last(), self.key.take()) {
            (Some(true), Some(key)) => {
                if self.dictionaries.len() == 1 && key == VERSION {
                    self.version = text;
                }
            }
            (Some(false), None) => {}
            (None, None) => self.version = None,
            _ => return None,
        }
        Some(())
    }

    // CPython 3.13, Lib/plistlib.py: def handle_begin_element(self, element, attrs)
    pub fn begin(&mut self, tag: &str) -> Option<()> {
        self.content.clear();
        if matches!(tag, "dict" | "array") {
            self.add(None)?;
            self.dictionaries.push(tag == "dict");
        }
        Some(())
    }

    // CPython 3.13, Lib/plistlib.py: def handle_end_element(self, element)
    pub fn end(&mut self, tag: &str) -> Option<()> {
        match tag {
            "dict" | "array" => {
                if tag == "dict" && self.key.as_ref().is_some_and(|key| !key.is_empty()) {
                    return None;
                }
                self.dictionaries.pop()?;
            }
            "key" => {
                if !*self.dictionaries.last()?
                    || self.key.as_ref().is_some_and(|key| !key.is_empty())
                {
                    return None;
                }
                self.key = Some(std::mem::take(&mut self.content));
            }
            "true" | "false" => self.add(None)?,
            "string" | "data" | "date" | "integer" | "real" => {
                let raw = std::mem::take(&mut self.content);
                match tag {
                    "string" => return self.add(Some(raw)),
                    "integer" if raw.starts_with("0x") || raw.starts_with("0X") => {
                        let ascii = python_str::transform_decimal_and_space_to_ascii(&raw);
                        http_client::int_from_hex_bytes(ascii.as_bytes())?;
                    }
                    "integer" => {
                        python_str::int_digits(&raw)?;
                    }
                    "real" => {
                        python_str::float_from_str(&raw)?;
                    }
                    "date" => {
                        let (stamp, _) = raw.split_once('Z')?;
                        let suffix = match stamp.len() {
                            10 => "T00:00:00Z",
                            13 => ":00:00Z",
                            16 => ":00Z",
                            19 => "Z",
                            _ => return None,
                        };
                        python_datetime::fromisoformat(&format!("{stamp}{suffix}"))?;
                    }
                    _ => validate_data(&raw)?,
                }
                self.add(None)?;
            }
            _ => {}
        }
        Some(())
    }
}

// CPython 3.13, Lib/plistlib.py: def _decode_base64(s)
fn validate_data(raw: &str) -> Option<()> {
    let mut position = 0;
    let mut padding = 0;
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/') {
            position = (position + 1) % 4;
            padding = 0;
        } else if byte == b'=' && position >= 2 {
            padding += 1;
            if position + padding == 4 {
                return Some(());
            }
        }
    }
    (position == 0).then_some(())
}
