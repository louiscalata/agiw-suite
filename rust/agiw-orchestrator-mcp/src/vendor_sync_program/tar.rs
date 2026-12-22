mod sparse;

use super::archive_size;
use crate::inflate::{gzip_decompress, prefix};
use crate::json::{PyStr, Value};
use crate::python_str::{fsdecode, int_from_str, repr};
use crate::vendor_sync::{digest, path_parts, Error};
use sparse::Sparse;
use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAX_EXTRACTED_BYTES: usize = 64 * 1024 * 1024;
const BLOCK: usize = 512;
const TAR_LIMIT: usize = MAX_EXTRACTED_BYTES + 65_536 * (2 * BLOCK);
const INVALID: &str = "invalid header";

// tarfile.py: def next(self)
fn read_error(message: impl Into<String>) -> Error {
    Error {
        class: "ReadError",
        message: message.into(),
    }
}

// tarfile.py: def gzopen(cls, name, mode="r", fileobj=None, compresslevel=9, **kwargs)
fn decompress(data: &[u8]) -> Result<(Vec<u8>, Option<Error>), Error> {
    if !data.is_empty() && !data.starts_with(b"\x1f\x8b") {
        return Err(read_error("not a gzip file"));
    }
    let error = match gzip_decompress(data, TAR_LIMIT) {
        Ok(bytes) => return Ok((bytes, None)),
        Err(error) => error,
    };
    let failure = match error.as_str() {
        "output limit exceeded" => return Err(too_large()),
        "allocation failed" => {
            return Err(Error {
                class: "MemoryError",
                message: String::new(),
            })
        }
        "truncated stream" => Error {
            class: "EOFError",
            message: "Compressed file ended before the end-of-stream marker was reached".into(),
        },
        "invalid gzip header" | "incorrect gzip length" | "gzip crc mismatch" => {
            read_error("not a gzip file")
        }
        reason => {
            let detail = match reason {
                "bad stored length" => "invalid stored block lengths",
                "invalid distance" => "invalid distance too far back",
                "invalid distance symbol" => "invalid distance code",
                "invalid literal symbol" => "invalid literal/length code",
                "too many symbols" => "too many length or distance symbols",
                "invalid repeat" => "invalid bit length repeat",
                "missing end of block" => "invalid code -- missing end-of-block",
                "over-subscribed tree" | "incomplete tree" => "invalid code lengths set",
                other => other,
            };
            read_error(format!(
                "zlib error: Error -3 while decompressing data: {detail}"
            ))
        }
    };
    let bytes = prefix::gzip(data, TAR_LIMIT).ok_or_else(|| Error {
        class: "MemoryError",
        message: String::new(),
    })?;
    Ok((bytes, Some(failure)))
}

// tarfile.py: def nts(s, encoding, errors)
fn field(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == 0).next().unwrap_or_default()
}

// tarfile.py: def nti(s)
fn numeric(bytes: &[u8]) -> Result<i128, &'static str> {
    if let [sign @ (0x80 | 0xff), digits @ ..] = bytes {
        let start = if *sign == 0xff { -1i128 } else { 0 };
        return Ok(digits
            .iter()
            .fold(start, |n, &byte| (n << 8) | i128::from(byte)));
    }
    let raw = field(bytes);
    if !raw.is_ascii() {
        return Err(INVALID);
    }
    let text = std::str::from_utf8(raw).map_err(|_| INVALID)?.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let negative = text.starts_with('-');
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let prefixed = digits
        .strip_prefix("0o")
        .or_else(|| digits.strip_prefix("0O"));
    let digits = prefixed.unwrap_or(digits);
    if (prefixed.is_none() && digits.starts_with('_'))
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.bytes().all(|b| matches!(b, b'0'..=b'7' | b'_'))
    {
        return Err(INVALID);
    }
    let magnitude = i128::from_str_radix(&digits.replace('_', ""), 8).map_err(|_| INVALID)?;
    Ok(if negative { -magnitude } else { magnitude })
}

