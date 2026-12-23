// CPython 3.13.18, Lib/tarfile.py, _proc_pax and _apply_pax_info.
use super::input::Input;
use super::policy::Policy;
use super::tar::{Member, Result, Sparse, BLOCK, INVALID};
use super::{decode, pax_record, trim_slashes, PyStr, Rc};
use crate::json::INT_MAX_STR_DIGITS;
use crate::py_int::PyInt;
use crate::python_str::{int_digits_unbounded, int_from_str, repr};
use std::io;

// Only keys affecting names, links, offsets and extractfile are needed.
// Python dict updates preserve insertion order (size vs GNU.sparse.size,
// path vs GNU.sparse.name), and copies share immutable string values.
#[derive(Clone, Default)]
pub(super) struct Pax(Vec<(String, Rc<PyStr>)>);

// Sparse numbers are needed only for Python rejection diagnostics and the
// text_of helper. Keep exact signed extents until the final seek. Large
// positive and negative lengths can cancel each other.
fn integer(value: &PyStr) -> Result<PyInt> {
    if let Some((negative, digits)) = value.as_str().and_then(int_digits_unbounded) {
        if digits.len() > INT_MAX_STR_DIGITS {
            return Err(io::Error::other(format!(
                "ValueError: Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
                digits.len()
            )).into());
        }
        return Ok(PyInt::from_digits(negative, &digits));
    }
    Err(invalid_integer(&repr(value)))
}

fn invalid_integer(literal: &str) -> super::tar::Error {
    io::Error::other(format!(
        "ValueError: invalid literal for int() with base 10: {literal:.200}"
    ))
    .into()
}

impl Pax {
    fn get(&self, key: &str) -> Option<&PyStr> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_ref())
    }

    fn insert(&mut self, key: &str, value: PyStr) {
        // Normalize once so every member inheriting a global path shares it.
        let mut value = Rc::new(value);
        if key == "path" {
            value = trim_slashes(value);
        }
        if let Some((_, slot)) = self.0.iter_mut().find(|(k, _)| k == key) {
            *slot = value;
        } else {
            self.0.push((key.to_owned(), value));
        }
    }

    // Return the PAX "size" separately: it sets the physical end even when
    // a later sparse key sets the logical size exposed by extractfile.
    pub fn apply(&self, member: &mut Member) -> Result<Option<i128>> {
        let mut stored = None;
        for (key, value) in &self.0 {
            match key.as_str() {
                "GNU.sparse.name" | "path" => member.name = value.clone(),
                "GNU.sparse.size" | "GNU.sparse.realsize" => {
                    // Member sizes are only compared with zero and addressable
                    // byte counts. Unlike sparse extents they are never summed.
                    integer(value)?;
                    member.size = value.as_str().and_then(int_from_str).unwrap_or(0);
                }
                "linkpath" => member.link = value.clone(),
                "size" => {
                    member.size = value.as_str().and_then(int_from_str).unwrap_or(0);
                    stored = Some(member.size);
                }
                _ => {}
            }
        }
        Ok(stored)
    }
}

pub(super) struct PaxHeader {
    offset: usize,
    local: Option<Pax>,
    // Sparse 0.0 uses all occurrences in this header, not the dictionary.
    offsets: Vec<Option<PyInt>>,
    lengths: Vec<Option<PyInt>>,
}

