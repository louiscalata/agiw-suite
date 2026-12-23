use crate::{ffi::openat, O_CLOEXEC, O_NOFOLLOW, O_NONBLOCK};
use std::ffi::{OsStr, OsString};

use crate::at::component;
pub use crate::at::{rename_at as renameat_private, unlink_at as unlinkat_private};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

#[cfg(target_os = "macos")]
const CREATE: i32 = 0x0200;
#[cfg(target_os = "macos")]
const EXCLUSIVE: i32 = 0x0800;
#[cfg(target_os = "macos")]
const APPEND: i32 = 8;
#[cfg(target_os = "linux")]
const CREATE: i32 = 0o100;
#[cfg(target_os = "linux")]
const EXCLUSIVE: i32 = 0o200;
#[cfg(target_os = "linux")]
const APPEND: i32 = 0o2000;

pub enum OpenPrivate {
    ReadWrite,
    Append,
    Exclusive,
}

// online_code_repair.py: def _append_journal(path, record, max_bytes)
fn descriptor(parent: &File, name: &OsStr, mode: OpenPrivate) -> io::Result<i32> {
    let name = component(name)?;
    let flags = O_CLOEXEC
        | O_NOFOLLOW
        | match mode {
            OpenPrivate::ReadWrite => 2 | O_NONBLOCK,
            OpenPrivate::Append => 2 | APPEND | CREATE | O_NONBLOCK,
            OpenPrivate::Exclusive => 1 | CREATE | EXCLUSIVE,
        };
    let fd = unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o600_u32) };
    if fd == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(fd)
    }
}

// online_code_repair.py: def _append_journal(path, record, max_bytes)
pub fn openat_private(parent: &File, name: &OsStr, mode: OpenPrivate) -> io::Result<File> {
    let fd = descriptor(parent, name, mode)?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

// online_code_repair.py: def _loopback_port_free()
pub fn loopback_port_free(port: u16) -> io::Result<bool> {
    let fd = crate::at::socket_fd(2, 1)?;
    Ok(crate::at::bind_v4(&fd, [127, 0, 0, 1], port).is_ok())
}

// online_code_repair.py: def _recovered_names(self)
pub fn directory_names(file: File) -> io::Result<Vec<OsString>> {
    crate::at::entries(&file, usize::MAX)
}
