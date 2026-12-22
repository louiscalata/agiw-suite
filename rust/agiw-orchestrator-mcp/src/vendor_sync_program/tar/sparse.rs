use super::{int_from_str, numeric, pax_record, read_error, Error, BLOCK, INVALID};

#[derive(Clone, Copy)]
pub(super) enum Sparse<'a> {
    Gnu(&'a [u8; BLOCK], &'a [u8]),
    Records(&'a [u8]),
    Map(&'a [u8]),
    InBand,
}

// tarfile.py: def _proc_gnusparse_01(self, next, pax_headers)
fn decimal(bytes: &[u8]) -> Result<usize, Error> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(int_from_str)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| read_error(INVALID))
}

// tarfile.py: def _proc_gnusparse_00(self, next, raw_headers)
fn values<'a>(mut bytes: &'a [u8], key: &'static [u8]) -> impl Iterator<Item = &'a [u8]> {
    std::iter::from_fn(move || loop {
        let record = pax_record(&mut bytes)?;
        if let Some(value) = record.strip_prefix(key) {
            return Some(value);
        }
    })
}

impl Sparse<'_> {
    // tarfile.py: def read(self, size=None)
    pub(super) fn expand(self, size: usize, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut output = Vec::new();
        output.try_reserve_exact(size).map_err(|_| Error {
            class: "MemoryError",
            message: String::new(),
        })?;
        output.resize(size, 0);
        let mut position = 0;
        let mut copy = |source: &mut &[u8], offset: usize, length: usize| {
            let start = position.max(offset);
            let end = offset.saturating_add(length).min(size);
            if start < end {
                let bytes = source
                    .get(start - offset..end - offset)
                    .ok_or_else(|| read_error("unexpected end of data"))?;
                output[start..end].copy_from_slice(bytes);
            }
            position = position.max(end);
            *source = source.get(length..).unwrap_or_default();
            Ok::<_, Error>(())
        };
        let mut source = data;
        match self {
            Self::Gnu(header, extra) => {
                let blocks = std::iter::once(&header[386..482])
                    .chain(extra.as_chunks::<BLOCK>().0.iter().map(|b| &b[..504]));
                for block in blocks {
                    for pair in block.as_chunks::<24>().0 {
                        let offset = numeric(&pair[..12]).map_err(read_error)?;
                        let length = numeric(&pair[12..]).map_err(read_error)?;
                        copy(
                            &mut source,
                            usize::try_from(offset).map_err(|_| read_error(INVALID))?,
                            usize::try_from(length).map_err(|_| read_error(INVALID))?,
                        )?;
                    }
                }
            }
            Self::Records(records) => {
                let offsets = values(records, b"GNU.sparse.offset=");
                let lengths = values(records, b"GNU.sparse.numbytes=");
                for (offset, length) in offsets.zip(lengths) {
                    copy(&mut source, decimal(offset)?, decimal(length)?)?;
                }
            }
            Self::Map(map) => {
                let mut numbers = map.split(|&b| b == b',');
                while let (Some(offset), Some(length)) = (numbers.next(), numbers.next()) {
                    copy(&mut source, decimal(offset)?, decimal(length)?)?;
                }
            }
            Self::InBand => {
                let mut lines = data.split(|&b| b == b'\n');
                let count = decimal(lines.next().unwrap_or_default())?;
                let fields = count.checked_mul(2).ok_or_else(|| read_error(INVALID))?;
                let end = data
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| **b == b'\n')
                    .nth(fields)
                    .map(|(offset, _)| (offset + 1).next_multiple_of(BLOCK))
                    .ok_or_else(|| read_error(INVALID))?;
                source = data
                    .get(end..)
                    .ok_or_else(|| read_error("unexpected end of data"))?;
                for _ in 0..count {
                    let offset = decimal(lines.next().unwrap_or_default())?;
                    let length = decimal(lines.next().unwrap_or_default())?;
                    copy(&mut source, offset, length)?;
                }
            }
        }
        Ok(output)
    }
}