// tarfile.py: def calc_chksums(buf)
fn checksums(header: &[u8; 512]) -> (usize, isize) {
    let fields = header[..148].iter().chain(&header[156..]);
    let unsigned = 256 + fields.clone().map(|&b| b as usize).sum::<usize>();
    let signed = 256 + fields.map(|&b| b as i8 as isize).sum::<isize>();
    (unsigned, signed)
}

struct Header<'a> {
    kind: u8,
    name: &'a [u8],
    prefix: &'a [u8],
    mode: u32,
    size: i128,
}

// tarfile.py: def _frombuf(cls, buf, encoding, errors, *, dircheck=True)
fn header(buf: &[u8; BLOCK], dircheck: bool) -> Result<Header<'_>, &'static str> {
    let expected = numeric(&buf[148..156])?;
    let (unsigned, signed) = checksums(buf);
    if expected != unsigned as i128 && expected != signed as i128 {
        return Err("bad checksum");
    }
    let mode = numeric(&buf[100..108])? as u32;
    for bytes in [
        &buf[108..116],
        &buf[116..124],
        &buf[136..148],
        &buf[329..337],
        &buf[337..345],
    ] {
        numeric(bytes)?;
    }
    let size = numeric(&buf[124..136])?;
    let name = field(&buf[..100]);
    let kind = if dircheck && buf[156] == 0 && name.ends_with(b"/") {
        b'5'
    } else {
        buf[156]
    };
    Ok(Header {
        kind,
        name,
        prefix: field(&buf[345..500]),
        mode,
        size,
    })
}

// tarfile.py: def _proc_pax(self, tarfile)
fn pax_record<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let space = bytes.iter().position(|&b| b == b' ')?;
    let length = std::str::from_utf8(&bytes[..space])
        .ok()?
        .parse::<usize>()
        .ok()?;
    let record = bytes.get(space + 1..length)?.strip_suffix(b"\n")?;
    *bytes = &bytes[length..];
    Some(record)
}

#[derive(Clone, Copy, Default)]
struct Overrides<'a> {
    path: Option<&'a [u8]>,
    link: Option<&'a [u8]>,
    size: Option<i128>,
    size_keys: [&'a [u8]; 3],
    sparse: Option<Sparse<'a>>,
    logical: Option<i128>,
}

impl<'a> Overrides<'a> {
    // tarfile.py: def _proc_pax(self, tarfile)
    fn apply(&mut self, mut bytes: &'a [u8]) -> Result<(), &'static str> {
        let records = bytes;
        let (mut major, mut minor) = (false, false);
        while let Some(&first) = bytes.first() {
            if first == 0 {
                break;
            }
            let digits = bytes
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .take(21)
                .count();
            if !(1..=20).contains(&digits) || bytes.get(digits) != Some(&b' ') {
                return Err(INVALID);
            }
            let record = pax_record(&mut bytes).ok_or(INVALID)?;
            let equal = record.iter().position(|&b| b == b'=').ok_or(INVALID)?;
            let value = &record[equal + 1..];
            match &record[..equal] {
                b"" => return Err(INVALID),
                b"path" => self.path = Some(trim_slashes(value)),
                b"linkpath" => self.link = Some(value),
                b"GNU.sparse.name" => self.path = Some(value),
                key @ (b"size" | b"GNU.sparse.size" | b"GNU.sparse.realsize") => {
                    let number = std::str::from_utf8(value).ok().and_then(int_from_str);
                    let size = if key == b"size" {
                        let n = number.unwrap_or(0);
                        self.size = Some(n);
                        n
                    } else {
                        if key == b"GNU.sparse.size" {
                            self.sparse.get_or_insert(Sparse::Records(records));
                        }
                        number.ok_or(INVALID)?
                    };
                    if !self.size_keys.contains(&key) {
                        self.size_keys.rotate_right(1);
                        self.size_keys[0] = key;
                    }
                    if self.size_keys[0] == key {
                        self.logical = Some(size);
                    }
                }
                b"GNU.sparse.map" => self.sparse = Some(Sparse::Map(value)),
                b"GNU.sparse.major" => major = value == b"1",
                b"GNU.sparse.minor" => minor = value == b"0",
                _ => {}
            }
        }
        if major && minor {
            self.sparse.get_or_insert(Sparse::InBand);
        }
        Ok(())
    }
}

// tarfile.py: def _proc_builtin(self, tarfile)
fn trim_slashes(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_suffix(b"/") {
        bytes = rest;
    }
    bytes
}

pub(crate) struct Member<'a> {
    pub(crate) name: PyStr,
    pub(crate) link: PyStr,
    pub(crate) kind: u8,
    data: &'a [u8],
    mode: u32,
    size: i128,
    stored: i128,
    sparse: Option<Sparse<'a>>,
}

