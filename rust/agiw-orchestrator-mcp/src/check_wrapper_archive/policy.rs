// export-build-inputs.py and export_build_inputs/tar.rs write plain tar,
// one local PAX x per file (0) or directory (5), and no links. The actual
// wrapper writer is external (docs/development.md). Wrapper parity fixtures
// also require gzip, global PAX, hard links and symbolic links. Allow a few
// layers of those, independently of the Python interpreter's stack depth.
use super::{decode, python_str};
use std::io;

const MAX_EXTENSIONS: usize = 4;
pub(super) const MAX_LINK_HOPS: usize = 8;

// Keep parsing for diagnostics only after a violation. Python's own header,
// manifest and script failures must win, even for a disallowed archive.
#[derive(Default)]
pub(super) struct Policy {
    pub compression_error: Option<io::Error>,
    rejection: Option<String>,
}

impl Policy {
    pub fn header(&mut self, kind: u8, depth: usize) {
        if depth == MAX_EXTENSIONS && matches!(kind, b'x' | b'g' | b'X' | b'L' | b'K') {
            self.rejection = Some(format!(
                "too many tar extension headers for one member (limit {MAX_EXTENSIONS})"
            ));
            return;
        }
        if self.rejection.is_some() {
            return;
        }
        let reason = match kind {
            b'0' | b'1' | b'2' | b'5' | b'x' | b'g' => return,
            0 => "V7 regular file (NUL)",
            b'3' => "character device (3)",
            b'4' => "block device (4)",
            b'6' => "FIFO (6)",
            b'7' => "contiguous file (7)",
            b'S' => "GNU sparse member (S)",
            b'L' => "GNU long name header (L)",
            b'K' => "GNU long link header (K)",
            b'X' => "Solaris PAX header (X)",
            other => {
                self.rejection = Some(format!("unsupported tar type flag 0x{other:02x}"));
                return;
            }
        };
        self.rejection = Some(format!("unsupported tar {reason}"));
    }

    pub fn pax_key(&mut self, key: &[u8]) {
        if self.rejection.is_some() {
            return;
        }
        match key {
            b"path" | b"linkpath" | b"size" | b"mtime" | b"uid" | b"gid" | b"uname" | b"gname"
            | b"hdrcharset" => return,
            _ => {}
        }
        let kind = if key.starts_with(b"GNU.sparse.") {
            "GNU sparse PAX"
        } else {
            "PAX"
        };
        let name = python_str::repr(&decode(&key[..key.len().min(80)]));
        self.rejection = Some(format!("unsupported {kind} key {name}"));
    }

    pub fn finish(self) -> io::Result<()> {
        if let Some(error) = self.compression_error {
            return Err(error);
        }
        match self.rejection {
            Some(reason) => Err(io::Error::other(reason)),
            None => Ok(()),
        }
    }
}
