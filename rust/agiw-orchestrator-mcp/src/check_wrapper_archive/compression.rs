// TarFile.open("r:*") may fall back to plain tar after a failed probe.
// Retain the initial signature even when a diagnostic reader falls back.
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Compression {
    Plain,
    Gzip,
    Bzip2,
    Xz,
    Lzma,
}

fn unsupported(name: &str) -> io::Error {
    io::Error::other(format!(
        "unsupported {name} compression (expected plain tar or gzip)"
    ))
}

impl Compression {
    pub fn probe(data: &[u8]) -> io::Result<Option<Self>> {
        // liblzma's automatic decoder also recognizes lzip. Refuse it
        // and Zstandard (including skippable frames) without a decoder.
        if data.starts_with(b"LZIP") {
            return Err(unsupported("lzip"));
        }
        if data.starts_with(b"\x28\xb5\x2f\xfd")
            || matches!(data, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
        {
            return Err(unsupported("Zstandard"));
        }
        Ok(if data.starts_with(b"\x1f\x8b") {
            Some(Self::Gzip)
        } else if data.starts_with(b"BZh") {
            Some(Self::Bzip2)
        } else if data.starts_with(b"\xfd7zXZ\0") {
            Some(Self::Xz)
        } else if lzma_header(data) {
            Some(Self::Lzma)
        } else {
            None
        })
    }

    pub fn rejection(self) -> Option<io::Error> {
        let name = match self {
            Self::Plain | Self::Gzip => return None,
            Self::Bzip2 => "bzip2",
            Self::Xz => "XZ",
            Self::Lzma => "LZMA",
        };
        Some(unsupported(name))
    }

    // Diagnostic only. These formats can never pass the release checker.
    // Pass the in-memory snapshot to a fixed decoder without a shell, paths
    // from the archive, environment options or writes to the filesystem.
    // If the tool is absent we still reject, without claiming a Python error.
    pub fn diagnostics(
        self,
        bytes: &[u8],
        mut consume: impl FnMut(&[u8]) -> bool,
    ) -> io::Result<()> {
        let mut command = if self == Self::Bzip2 {
            Command::new("/usr/bin/bzip2")
        } else {
            let Some(tool) = ["/usr/bin/xz", "/opt/homebrew/bin/xz", "/usr/local/bin/xz"]
                .into_iter()
                .find(|path| Path::new(path).is_file())
            else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    self.rejection().unwrap(),
                ));
            };
            let mut xz = Command::new(tool);
            xz.arg("--memlimit-decompress=128MiB");
            // A second magic sequence in arbitrary tar data is not a
            // stream boundary. Only use the first stream for diagnostics.
            xz.arg("--single-stream");
            xz
        };
        let mut child = command
            .arg("-dc")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), self.rejection().unwrap()))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                // A failed probe or early tar terminator closes the pipe.
                if self == Self::Lzma && bytes[1..5] == [0; 4] {
                    // LZMA-alone decoders use a minimum dictionary of 4 KiB.
                    let _ = stdin
                        .write_all(&bytes[..1])
                        .and_then(|_| stdin.write_all(&4096u32.to_le_bytes()))
                        .and_then(|_| stdin.write_all(&bytes[5..]));
                } else {
                    let _ = stdin.write_all(bytes);
                }
            });
            // A decoder can output the final bytes before reporting a
            // corrupt checksum. A failed Python read doesn't deliver them.
            let mut buf = [0; 8192];
            let mut pending = 0;
            let result = loop {
                match stdout.read(&mut buf[pending..]) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        pending += n;
                        if pending == buf.len() {
                            pending = 0;
                            if !consume(&buf) {
                                break Ok(());
                            }
                        }
                    }
                    Err(e) => break Err(e),
                }
            };
            drop(stdout);
            let output = child.wait_with_output()?;
            result?;
            if !output.status.success() {
                let message = String::from_utf8_lossy(&output.stderr);
                if message.contains("Unexpected end of input") {
                    if pending > 0 {
                        consume(&buf[..pending]);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        super::input::EOF,
                    ));
                }
                // bzip2 withholds the last block if the end marker is
                // present but its checksum is short. BZ2File returns the
                // block first and raises EOFError on the following read.
                if self == Self::Bzip2
                    && message.contains("ends unexpectedly")
                    && short_bzip_trailer(bytes)
                {
                    return Err(io::Error::other(super::input::EOF));
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    self.rejection().unwrap(),
                ));
            }
            if pending > 0 {
                consume(&buf[..pending]);
            }
            Ok(())
        })
    }
}

// The 48-bit bzip2 end marker may start on any bit. A complete trailer
// also has a 32-bit CRC and up to seven padding bits.
fn short_bzip_trailer(bytes: &[u8]) -> bool {
    if bytes.get(4..10) != Some(b"1AY&SY") {
        return false;
    }
    let tail = bytes[bytes.len().saturating_sub(10)..]
        .iter()
        .fold(0u128, |n, &b| n << 8 | u128::from(b));
    (0..32).any(|bits| (tail >> bits) & 0xffff_ffff_ffff == 0x1772_4538_5090)
}

// LZMA-alone has no magic number. Check the encoded lc/lp/pb, dictionary
// and uncompressed size fields before attempting a diagnostic probe.
fn lzma_header(data: &[u8]) -> bool {
    let Some((header, _)) = data.split_first_chunk::<13>() else {
        return false;
    };
    let props = header[0];
    let dictionary = u32::from_le_bytes(header[1..5].try_into().unwrap());
    let size = u64::from_le_bytes(header[5..13].try_into().unwrap());
    props < 225
        && props % 9 + props / 9 % 5 <= 4
        && (dictionary == 0
            || dictionary == u32::MAX
            || dictionary.is_power_of_two()
            || (dictionary % 3 == 0 && (dictionary / 3).is_power_of_two()))
        && (size == u64::MAX || size < 1 << 38)
}
