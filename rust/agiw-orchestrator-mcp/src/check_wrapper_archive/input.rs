// The tar reader needs tell/seek even for gzip. Keep only the current inflate
// chunk, and replay the compressed stream if a PAX size seeks behind it.
use super::Compression;
use crate::inflate::{self, GzipError};
use std::io;
use std::sync::mpsc::{sync_channel, Receiver};
use std::thread::{Builder, Scope};

enum ChunkError {
    Gzip(GzipError),
    Other(io::Error),
}

type Chunks = Receiver<Result<Vec<u8>, ChunkError>>;

pub(super) struct Input<'scope, 'env> {
    scope: &'scope Scope<'scope, 'env>,
    bytes: &'env [u8],
    compression: Compression,
    chunks: Option<Chunks>,
    window: Vec<u8>,
    start: usize,
    pub pos: usize,
}

impl<'scope, 'env> Input<'scope, 'env> {
    pub fn new(
        scope: &'scope Scope<'scope, 'env>,
        bytes: &'env [u8],
        compression: Compression,
    ) -> io::Result<Self> {
        let mut input = Self {
            scope,
            bytes,
            compression,
            chunks: None,
            window: Vec::new(),
            start: 0,
            pos: 0,
        };
        if compression != Compression::Plain {
            input.rewind()?;
        }
        Ok(input)
    }

    // gzip.py: GzipFile.seek. A rendezvous channel applies backpressure to the
    // existing push decoder. Dropping the receiver stops it at the next chunk.
    fn rewind(&mut self) -> io::Result<()> {
        let bytes = self.bytes;
        let (tx, rx) = sync_channel(0);
        self.chunks = Some(rx);
        self.window.clear();
        self.start = 0;
        let compression = self.compression;
        Builder::new().spawn_scoped(self.scope, move || {
            let send = |chunk: &[u8]| tx.send(Ok(chunk.to_vec())).is_ok();
            let result = if compression == Compression::Gzip {
                inflate::gzip_chunks(bytes, send).map_err(ChunkError::Gzip)
            } else {
                compression
                    .diagnostics(bytes, send)
                    .map_err(ChunkError::Other)
            };
            if let Err(error) = result {
                let _ = tx.send(Err(error));
            }
        })?;
        Ok(())
    }

    pub fn compressed(&self) -> bool {
        self.chunks.is_some()
    }

    // A tar terminator can arrive before the decoder checks the trailer,
    // or even before a later member starts. Drain this same stream through
    // its final result without retaining the expanded tail.
    pub fn finish_gzip(self) -> io::Result<()> {
        let chunks = self
            .chunks
            .ok_or_else(|| io::Error::other("missing gzip decoder"))?;
        for chunk in chunks {
            chunk.map_err(|e| e.into_io(false))?;
        }
        Ok(())
    }

    fn available(&mut self) -> io::Result<&[u8]> {
        let Some(rx) = &self.chunks else {
            return Ok(&self.bytes[self.pos..]);
        };
        while self.pos >= self.start + self.window.len() {
            let Ok(chunk) = rx.recv() else {
                return Ok(&[]);
            };
            self.start += self.window.len();
            self.window = chunk.map_err(|e| e.into_io(true))?;
        }
        Ok(&self.window[self.pos - self.start..])
    }

    // tarfile.py: TarFile.next and _FileInFile.read. Validate that the last
    // skipped byte exists, including any required tar padding.
    pub fn seek(&mut self, target: usize) -> io::Result<()> {
        if target < self.start {
            self.rewind()?;
        }
        if self.chunks.is_some() {
            if target > 0 && target > self.start + self.window.len() {
                self.pos = target - 1;
                if self.available()?.is_empty() {
                    return Err(short());
                }
            }
        } else if target > self.bytes.len() {
            return Err(short());
        }
        self.pos = target;
        Ok(())
    }

    // tarfile.py: _safe_read. Grow from bytes actually received, never from a
    // declared header size. A short result is significant to the caller.
    pub fn read(&mut self, size: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.read_into(&mut data, size)?;
        Ok(data)
    }

    pub fn read_into(&mut self, data: &mut Vec<u8>, mut size: usize) -> io::Result<()> {
        while size != 0 {
            let chunk = self.available()?;
            if chunk.is_empty() {
                break;
            }
            let take = size.min(chunk.len());
            data.extend_from_slice(&chunk[..take]);
            self.pos += take;
            size -= take;
        }
        Ok(())
    }
}

pub(super) const EOF: &str =
    "EOFError: Compressed file ended before the end-of-stream marker was reached";

pub(super) fn short() -> io::Error {
    io::Error::other("ReadError: unexpected end of data")
}

impl ChunkError {
    // TarFile.next wraps zlib failures while reading headers. Failures
    // surfaced by finishing the stream are outside that header probe.
    fn into_io(self, tar_read: bool) -> io::Error {
        let error = match self {
            Self::Gzip(error) => error,
            Self::Other(error) => return error,
        };
        let invalid = |reason: String| io::Error::new(io::ErrorKind::InvalidData, reason);
        let detail = match error {
            GzipError::Magic(magic) => {
                return invalid(format!(
                    "BadGzipFile: Not a gzipped file ({})",
                    super::bytes_repr(&magic)
                ))
            }
            GzipError::Crc(expected, actual) => {
                return invalid(format!(
                    "BadGzipFile: CRC check failed {expected:#x} != {actual:#x}"
                ))
            }
            GzipError::Decode("truncated stream") => return io::Error::other(EOF),
            GzipError::Decode("invalid gzip header") => {
                return invalid("BadGzipFile: Unknown compression method".into())
            }
            GzipError::Decode("incorrect gzip length") => {
                return invalid("BadGzipFile: Incorrect length of data produced".into())
            }
            GzipError::Decode(detail @ ("reserved gzip flags" | "gzip header CRC mismatch")) => {
                return io::Error::other(format!("BadGzipFile: {detail}"))
            }
            GzipError::Decode(detail) => match detail {
                "bad stored length" => "invalid stored block lengths",
                "invalid distance" => "invalid distance too far back",
                "invalid distance symbol" => "invalid distance code",
                "invalid literal symbol" => "invalid literal/length code",
                "too many symbols" => "too many length or distance symbols",
                "invalid repeat" => "invalid bit length repeat",
                "missing end of block" => "invalid code -- missing end-of-block",
                "over-subscribed tree" | "incomplete tree" => "invalid code lengths set",
                other => other,
            },
        };
        let prefix = if tar_read {
            "ReadError: zlib error"
        } else {
            "zlib.error"
        };
        invalid(format!(
            "{prefix}: Error -3 while decompressing data: {detail}"
        ))
    }
}