struct Archive<'a> {
    rest: &'a [u8],
    global: Overrides<'a>,
    failure: Option<Error>,
    first: bool,
}

impl<'a> Archive<'a> {
    // tarfile.py: def __init__(self, name=None, mode="r", fileobj=None, **kwargs)
    fn new(rest: &'a [u8], failure: Option<Error>) -> Self {
        Self {
            rest,
            global: Overrides::default(),
            failure,
            first: true,
        }
    }

    // tarfile.py: def next(self)
    fn short(&self) -> Error {
        self.failure
            .clone()
            .unwrap_or_else(|| read_error("unexpected end of data"))
    }

    // tarfile.py: def next(self)
    fn invalid(&self, message: &str, pending: bool) -> Result<Option<Member<'a>>, Error> {
        if pending || (self.first && message != "end of file header") {
            Err(read_error(message))
        } else {
            Ok(None)
        }
    }

    // tarfile.py: def _proc_member(self, tarfile)
    fn next(&mut self) -> Result<Option<Member<'a>>, Error> {
        let mut local = Overrides::default();
        let mut pending = false;
        loop {
            let Some((buf, rest)) = self.rest.split_first_chunk::<BLOCK>() else {
                if let Some(error) = self.failure.take() {
                    return Err(error);
                }
                let message = match (self.rest.is_empty(), pending) {
                    (true, true) => "empty header",
                    (true, false) => "empty file",
                    _ => "truncated header",
                };
                return self.invalid(message, pending);
            };
            if buf.iter().all(|&b| b == 0) {
                return self.invalid("end of file header", pending);
            }
            let h = match header(buf, !pending) {
                Ok(h) => h,
                Err(message) => return self.invalid(message, pending),
            };
            if h.size < 0 && !matches!(h.kind, b'1'..=b'6') {
                return self.invalid("invalid offset", pending);
            }
            self.rest = rest;
            if matches!(h.kind, b'L' | b'K' | b'g' | b'x' | b'X') {
                let size = usize::try_from(h.size)
                    .ok()
                    .and_then(|n| n.checked_next_multiple_of(BLOCK))
                    .unwrap_or(usize::MAX);
                if size > rest.len() && self.failure.is_some() {
                    return Err(self.short());
                }
                let (body, tail) = rest.split_at(size.min(rest.len()));
                self.rest = tail;
                let mut ext = self.global;
                match h.kind {
                    b'L' => {
                        let name = field(body);
                        local.path.get_or_insert(name);
                    }
                    b'K' => {
                        local.link.get_or_insert(field(body));
                    }
                    _ => {
                        if let Err(message) = ext.apply(body) {
                            return self.invalid(message, pending);
                        }
                        if h.kind == b'g' {
                            self.global = ext;
                        } else {
                            local.path = local.path.or(ext.path);
                            local.link = local.link.or(ext.link);
                            local.size = local.size.or(ext.size);
                            local.sparse = local.sparse.or(ext.sparse);
                            local.logical = local.logical.or(ext.logical);
                        }
                    }
                }
                pending = true;
                continue;
            }
            if local.size.is_some_and(|size| size < 0) && !matches!(h.kind, b'1'..=b'6') {
                return self.invalid("invalid offset", false);
            }
            if h.kind == b'S' {
                let logical = match numeric(&buf[483..495]) {
                    Ok(n) => n,
                    Err(message) => return self.invalid(message, pending),
                };
                let mut extended = buf[482] != 0;
                while extended {
                    let (block, tail) = self
                        .rest
                        .split_first_chunk::<BLOCK>()
                        .ok_or_else(|| self.short())?;
                    extended = block[504] != 0;
                    self.rest = tail;
                }
                local.logical = Some(logical);
                local.sparse = Some(Sparse::Gnu(buf, &rest[..rest.len() - self.rest.len()]));
            }
            self.first = false;
            let name = if let Some(path) = local.path.or(self.global.path) {
                let path = if h.kind == b'5' {
                    path.strip_suffix(b"/").unwrap_or(path)
                } else {
                    path
                };
                fsdecode(OsStr::from_bytes(path))
            } else {
                let mut name = PyStr::new();
                if h.kind != b'S' && !h.prefix.is_empty() {
                    name = fsdecode(OsStr::from_bytes(h.prefix));
                    name.push('/');
                }
                let path = if h.kind == b'5' {
                    trim_slashes(h.name)
                } else {
                    h.name
                };
                name.append(&fsdecode(OsStr::from_bytes(path)));
                name
            };
            let sparse = local.sparse.or(self.global.sparse);
            if let Some(Sparse::Map(map)) = sparse {
                for field in map.split(|&b| b == b',') {
                    if std::str::from_utf8(field)
                        .ok()
                        .and_then(int_from_str)
                        .is_none()
                    {
                        let value = fsdecode(OsStr::from_bytes(field));
                        return Err(Error::value(format!(
                            "invalid literal for int() with base 10: {}",
                            repr(&value)
                        )));
                    }
                }
            }
            let link = local
                .link
                .or(self.global.link)
                .unwrap_or_else(|| field(&buf[157..257]));
            return Ok(Some(Member {
                name,
                link: fsdecode(OsStr::from_bytes(link)),
                data: self.rest,
                kind: h.kind,
                mode: h.mode,
                size: local.logical.or(self.global.logical).unwrap_or(h.size),
                stored: local.size.unwrap_or(h.size),
                sparse,
            }));
        }
    }

    // vendor-sync.py: def unpack(data, stage, manifest)
    fn write(&mut self, member: &Member<'_>, target: &Path, size: usize) -> Result<(), Error> {
        let io = |e| Error::io(e, target);
        let mut file = File::create_new(target).map_err(io)?;
        let expanded = member
            .sparse
            .map(|map| map.expand(size, self.rest))
            .transpose()?;
        let source = expanded.as_deref().unwrap_or(self.rest);
        let mut written = 0;
        while written < size {
            let end = size.min(written + 1024 * 1024);
            let chunk = source.get(written..end).ok_or_else(|| self.short())?;
            file.write_all(chunk).map_err(io)?;
            written = end;
        }
        let execute = member.mode & 0o111;
        if execute != 0 {
            let mode = file.metadata().map_err(io)?.permissions().mode();
            file.set_permissions(fs::Permissions::from_mode((mode & 0o7777) | execute))
                .map_err(io)?;
        }
        self.advance(member)
    }

    // tarfile.py: def next(self)
    fn advance(&mut self, member: &Member<'_>) -> Result<(), Error> {
        if matches!(member.kind, b'1'..=b'6') {
            return Ok(());
        }
        self.rest = usize::try_from(member.stored)
            .ok()
            .and_then(|n| n.checked_next_multiple_of(BLOCK))
            .and_then(|padded| self.rest.get(padded..))
            .ok_or_else(|| self.short())?;
        Ok(())
    }
}

