use crate::argparse::{Namespace, Parsed, Value};
use std::io::{self, BufRead, Cursor, Read};
use std::os::fd::AsFd;

// server.py: def main()
pub(crate) fn parent_pid(ns: &Namespace) -> i32 {
    match &ns["parent_pid"] {
        Value::None => 0,
        value => value.as_int().lexeme().parse().unwrap_or(-1),
    }
}

// server.py: def read_native_capability(parent_pid, stream=None)
fn reads_capability(parent_pid: i32) -> bool {
    parent_pid != 0 && parent_pid == agiw_posix_sys::getppid()
}

// server.py: def read_native_capability(parent_pid, stream=None)
pub fn check_native_stdin(parent_pid: i32, stdin: impl AsFd) -> io::Result<Option<Parsed>> {
    if agiw_posix_sys::status_stdio::was_closed(stdin.as_fd())? && reads_capability(parent_pid) {
        return Ok(Some(Parsed::Exit {
            code: 1,
            stdout: String::new(),
            stderr: concat!(
                "Traceback (most recent call last):\n",
                "AttributeError: 'NoneType' object has no attribute 'readline'\n"
            )
            .into(),
        }));
    }
    Ok(None)
}

// server.py: def read_native_capability(parent_pid, stream=None)
pub fn native_capability_with_tail(
    parent_pid: i32,
    mut stream: impl BufRead,
) -> io::Result<(Option<String>, impl BufRead)> {
    let mut pending = Vec::new();
    let value = if reads_capability(parent_pid) {
        read_line(&mut stream, &mut pending)?
    } else {
        None
    };
    Ok((value, Cursor::new(pending).chain(stream)))
}

// server.py: def read_native_capability(parent_pid, stream=None)
fn read_line(stream: &mut impl BufRead, pending: &mut Vec<u8>) -> io::Result<Option<String>> {
    let mut line = String::with_capacity(64);
    let mut remaining = 66;
    'character: while remaining > 0 {
        let input = stream.fill_buf()?;
        let Some(&first) = input.first() else {
            pending.drain(..remaining.min(pending.len()));
            break;
        };
        if pending.is_empty() && first.is_ascii() {
            stream.consume(1);
            match first {
                b'\n' => return Ok((remaining == 2 && line.len() == 64).then_some(line)),
                b'0'..=b'9' | b'a'..=b'f' => line.push(char::from(first)),
                _ => {}
            }
            remaining -= 1;
            continue;
        }
        let buffered = pending.len();
        for &byte in input {
            pending.push(byte);
            match std::str::from_utf8(pending) {
                Ok(_) => {
                    stream.consume(pending.len() - buffered);
                    pending.clear();
                    remaining -= 1;
                }
                Err(error) => {
                    let Some(invalid) = error.error_len() else {
                        continue;
                    };
                    let used = remaining.min(invalid);
                    stream.consume(used.saturating_sub(buffered));
                    pending.truncate(buffered);
                    pending.drain(..used.min(buffered));
                    remaining -= used;
                }
            }
            continue 'character;
        }
        stream.consume(pending.len() - buffered);
    }
    Ok(None)
}
