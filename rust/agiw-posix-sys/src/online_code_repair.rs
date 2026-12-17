use crate::{ffi::openat, O_CLOEXEC, O_NOFOLLOW, O_NONBLOCK};
use std::ffi::{c_char, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;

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

#[repr(C)]
struct Address {
    #[cfg(target_os = "macos")]
    length: u8,
    #[cfg(target_os = "macos")]
    family: u8,
    #[cfg(target_os = "linux")]
    family: u16,
    port: u16,
    address: [u8; 4],
    padding: [u8; 8],
}

extern "C" {
    // POSIX.1-2017, stdio.h: int renameat(int, const char *, int, const char *) as called by online_code_repair.py: def _append_journal(path, record, max_bytes)
    fn renameat(from: i32, old: *const c_char, to: i32, new: *const c_char) -> i32;
    // POSIX.1-2017, unistd.h: int unlinkat(int, const char *, int) as called by online_code_repair.py: def _append_journal(path, record, max_bytes)
    fn unlinkat(fd: i32, name: *const c_char, flags: i32) -> i32;
    // POSIX.1-2017, sys/socket.h: int socket(int, int, int) as called by online_code_repair.py: def _loopback_port_free()
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    // POSIX.1-2017, sys/socket.h: int bind(int, const struct sockaddr *, socklen_t) as called by online_code_repair.py: def _loopback_port_free()
    fn bind(fd: i32, address: *const Address, length: u32) -> i32;
}

// online_code_repair.py: def _append_journal(path, record, max_bytes)
fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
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

// online_code_repair.py: def _append_journal(path, record, max_bytes)
pub fn renameat_private(parent: &File, old: &OsStr, new: &OsStr) -> io::Result<()> {
    let old = component(old)?;
    let new = component(new)?;
    let fd = parent.as_raw_fd();
    if unsafe { renameat(fd, old.as_ptr(), fd, new.as_ptr()) } != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// online_code_repair.py: def _append_journal(path, record, max_bytes)
pub fn unlinkat_private(parent: &File, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    if unsafe { unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// online_code_repair.py: def _loopback_port_free()
fn socket_fd() -> io::Result<i32> {
    let fd = unsafe { socket(2, 1, 0) };
    if fd == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(fd)
    }
}

// online_code_repair.py: def _loopback_port_free()
fn tcp_socket() -> io::Result<OwnedFd> {
    let fd = socket_fd()?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

// online_code_repair.py: def _loopback_port_free()
pub fn loopback_port_free(port: u16) -> io::Result<bool> {
    let fd = tcp_socket()?;
    let address = Address {
        #[cfg(target_os = "macos")]
        length: 16,
        family: 2,
        port: port.to_be(),
        address: [127, 0, 0, 1],
        padding: [0; 8],
    };
    Ok(unsafe { bind(fd.as_raw_fd(), std::ptr::from_ref(&address), 16) } == 0)
}

use std::ffi::{c_void, OsString};
use std::os::unix::ffi::OsStringExt;
use std::ptr;

#[repr(C)]
struct Entry {
    inode: u64,
    offset: u64,
    length: u16,
    #[cfg(target_os = "macos")]
    name_length: u16,
    kind: u8,
    name: [u8; 1024],
}

extern "C" {
    // POSIX.1-2017, dirent.h: DIR *fdopendir(int) as called by online_code_repair.py: def _recovered_names(self)
    fn fdopendir(fd: i32) -> *mut c_void;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir_r$INODE64"
    )]
    // POSIX.1-2017, dirent.h: int readdir_r(DIR *, struct dirent *, struct dirent **) as called by online_code_repair.py: def _recovered_names(self)
    fn readdir_r(directory: *mut c_void, entry: *mut Entry, result: *mut *mut Entry) -> i32;
    // POSIX.1-2017, dirent.h: int closedir(DIR *) as called by online_code_repair.py: def _recovered_names(self)
    fn closedir(directory: *mut c_void) -> i32;
}

struct Directory(*mut c_void);

impl Drop for Directory {
    // online_code_repair.py: def _recovered_names(self)
    fn drop(&mut self) {
        unsafe { closedir(self.0) };
    }
}

impl Directory {
    // online_code_repair.py: def _recovered_names(self)
    fn open(file: File) -> io::Result<Self> {
        let directory = unsafe { fdopendir(file.as_raw_fd()) };
        if directory.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(file);
        Ok(Self(directory))
    }

    // online_code_repair.py: def _recovered_names(self)
    fn next_name(&mut self) -> io::Result<Option<OsString>> {
        let mut entry = Entry {
            inode: 0,
            offset: 0,
            length: 0,
            #[cfg(target_os = "macos")]
            name_length: 0,
            kind: 0,
            name: [0; 1024],
        };
        let mut result = ptr::null_mut();
        let code = unsafe { readdir_r(self.0, &mut entry, &mut result) };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        if result.is_null() {
            return Ok(None);
        }
        let end = entry
            .name
            .iter()
            .position(|b| *b == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(Some(OsString::from_vec(entry.name[..end].to_vec())))
    }
}

// online_code_repair.py: def _recovered_names(self)
pub fn directory_names(file: File) -> io::Result<Vec<OsString>> {
    let mut directory = Directory::open(file)?;
    let mut names = Vec::new();
    while let Some(name) = directory.next_name()? {
        if name != "." && name != ".." {
            names.push(name)
        }
    }
    Ok(names)
}