impl Member<'_> {
    // tarfile.py: def read(self, size=None)
    pub(crate) fn read(&self) -> Result<Cow<'_, [u8]>, Error> {
        let size = usize::try_from(self.size).map_err(|_| read_error("invalid offset"))?;
        if let Some(map) = self.sparse {
            if size > TAR_LIMIT {
                return Err(read_error("tar member too large"));
            }
            return map.expand(size, self.data).map(Cow::Owned);
        }
        self.data
            .get(..size)
            .map(Cow::Borrowed)
            .ok_or_else(|| read_error("unexpected end of data"))
    }
}

// tarfile.py: def getmembers(self)
pub(crate) fn members<'a>(
    raw: &'a [u8],
    inflated: &'a mut Vec<u8>,
) -> Result<Vec<Member<'a>>, Error> {
    let mut archive = Archive::new(raw, None);
    let mut gzip_error = "not a gzip file".to_owned();
    let mut compressed = raw.starts_with(b"\x1f\x8b");
    if compressed {
        let (bytes, failure) = decompress(raw)?;
        *inflated = bytes;
        archive = Archive::new(inflated, failure);
    }
    let mut entries = Vec::new();
    loop {
        let member = match archive.next() {
            Ok(Some(member)) => member,
            Ok(None) => return Ok(entries),
            Err(error) if archive.first && error.class == "ReadError" => {
                if compressed {
                    compressed = false;
                    gzip_error = error.message;
                    archive = Archive::new(raw, None);
                    continue;
                }
                return Err(read_error(format!(
                    "file could not be opened successfully:\n\
                     - method gz: ReadError({})\n\
                     - method bz2: ReadError('not a bzip2 file')\n\
                     - method xz: ReadError('not an lzma file')\n\
                     - method tar: ReadError({})",
                    repr(&gzip_error),
                    repr(&error.message)
                )));
            }
            Err(error) => return Err(error),
        };
        archive.advance(&member)?;
        entries.push(member);
    }
}

