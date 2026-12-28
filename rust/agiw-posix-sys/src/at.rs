use std::ffi::{c_char, c_void, CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;

#[cfg(test)]
#[path = "../tests/rename_no_replace/parity.rs"]
mod rename_tests;
#[cfg(test)]
#[path = "../tests/socket/parity.rs"]
mod tests;

#[repr(C)]
struct SockAddrIn {
    #[cfg(target_os = "macos")]
    len: u8,
    #[cfg(target_os = "macos")]
    family: u8,
    #[cfg(target_os = "linux")]
    family: u16,
    port: u16,
    address: [u8; 4],
    padding: [u8; 8],
}

extern "C" {
    // POSIX.1-2017, unistd.h: int gethostname(char *, size_t) as called by peer_feed.py: def host_id()
    fn gethostname(name: *mut c_char, size: usize) -> i32;
    // POSIX.1-2017, sys/socket.h: int socket(int, int, int) as called by peer_link.py: def start(self)
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    // POSIX.1-2017, sys/socket.h: int bind(int, const struct sockaddr *, socklen_t) as called by peer_link.py: def start(self)
    fn bind(fd: i32, address: *const SockAddrIn, length: u32) -> i32;
    // POSIX.1-2017, stdio.h: int renameat(int, const char *, int, const char *) as called by peer_feed.py: def write_presence(doc, share_root, require_mount=None)
    fn renameat(from: i32, old: *const c_char, to: i32, new: *const c_char) -> i32;
    #[cfg(target_os = "macos")]
    // scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
    fn renameatx_np(from: i32, old: *const c_char, to: i32, new: *const c_char, flags: u32) -> i32;
    #[cfg(target_os = "linux")]
    // scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
    fn renameat2(from: i32, old: *const c_char, to: i32, new: *const c_char, flags: u32) -> i32;
    // POSIX.1-2017, unistd.h: int unlinkat(int, const char *, int) as called by peer_feed.py: def _sweep_own_temps(directory, host, now=None)
    fn unlinkat(fd: i32, name: *const c_char, flags: i32) -> i32;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "fdopendir$INODE64"
    )]
    // POSIX.1-2017, dirent.h: DIR *fdopendir(int) as called by peer_feed.py: def _peer_names(directory)
    fn fdopendir(fd: i32) -> *mut c_void;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir$INODE64"
    )]
    // POSIX.1-2017, dirent.h: struct dirent *readdir(DIR *) as called by peer_feed.py: def _peer_names(directory)
    fn readdir(dir: *mut c_void) -> *const c_char;
    // POSIX.1-2017, dirent.h: int closedir(DIR *) as called by peer_feed.py: def _peer_names(directory)
    fn closedir(dir: *mut c_void) -> i32;
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    // errno.h: int *__error(void) or int *__errno_location(void) as called by peer_feed.py: def _peer_names(directory)
    fn errno_location() -> *mut i32;
}

// peer_feed.py: def host_id()
pub(crate) fn hostname_buffer() -> io::Result<[u8; 1024]> {
    let mut name = [0u8; 1024];
    if unsafe { gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(name)
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
pub(crate) fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub(crate) fn status(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn rename_at(directory: &File, old: &OsStr, new: &OsStr) -> io::Result<()> {
    let fd = directory.as_raw_fd();
    let old = component(old)?;
    let new = component(new)?;
    status(unsafe { renameat(fd, old.as_ptr(), fd, new.as_ptr()) })
}

// scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
pub fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    let old =
        CString::new(source.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let new =
        CString::new(target.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    #[cfg(target_os = "macos")]
    const AT_FDCWD: i32 = -2;
    #[cfg(target_os = "linux")]
    const AT_FDCWD: i32 = -100;
    rename_exclusive(AT_FDCWD, &old, &new)
}

pub fn rename_no_replace_at(directory: &File, old: &OsStr, new: &OsStr) -> io::Result<()> {
    rename_exclusive(directory.as_raw_fd(), &component(old)?, &component(new)?)
}

fn rename_exclusive(fd: i32, old: &CStr, new: &CStr) -> io::Result<()> {
    status(unsafe {
        #[cfg(target_os = "macos")]
        {
            const RENAME_EXCL: u32 = 4;
            renameatx_np(fd, old.as_ptr(), fd, new.as_ptr(), RENAME_EXCL)
        }
        #[cfg(target_os = "linux")]
        {
            const RENAME_NOREPLACE: u32 = 1;
            renameat2(fd, old.as_ptr(), fd, new.as_ptr(), RENAME_NOREPLACE)
        }
    })
}

// peer_feed.py: def _sweep_own_temps(directory, host, now=None)
pub fn unlink_at(directory: &File, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    status(unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) })
}

// shutil.py: def _rmtree_safe_fd(stack, onexc)
pub fn rmdir_at(directory: &File, name: &OsStr) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    const AT_REMOVEDIR: i32 = 0x80;
    #[cfg(target_os = "linux")]
    const AT_REMOVEDIR: i32 = 0x200;
    let name = component(name)?;
    status(unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), AT_REMOVEDIR) })
}

