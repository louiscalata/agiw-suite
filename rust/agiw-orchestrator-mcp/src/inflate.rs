pub(crate) mod prefix;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

type Decode<T> = Result<T, &'static str>;

const LIMIT: &str = "output limit exceeded";
const SHORT: &str = "truncated stream";

struct Bits<'a> {
    rest: &'a [u8],
    buffer: u32,
    available: u8,
}

impl Bits<'_> {
    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn take(&mut self, n: u8) -> Decode<usize> {
        while self.available < n {
            let (&byte, rest) = self.rest.split_first().ok_or(SHORT)?;
            self.rest = rest;
            self.buffer |= u32::from(byte) << self.available;
            self.available += 8;
        }
        let value = self.buffer & ((1 << n) - 1);
        self.buffer >>= n;
        self.available -= n;
        Ok(value as usize)
    }

    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn stored(&mut self, output: &mut Output) -> Decode<()> {
        self.buffer = 0;
        self.available = 0;
        let len = u16::from_le_bytes(read(&mut self.rest)?);
        if u16::from_le_bytes(read(&mut self.rest)?) != !len {
            return Err("bad stored length");
        }
        let size = usize::from(len);
        output.advance(size)?;
        let block = self
            .rest
            .split_off(..size.min(self.rest.len()))
            .ok_or(SHORT)?;
        if let Some(bytes) = &mut output.bytes {
            bytes.extend_from_slice(block);
        }
        if block.len() != size {
            return Err(SHORT);
        }
        Ok(())
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn read<const N: usize>(data: &mut &[u8]) -> Decode<[u8; N]> {
    let (head, rest) = data.split_first_chunk().ok_or(SHORT)?;
    *data = rest;
    Ok(*head)
}

struct Huff<const N: usize> {
    counts: [u16; 15],
    symbols: [u16; N],
}

#[derive(PartialEq)]
enum TreeKind {
    Codes,
    Lens,
    Dists,
}

impl<const N: usize> Huff<N> {
    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn build(lengths: &[u8], kind: TreeKind) -> Decode<Self> {
        let mut counts = [0u16; 15];
        for &len in lengths {
            if len != 0 {
                *counts
                    .get_mut(usize::from(len - 1))
                    .ok_or("invalid length")? += 1;
            }
        }
        let mut offsets = [0usize; 15];
        let mut used = 0;
        let mut free = 1usize;
        for (&count, offset) in counts.iter().zip(&mut offsets) {
            *offset = used;
            used += usize::from(count);
            free = (free * 2)
                .checked_sub(usize::from(count))
                .ok_or("over-subscribed tree")?;
        }
        let singleton = used == 1 && counts[0] == 1 && kind != TreeKind::Codes;
        let empty = used == 0 && kind == TreeKind::Dists;
        if free != 0 && !singleton && !empty {
            return Err("incomplete tree");
        }
        let mut symbols = [0; N];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let next = &mut offsets[usize::from(len - 1)];
                *symbols.get_mut(*next).ok_or("too many symbols")? = symbol as u16;
                *next += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn decode(&self, bits: &mut Bits<'_>) -> Decode<usize> {
        let mut offset = 0;
        let mut code = 0;
        for &count in &self.counts {
            code = (code << 1) | bits.take(1)?;
            let width = usize::from(count);
            if code < width {
                return Ok(usize::from(self.symbols[offset + code]));
            }
            code -= width;
            offset += width;
        }
        Err("invalid code")
    }
}

struct Trees {
    literal: Huff<288>,
    distance: Huff<32>,
}

impl Trees {
    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn fixed() -> Decode<Self> {
        let mut lengths = [8; 288];
        lengths[144..256].fill(9);
        lengths[256..280].fill(7);
        Ok(Self {
            literal: Huff::build(&lengths, TreeKind::Lens)?,
            distance: Huff::build(&[5; 32], TreeKind::Dists)?,
        })
    }

    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn dynamic(bits: &mut Bits<'_>) -> Decode<Self> {
        let nlen = bits.take(5)? + 257;
        let ndist = bits.take(5)? + 1;
        let ncode = bits.take(4)? + 4;
        if nlen > 286 || ndist > 30 {
            return Err("too many symbols");
        }
        let mut codes = [0; 19];
        for &index in &CL_ORDER[..ncode] {
            codes[index] = bits.take(3)? as u8;
        }
        let tree = Huff::<19>::build(&codes, TreeKind::Codes)?;
        let mut lengths = [0; 286 + 30];
        let lengths = &mut lengths[..nlen + ndist];
        let mut have = 0;
        while have < lengths.len() {
            let (len, count) = match tree.decode(bits)? {
                len @ 0..=15 => (len as u8, 1),
                16 if have > 0 => (lengths[have - 1], 3 + bits.take(2)?),
                17 => (0, 3 + bits.take(3)?),
                18 => (0, 11 + bits.take(7)?),
                _ => return Err("invalid repeat"),
            };
            lengths
                .get_mut(have..have + count)
                .ok_or("invalid repeat")?
                .fill(len);
            have += count;
        }
        if lengths[256] == 0 {
            return Err("missing end of block");
        }
        let (literal, distance) = lengths.split_at(nlen);
        Ok(Self {
            literal: Huff::build(literal, TreeKind::Lens)?,
            distance: Huff::build(distance, TreeKind::Dists)?,
        })
    }

    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn decode(&self, bits: &mut Bits<'_>, output: &mut Output, start: usize) -> Decode<()> {
        loop {
            match self.literal.decode(bits)? {
                byte @ 0..=255 => {
                    output.advance(1)?;
                    if let Some(bytes) = &mut output.bytes {
                        bytes.push(byte as u8);
                    }
                }
                256 => return Ok(()),
                symbol @ 257..=285 => {
                    let i = symbol - 257;
                    let length = usize::from(LEN_BASE[i]) + bits.take(LEN_EXTRA[i])?;
                    let j = self.distance.decode(bits)?;
                    if j >= DIST_BASE.len() {
                        return Err("invalid distance symbol");
                    }
                    let distance = usize::from(DIST_BASE[j]) + bits.take(DIST_EXTRA[j])?;
                    output.copy_match(start, distance, length)?;
                }
                _ => return Err("invalid literal symbol"),
            }
        }
    }
}

struct Output {
    bytes: Option<Vec<u8>>,
    size: usize,
    limit: usize,
}

impl Output {
    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn advance(&mut self, count: usize) -> Decode<()> {
        if count > self.limit - self.size {
            return Err(LIMIT);
        }
        self.size += count;
        Ok(())
    }

    // CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
    fn copy_match(&mut self, start: usize, distance: usize, length: usize) -> Decode<()> {
        if distance == 0 || distance > self.size - start {
            return Err("invalid distance");
        }
        let from = self.size - distance;
        self.advance(length)?;
        if let Some(bytes) = &mut self.bytes {
            while bytes.len() < self.size {
                let count = (self.size - bytes.len()).min(bytes.len() - from);
                bytes.extend_from_within(from..from + count);
            }
        }
        Ok(())
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn inflate(data: &mut &[u8], output: &mut Output) -> Decode<()> {
    static FIXED: std::sync::LazyLock<Decode<Trees>> = std::sync::LazyLock::new(Trees::fixed);
    let start = output.size;
    let mut bits = Bits {
        rest: data,
        buffer: 0,
        available: 0,
    };
    loop {
        let last = bits.take(1)?;
        match bits.take(2)? {
            0 => bits.stored(output)?,
            1 => FIXED
                .as_ref()
                .map_err(|&e| e)?
                .decode(&mut bits, output, start)?,
            2 => Trees::dynamic(&mut bits)?.decode(&mut bits, output, start)?,
            _ => return Err("invalid block type"),
        }
        if last != 0 {
            *data = bits.rest;
            return Ok(());
        }
    }
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn decompress(
    data: &[u8],
    limit: usize,
    decode: fn(&[u8], &mut Output) -> Decode<()>,
) -> Decode<Vec<u8>> {
    let mut output = Output {
        bytes: None,
        size: 0,
        limit,
    };
    decode(data, &mut output)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(output.size)
        .map_err(|_| "allocation failed")?;
    output.limit = output.size;
    output.size = 0;
    output.bytes = Some(bytes);
    decode(data, &mut output)?;
    output.bytes.ok_or("missing output")
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

// CPython 3.13, Lib/gzip.py: def decompress(data)
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        let mut bit = 0u32;
        while bit < 8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            bit += 1;
        }
    }
    !crc
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
fn zlib_stream(mut data: &[u8], output: &mut Output) -> Decode<()> {
    let [cmf, flg] = read(&mut data)?;
    if cmf & 15 != 8 || cmf >> 4 > 7 {
        return Err("invalid method or window size");
    }
    if !u16::from_be_bytes([cmf, flg]).is_multiple_of(31) {
        return Err("header check failed");
    }
    if flg & 0x20 != 0 {
        return Err("dictionary required");
    }
    inflate(&mut data, output)?;
    let expected = u32::from_be_bytes(read(&mut data)?);
    if let Some(bytes) = &output.bytes {
        if adler32(bytes) != expected {
            return Err("adler mismatch");
        }
    }
    Ok(())
}

// CPython 3.13, Lib/gzip.py: def decompress(data)
fn gzip_header(data: &mut &[u8]) -> Decode<()> {
    let [0x1f, 0x8b, 8, flags, ..] = read::<10>(data)? else {
        return Err("invalid gzip header");
    };
    if flags & 4 != 0 {
        let size = usize::from(u16::from_le_bytes(read(data)?));
        data.split_off(..size).ok_or(SHORT)?;
    }
    for field in [8, 16] {
        if flags & field != 0 {
            let end = data.iter().position(|&b| b == 0).ok_or(SHORT)?;
            data.split_off(..=end).ok_or(SHORT)?;
        }
    }
    if flags & 2 != 0 {
        read::<2>(data)?;
    }
    Ok(())
}

// CPython 3.13, Lib/gzip.py: def decompress(data)
fn gzip_members(mut data: &[u8], output: &mut Output) -> Decode<()> {
    while !data.is_empty() {
        gzip_header(&mut data)?;
        let start = output.size;
        if let Err(error) = inflate(&mut data, output) {
            if error != SHORT {
                if let Some(bytes) = &mut output.bytes {
                    bytes.truncate(start);
                }
            }
            return Err(error);
        }
        let crc = u32::from_le_bytes(read(&mut data)?);
        let size = u32::from_le_bytes(read(&mut data)?);
        if (output.size - start) as u32 != size {
            return Err("incorrect gzip length");
        }
        if let Some(bytes) = &output.bytes {
            if crc32(&bytes[start..]) != crc {
                return Err("gzip crc mismatch");
            }
        }
        while let Some(rest) = data.strip_prefix(&[0]) {
            data = rest;
        }
    }
    Ok(())
}

// CPython 3.13, Modules/zlibmodule.c: def decompress(data, /, wbits=MAX_WBITS, bufsize=DEF_BUF_SIZE)
pub fn zlib_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    decompress(data, limit, zlib_stream).map_err(str::to_owned)
}

// CPython 3.13, Lib/gzip.py: def decompress(data)
pub fn gzip_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    decompress(data, limit, gzip_members).map_err(str::to_owned)
}