// vendor-sync.py: def unpack(data, stage, manifest)
fn too_large() -> Error {
    Error::value(format!(
        "Extracted package exceeds {MAX_EXTRACTED_BYTES} bytes"
    ))
}

// vendor-sync.py: def unpack(data, stage, manifest)
pub fn unpack(data: &[u8], stage: &Path, manifest: &Value) -> Result<(), Error> {
    if data.len() as u64 != archive_size(manifest)?
        || manifest.get("archive_sha256").and_then(Value::as_str) != Some(&digest(data))
    {
        return Err(Error::value("Archive size or SHA-256 mismatch"));
    }
    let (bytes, failure) = decompress(data)?;
    let mut archive = Archive::new(&bytes, failure);
    let mut budget = MAX_EXTRACTED_BYTES;
    while let Some(member) = archive.next()? {
        let mut parts = path_parts(&member.name)?;
        let directory = member.kind == b'5';
        if parts.next() != Some("package")
            || !(directory
                || (parts.next().is_some() && matches!(member.kind, 0 | b'0' | b'7' | b'S')))
        {
            return Err(Error::value(format!(
                "Unexpected archive entry: {}",
                repr(&member.name)
            )));
        }
        let name = member.name.as_str().unwrap_or_default();
        let target = stage.join(name);
        if directory {
            fs::create_dir_all(&target).map_err(|e| Error::io(e, &target))?;
            continue;
        }
        let relative = name.strip_prefix("package/").unwrap_or_default();
        if !manifest
            .get("files")
            .is_some_and(|files| files.contains_key(relative))
        {
            return Err(Error::value(format!(
                "Unexpected archive file: {}",
                repr(&member.name)
            )));
        }
        let size = usize::try_from(member.size).map_err(|_| too_large())?;
        budget = budget.checked_sub(size).ok_or_else(too_large)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io(e, parent))?;
        }
        archive.write(&member, &target, size)?;
    }
    Ok(())
}
