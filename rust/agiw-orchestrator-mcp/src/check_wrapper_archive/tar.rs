// CPython 3.13.18, Lib/tarfile.py, read path used by check-wrapper-archive.py.
// Keep the header offset, data offset and TarFile.offset distinct. In
// particular a local PAX size can put the next read *inside* this header chain.
use super::input::{self, Input};
use super::pax::{Pax, PaxHeader};
use super::policy::Policy;
use super::Compression;
use super::{checksums, decode, field, trim_slashes, PyStr, Rc};
use crate::py_int::PyInt;
use crate::python_str;
use std::io;

pub(super) const BLOCK: usize = 512;
// Only used to preserve the existing RecursionError diagnostic for very
// deep chains. The release policy has already refused these at header five.
const DIAGNOSTIC_DEPTH: usize = 329;

pub(super) enum Error {
    Header(&'static str),
    Fatal(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Fatal(error)
    }
}

pub(super) type Result<T> = std::result::Result<T, Error>;
pub(super) const INVALID: Error = Error::Header("invalid header");
pub(super) type Sparse = Vec<(PyInt, PyInt)>;

// tarfile.py: def nti(s)
fn nti(bytes: &[u8]) -> Result<i128> {
    if bytes.is_empty() {
        // A truncated GNU sparse continuation can end between fields.
        return Err(io::Error::other("IndexError: index out of range").into());
    }
    if let [sign @ (0x80 | 0xff), digits @ ..] = bytes {
        let initial = if *sign == 0xff { -1i128 } else { 0 };
        return Ok(digits
            .iter()
            .fold(initial, |n, &b| (n << 8) | i128::from(b)));
    }
    let raw = field(bytes);
    if !raw.is_ascii() {
        return Err(INVALID);
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| INVALID)?
        .trim_matches(|c: char| c.is_ascii_whitespace() || matches!(c, '\x0b' | '\x1c'..='\x1f'));
    if text.is_empty() {
        return Ok(0);
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let octal = digits
        .strip_prefix("0o")
        .or_else(|| digits.strip_prefix("0O"));
    if octal.is_none() && digits.starts_with('_') {
        return Err(INVALID);
    }
    let digits = octal.unwrap_or(digits);
    if digits.ends_with('_')
        || digits.contains("__")
        || !digits.bytes().all(|b| matches!(b, b'0'..=b'7' | b'_'))
    {
        return Err(INVALID);
    }
    let n = i128::from_str_radix(&digits.replace('_', ""), 8).map_err(|_| INVALID)?;
    Ok(if text.starts_with('-') { -n } else { n })
}

// tarfile.py: def _block(self, count)
fn block(count: i128) -> Result<usize> {
    if count < 0 {
        return Err(Error::Header("invalid offset"));
    }
    // A declared length beyond addressable memory still permits a short
    // _safe_read. Seeking there is checked separately in next().
    Ok(usize::try_from(count)
        .ok()
        .and_then(|n| n.checked_next_multiple_of(BLOCK))
        .unwrap_or(usize::MAX))
}

pub(super) struct Member {
    pub name: Rc<PyStr>,
    pub kind: u8,
    pub link: Rc<PyStr>,
    pub offset: usize,
    pub offset_data: usize,
    pub size: i128,
    pub sparse: Option<Sparse>,
}

impl Member {
    // tarfile.py: def _frombuf(cls, buf, encoding, errors, *, dircheck=True)
    fn frombuf(buf: &[u8], offset: usize, dircheck: bool) -> Result<Self> {
        if buf.is_empty() {
            return Err(Error::Header("empty header"));
        }
        let buf: &[u8; BLOCK] = buf
            .try_into()
            .map_err(|_| Error::Header("truncated header"))?;
        if buf.iter().all(|&b| b == 0) {
            return Err(Error::Header("end of file header"));
        }
        let sum = nti(&buf[148..156])?;
        let (unsigned, signed) = checksums(buf);
        if sum != unsigned as i128 && sum != signed as i128 {
            return Err(Error::Header("bad checksum"));
        }
        // These fields don't reach the checker, but nti can reject any of them.
        for range in [100..108, 108..116, 116..124, 136..148, 329..337, 337..345] {
            nti(&buf[range])?;
        }
        let size = nti(&buf[124..136])?;
        let mut name = field(&buf[..100]);
        let mut kind = buf[156];
        if dircheck && kind == 0 && name.ends_with(b"/") {
            kind = b'5';
        }
        if kind == b'5' {
            while let Some(rest) = name.strip_suffix(b"/") {
                name = rest;
            }
        }
        let prefix = field(&buf[345..500]);
        let mut name = decode(name);
        if !prefix.is_empty() && !matches!(kind, b'L' | b'K' | b'S') {
            name = decode(prefix) + "/" + &name;
        }
        Ok(Self {
            name: Rc::new(name),
            link: Rc::new(decode(field(&buf[157..257]))),
            kind,
            size,
            offset,
            offset_data: offset + BLOCK,
            sparse: None,
        })
    }

    // _proc_builtin and _proc_pax skip data for regular and unknown types.
    pub fn next_offset(&self, size: i128) -> Result<usize> {
        let mut offset = self.offset + BLOCK;
        if !matches!(self.kind, b'1'..=b'6') {
            offset = offset.saturating_add(block(size)?);
        }
        Ok(offset)
    }

    // tarfile.py: def _proc_sparse(self, tarfile)
    fn proc_sparse(&mut self, buf: &[u8], input: &mut Input, next: &mut usize) -> Result<()> {
        let mut sparse = Vec::new();
        for pair in buf[386..482].as_chunks::<24>().0 {
            sparse.push((
                PyInt::from_i128(nti(&pair[..12])?),
                PyInt::from_i128(nti(&pair[12..])?),
            ));
        }
        let origsize = nti(&buf[483..495])?;
        let mut extended = buf[482] != 0;
        while extended {
            let buf = input.read(BLOCK)?;
            for pair in buf[..buf.len().min(504)].chunks(24) {
                let (start, count) = pair.split_at(pair.len().min(12));
                let offset = nti(start)?;
                let length = nti(count)?;
                if offset != 0 && length != 0 {
                    sparse.push((PyInt::from_i128(offset), PyInt::from_i128(length)));
                }
            }
            extended = *buf
                .get(504)
                .ok_or_else(|| io::Error::other("IndexError: index out of range"))?
                != 0;
        }
        self.sparse = Some(sparse);
        self.offset_data = input.pos;
        *next = input.pos.saturating_add(block(self.size)?);
        self.size = origsize;
        Ok(())
    }
}

enum Extension {
    Gnu {
        offset: usize,
        kind: u8,
        value: Rc<PyStr>,
    },
    Pax(PaxHeader),
}

#[derive(Default)]
struct TarFile {
    offset: usize,
    global: Pax,
    policy: Policy,
}

impl TarFile {
    // tarfile.py: _fromtarfile and _proc_member. Each saved frame is the part
    // of _proc_gnulong or _proc_pax that runs AFTER the next header returns.
    fn fromtarfile(&mut self, input: &mut Input, stack: &mut Vec<Extension>) -> Result<Member> {
        let mut member = loop {
            let offset = input.pos;
            let buf = input.read(BLOCK)?;
            let mut info = Member::frombuf(&buf, offset, stack.is_empty())?;
            // Inspect the physical flag before GNU/PAX overrides and V7
            // directory inference can obscure the original header type.
            self.policy.header(buf[156], stack.len());
            match info.kind {
                b'L' | b'K' | b'x' | b'g' | b'X' => {
                    if stack.len() == DIAGNOSTIC_DEPTH {
                        return Err(io::Error::other(
                            "RecursionError: maximum recursion depth exceeded",
                        )
                        .into());
                    }
                    let data = input.read(block(info.size)?)?;
                    stack.push(match info.kind {
                        b'L' | b'K' => Extension::Gnu {
                            offset,
                            kind: info.kind,
                            value: Rc::new(decode(field(&data))),
                        },
                        _ => Extension::Pax(PaxHeader::parse(
                            &info,
                            &data,
                            &mut self.global,
                            &mut self.policy,
                        )?),
                    });
                }
                b'S' => {
                    info.proc_sparse(&buf, input, &mut self.offset)?;
                    break info;
                }
                _ => {
                    // _proc_builtin computes the physical end before globals.
                    self.offset = info.next_offset(info.size)?;
                    self.global.apply(&mut info)?;
                    if info.kind == b'5' {
                        info.name = trim_slashes(info.name);
                    }
                    break info;
                }
            }
        };
        // First local value in stream order wins, including an empty L or K.
        while let Some(frame) = stack.pop() {
            match frame {
                Extension::Gnu {
                    offset,
                    kind,
                    value,
                } => {
                    member.offset = offset;
                    if kind == b'L' {
                        member.name = value;
                    } else {
                        member.link = value;
                    }
                    if member.kind == b'5' && member.name.ends_with("/") {
                        member.name = Rc::new(member.name.slice(0, member.name.len() - 1));
                    }
                }
                Extension::Pax(pax) => {
                    pax.finish(&mut member, &self.global, input, &mut self.offset)?
                }
            }
        }
        Ok(member)
    }

    // tarfile.py: def next(self), with ignore_zeros=False.
    fn next(&mut self, input: &mut Input) -> Result<Option<Member>> {
        if self.offset != input.pos {
            if self.offset == 0 {
                return Ok(None);
            }
            if self.offset - 1 > isize::MAX as usize {
                return Err(io::Error::other(if input.compressed() {
                    "ValueError: cannot fit 'int' into an offset-sized integer"
                } else {
                    "OverflowError: Python int too large to convert to C ssize_t"
                })
                .into());
            }
            input.seek(self.offset)?;
        }
        let mut stack = Vec::new();
        match self.fromtarfile(input, &mut stack) {
            Ok(member) => Ok(Some(member)),
            // A HeaderError inside any outstanding frame is a
            // SubsequentHeaderError. Never swallow it as a trailing header.
            Err(Error::Header(reason)) if !stack.is_empty() => Err(Error::Header(reason)),
            Err(Error::Header("end of file header")) => Ok(None),
            Err(Error::Header(_)) if self.offset != 0 => Ok(None),
            Err(Error::Header("empty header")) => Err(Error::Header("empty file")),
            Err(error) => Err(error),
        }
    }
}

// tarfile.py: TarFile.open("r:*") probes the first member before committing
// to a format. A later ReadError is reported directly, without this summary.
pub(super) fn members(bytes: &[u8]) -> io::Result<(Vec<Member>, Compression, Policy)> {
    std::thread::scope(|scope| {
        let mut gz = if bytes.is_empty() {
            "empty file"
        } else {
            "not a gzip file"
        }
        .to_owned();
        let mut bz = "not a bzip2 file";
        let mut xz = "not an lzma file";
        let probe = Compression::probe(bytes)?;
        let formats = probe.into_iter().chain([Compression::Plain]);
        for format in formats {
            let mut input = Input::new(scope, bytes, format)?;
            let mut tar = TarFile::default();
            let mut entries = Vec::new();
            loop {
                match tar.next(&mut input) {
                    Ok(Some(member)) => entries.push(member),
                    Ok(None) => {
                        // A fallback can explain a Python rejection, but it
                        // cannot erase the original compression signature.
                        tar.policy.compression_error = match probe {
                            Some(Compression::Gzip) if format == Compression::Plain => {
                                Some(io::Error::other(format!("invalid gzip archive: {gz}")))
                            }
                            Some(Compression::Gzip) => input.finish_gzip().err(),
                            Some(other) => other.rejection(),
                            None => None,
                        };
                        return Ok((entries, format, tar.policy));
                    }
                    Err(Error::Fatal(error))
                        if format != Compression::Plain
                            && entries.is_empty()
                            && error.kind() == io::ErrorKind::InvalidData =>
                    {
                        // gzopen wraps BadGzipFile, but a DEFLATE failure
                        // becomes a ReadError whose detail survives the probe.
                        if let Some(reason) = error.to_string().strip_prefix("ReadError: ") {
                            gz = reason.to_owned();
                        }
                        break;
                    }
                    Err(Error::Fatal(error))
                        if error.kind() == io::ErrorKind::NotFound
                            && format != Compression::Plain
                            && entries.is_empty()
                            && bytes
                                .first_chunk::<BLOCK>()
                                .is_some_and(|header| Member::frombuf(header, 0, true).is_ok()) =>
                    {
                        break;
                    }
                    Err(Error::Fatal(error)) => return Err(error),
                    Err(Error::Header(reason)) if !entries.is_empty() => {
                        return Err(io::Error::other(format!("ReadError: {reason}")));
                    }
                    Err(Error::Header(reason)) => {
                        match format {
                            Compression::Gzip => gz = reason.to_owned(),
                            Compression::Bzip2 => bz = reason,
                            Compression::Xz | Compression::Lzma => xz = reason,
                            Compression::Plain => {
                                return Err(io::Error::other(format!(
                                    "ReadError: file could not be opened successfully: \
                                     - method gz: ReadError('{gz}') \
                                     - method bz2: ReadError('{bz}') \
                                     - method xz: ReadError('{xz}') \
                                     - method tar: ReadError('{reason}')"
                                )))
                            }
                        }
                        break;
                    }
                }
            }
        }
        unreachable!()
    })
}

pub(super) enum TextMode {
    Exact,
    CheckPin,
}

// The public text_of helper returns the full logical file. For the checker,
// a run of NUL bytes has exactly the same effect on the two pin tests as
// one NUL. Remember the skipped lengths for UTF-8 error positions.
#[derive(Default)]
struct Text {
    data: Vec<u8>,
    gaps: Vec<(usize, usize)>,
    position: usize,
}

impl Text {
    fn hole(&mut self, end: usize, mode: &TextMode) -> io::Result<()> {
        if end <= self.position {
            return Ok(());
        }
        match mode {
            TextMode::Exact => {
                self.data
                    .try_reserve(end - self.position)
                    .map_err(|_| io::Error::other("MemoryError"))?;
                self.data.resize(end, 0);
            }
            TextMode::CheckPin => {
                self.data.push(0);
                self.gaps.push((self.data.len(), end - self.data.len()));
            }
        }
        self.position = end;
        Ok(())
    }

    fn decode(self) -> io::Result<String> {
        python_str::utf8_decode(&self.data).map_err(|mut message| {
            if !self.gaps.is_empty() {
                let error = std::str::from_utf8(&self.data).unwrap_err();
                let start = error.valid_up_to();
                if let Some(&(_, delta)) = self.gaps.iter().rev().find(|&&(at, _)| at <= start) {
                    let end = start + error.error_len().unwrap_or(self.data.len() - start) - 1;
                    let range = |shift| {
                        if start == end {
                            format!("position {}", start + shift)
                        } else {
                            format!("position {}-{}", start + shift, end + shift)
                        }
                    };
                    message = message.replace(&range(0), &range(delta));
                }
            }
            io::Error::other(format!("UnicodeDecodeError: {message}"))
        })
    }
}

impl Member {
    // tarfile.py: _FileInFile.read. Only the selected distribution script
    // (or its link target) ever materializes logical file contents.
    pub fn read(&self, input: &mut Input, mode: TextMode) -> io::Result<String> {
        let size = isize::try_from(self.size.max(0)).map_err(|_| {
            io::Error::other("OverflowError: cannot fit 'int' into an index-sized integer")
        })? as usize;
        if size == 0 {
            return Ok(String::new());
        }
        let mut text = Text::default();
        let Some(sparse) = &self.sparse else {
            input.seek(self.offset_data)?;
            text.data = input.read(size)?;
            if text.data.len() != size {
                return Err(input::short());
            }
            return text.decode();
        };
        let mut physical = PyInt::from_i128(self.offset_data as i128);
        let logical_size = PyInt::from_i128(self.size);
        let bounded = |n: &PyInt| {
            if n.is_negative() {
                0
            } else if n >= &logical_size {
                size
            } else {
                n.lexeme().parse::<usize>().unwrap_or(size)
            }
        };
        for (offset, length) in sparse {
            if text.position == size {
                break;
            }
            let end = bounded(&offset.add(length));
            text.hole(bounded(offset), &mode)?;
            if end > text.position {
                let pos = PyInt::from_i128(text.position as i128);
                let source = physical
                    .add(&pos.sub(offset))
                    .lexeme()
                    .parse::<isize>()
                    .map_err(|_| {
                        io::Error::other(
                            "ValueError: cannot fit 'int' into an offset-sized integer",
                        )
                    })?;
                if source < 0 && !input.compressed() {
                    return Err(io::Error::other("OSError: [Errno 22] Invalid argument"));
                }
                // GzipFile.seek rewinds for a negative absolute position.
                input.seek(source.max(0) as usize)?;
                let count = end - text.position;
                let before = text.data.len();
                input.read_into(&mut text.data, count)?;
                if text.data.len() - before != count {
                    return Err(input::short());
                }
                text.position = end;
            }
            physical = physical.add(length);
        }
        text.hole(size, &mode)?;
        text.decode()
    }
}
