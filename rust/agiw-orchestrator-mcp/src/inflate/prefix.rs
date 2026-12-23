use super::{gzip_members, Output};

// gzip.py: def read(self, size=-1)
pub(crate) fn gzip(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut output = Output {
        bytes: None,
        size: 0,
        limit,
        chunks: None,
    };
    let _ = gzip_members(data, &mut output);
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(output.size).ok()?;
    output.limit = output.size;
    output.bytes = Some(bytes);
    output.size = 0;
    let _ = gzip_members(data, &mut output);
    output.bytes
}
