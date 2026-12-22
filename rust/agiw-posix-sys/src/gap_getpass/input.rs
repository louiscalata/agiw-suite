use super::{Ordering, SIGINT_RECEIVED};
use std::io::{self, Read};

pub enum PasswordError {
    Io(io::Error),
    Restore(io::Error),
    Decode(std::string::FromUtf8Error),
}

impl From<io::Error> for PasswordError {
    // getpass.py: def unix_getpass(prompt, stream)
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<PasswordError> for io::Error {
    // getpass.py: def unix_getpass(prompt, stream)
    fn from(error: PasswordError) -> Self {
        match error {
            PasswordError::Io(e) | PasswordError::Restore(e) => e,
            PasswordError::Decode(e) => io::Error::new(io::ErrorKind::InvalidData, e.utf8_error()),
        }
    }
}

// CPython 3.13, Lib/getpass.py: def _raw_input(prompt="", stream=None, input=None)
pub(super) fn read_line(mut input: impl Read, fd: i32) -> Result<String, PasswordError> {
    let mut line = String::new();
    let mut bytes = Vec::new();
    let mut buf = [0_u8; 8192];
    loop {
        if SIGINT_RECEIVED.load(Ordering::Relaxed) {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let error = match input.read(&mut buf) {
            Ok(0) if line.is_empty() && bytes.is_empty() => {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            Ok(n) => {
                bytes.extend_from_slice(&buf[..n]);
                let (text, carry) = match String::from_utf8(bytes) {
                    Ok(text) => (text, Vec::new()),
                    Err(error) if n != 0 && error.utf8_error().error_len().is_none() => {
                        let end = error.utf8_error().valid_up_to();
                        let mut prefix = error.into_bytes();
                        let carry = prefix.split_off(end);
                        (
                            String::from_utf8(prefix).map_err(PasswordError::Decode)?,
                            carry,
                        )
                    }
                    Err(error) => return Err(PasswordError::Decode(error)),
                };
                if let Some(end) = text.find(['\r', '\n']) {
                    line.push_str(&text[..end]);
                    return Ok(line);
                }
                line.push_str(&text);
                if n == 0 {
                    return Ok(line);
                }
                bytes = carry;
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                match crate::poll_readable(fd, 25) {
                    Ok(_) => continue,
                    Err(error) => error,
                }
            }
            Err(error) => error,
        };
        if error.kind() != io::ErrorKind::Interrupted
            || crate::interrupted()
            || crate::gap_signals::stop_requested()
        {
            return Err(error.into());
        }
    }
}
