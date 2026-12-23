use super::{os_error, Error};
use std::io::{ErrorKind, Write};

const EIO: i32 = 5;
const ENOSPC: i32 = 28;

// mem_guard_common.py: def _write_all(fd, data)
pub fn write_all(writer: &mut impl Write, data: &[u8]) -> Result<(), Error> {
    writer.write_all(data).map_err(|error| {
        let (errno, strerror) = match error.kind() {
            ErrorKind::WriteZero => (ENOSPC, "short write".into()),
            _ if error.raw_os_error().is_some() => return os_error(&error, None, None),
            _ => (EIO, error.to_string()),
        };
        Error::OSError {
            errno,
            strerror,
            filename: None,
            filename2: None,
        }
    })
}