// peer_link.py: def start(self)
fn create_socket(domain: i32, kind: i32) -> io::Result<i32> {
    #[cfg(target_os = "linux")]
    let kind = kind | super::O_CLOEXEC;
    let fd = unsafe { socket(domain, kind, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

// peer_link.py: def start(self)
pub(crate) fn socket_fd(domain: i32, kind: i32) -> io::Result<OwnedFd> {
    let fd = create_socket(domain, kind)?;
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(target_os = "macos")]
    super::replace_descriptor_flags(socket.as_raw_fd(), super::FD_CLOEXEC)?;
    Ok(socket)
}

// peer_link.py: def start(self)
pub(crate) fn bind_v4(fd: &impl AsRawFd, ip: [u8; 4], port: u16) -> io::Result<()> {
    let address = SockAddrIn {
        #[cfg(target_os = "macos")]
        len: size_of::<SockAddrIn>() as u8,
        family: 2,
        port: port.to_be(),
        address: ip,
        padding: [0; 8],
    };
    status(unsafe {
        bind(
            fd.as_raw_fd(),
            ptr::from_ref(&address),
            size_of::<SockAddrIn>() as u32,
        )
    })
}

struct Stream(*mut c_void);

impl Drop for Stream {
    // peer_feed.py: def _peer_names(directory)
    fn drop(&mut self) {
        unsafe { closedir(self.0) };
    }
}

// peer_feed.py: def _peer_names(directory)
fn stream(directory: &File) -> io::Result<Stream> {
    let mut handle = directory.try_clone()?;
    std::io::Seek::rewind(&mut handle)?;
    let dir = unsafe { fdopendir(handle.as_raw_fd()) };
    if dir.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = handle.into_raw_fd();
    Ok(Stream(dir))
}

// peer_feed.py: def _peer_names(directory)
pub(crate) fn clear_errno() {
    let errno = errno_pointer();
    unsafe { *errno = 0 };
}

// peer_feed.py: def _peer_names(directory)
fn errno_pointer() -> *mut i32 {
    unsafe { errno_location() }
}

// peer_feed.py: def _peer_names(directory)
fn next_entry(dir: &mut Stream) -> *const c_char {
    clear_errno();
    unsafe { readdir(dir.0) }
}

// peer_feed.py: def _peer_names(directory)
pub fn entries(directory: &File, limit: usize) -> io::Result<Vec<OsString>> {
    read_entries(directory, limit, |name, _| name)
}

// shutil.py: def _rmtree_safe_fd(stack, onexc)
pub(crate) fn read_entries<T>(
    directory: &File,
    limit: usize,
    map: impl Fn(OsString, u8) -> T,
) -> io::Result<Vec<T>> {
    #[cfg(target_os = "macos")]
    const NAME_OFFSET: usize = 21;
    #[cfg(target_os = "linux")]
    const NAME_OFFSET: usize = 19;
    let mut dir = stream(directory)?;
    let mut names = Vec::new();
    while names.len() < limit {
        let entry = next_entry(&mut dir);
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(0) {
                return Err(error);
            }
            break;
        }
        let name = unsafe { CStr::from_ptr(entry.wrapping_add(NAME_OFFSET)) }.to_bytes();
        if name != b"." && name != b".." {
            let kind = unsafe { *entry.wrapping_add(NAME_OFFSET - 1) } as u8;
            names.push(map(OsString::from_vec(name.to_vec()), kind));
        }
    }
    Ok(names)
}