impl PaxHeader {
    pub fn parse(
        info: &Member,
        mut data: &[u8],
        global: &mut Pax,
        policy: &mut Policy,
    ) -> Result<Self> {
        let mut local = (info.kind != b'g').then(|| global.clone());
        let headers = local.as_mut().unwrap_or(global);
        let mut offsets = Vec::new();
        let mut lengths = Vec::new();
        while !data.is_empty() && data[0] != 0 {
            // _header_length_prefix_re = ([0-9]{1,20}) followed by a space.
            let digits = data
                .iter()
                .take(21)
                .take_while(|b| b.is_ascii_digit())
                .count();
            if !(1..=20).contains(&digits) || data.get(digits) != Some(&b' ') {
                return Err(INVALID);
            }
            let record = pax_record(&mut data).ok_or(INVALID)?;
            let equal = record.iter().position(|&b| b == b'=').ok_or(INVALID)?;
            if equal == 0 {
                return Err(INVALID);
            }
            // The shortest valid record is "5 x=\n". Both BINARY and the
            // default charset use UTF-8 with surrogateescape on this host.
            let value = &record[equal + 1..];
            policy.pax_key(&record[..equal]);
            let Ok(key) = std::str::from_utf8(&record[..equal]) else {
                continue;
            };
            match key {
                "path"
                | "linkpath"
                | "size"
                | "GNU.sparse.name"
                | "GNU.sparse.size"
                | "GNU.sparse.realsize"
                | "GNU.sparse.map"
                | "GNU.sparse.major"
                | "GNU.sparse.minor" => headers.insert(key, decode(value)),
                "GNU.sparse.offset" => offsets.push(integer(&decode(value)).ok()),
                "GNU.sparse.numbytes" => lengths.push(integer(&decode(value)).ok()),
                _ => {}
            }
        }
        Ok(Self {
            offset: info.offset,
            local,
            offsets,
            lengths,
        })
    }

    pub fn finish(
        self,
        member: &mut Member,
        global: &Pax,
        input: &mut Input,
        next: &mut usize,
    ) -> Result<()> {
        // A g header holds the live dictionary, including any nested updates.
        let headers = self.local.as_ref().unwrap_or(global);
        if let Some(map) = headers.get("GNU.sparse.map") {
            // _proc_gnusparse_01: validate even an unpaired final integer.
            let fields = map
                .split(',')
                .map(|s| integer(&s))
                .collect::<Result<Vec<_>>>()?;
            member.sparse = Some(
                fields
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .cloned()
                    .map(|[a, b]| (a, b))
                    .collect(),
            );
        } else if headers.get("GNU.sparse.size").is_some() {
            // _proc_gnusparse_00
            if self.offsets.contains(&None) || self.lengths.contains(&None) {
                return Err(INVALID);
            }
            member.sparse = Some(
                self.offsets
                    .into_iter()
                    .flatten()
                    .zip(self.lengths.into_iter().flatten())
                    .collect(),
            );
        } else if headers.get("GNU.sparse.major").is_some_and(|v| v == "1")
            && headers.get("GNU.sparse.minor").is_some_and(|v| v == "0")
        {
            member.sparse = Some(in_band(input)?);
            member.offset_data = input.pos;
        }
        if self.local.is_some() {
            if let Some(stored) = headers.apply(member)? {
                // Compute from the returned *inner* header before replacing it.
                *next = member.next_offset(stored)?;
            }
            member.offset = self.offset;
        }
        Ok(())
    }
}

// tarfile.py: def _proc_gnusparse_10(self, next, pax_headers, tarfile)
fn in_band(input: &mut Input) -> Result<Sparse> {
    let mut buf = input.read(BLOCK)?;
    let mut pos = 0;
    let mut number = |first: bool| -> Result<PyInt> {
        if !first && !buf[pos..].contains(&b'\n') {
            buf.drain(..pos);
            pos = 0;
            buf.extend(input.read(BLOCK)?);
        }
        let line = &buf[pos..];
        let end = line.iter().position(|&b| b == b'\n').ok_or_else(|| {
            io::Error::other("ValueError: not enough values to unpack (expected 2, got 1)")
        })?;
        pos += end + 1;
        let raw = &line[..end];
        if raw.is_ascii() {
            if let Ok(n) = integer(&decode(raw)) {
                return Ok(n);
            }
        }
        Err(invalid_integer(&super::bytes_repr(raw)))
    };
    let fields = number(true)?;
    let count = if fields.is_negative() {
        0
    } else {
        fields.lexeme().parse::<usize>().unwrap_or(usize::MAX)
    };
    let mut pairs = Vec::new();
    for _ in 0..count {
        pairs.push((number(false)?, number(false)?));
    }
    Ok(pairs)
}
