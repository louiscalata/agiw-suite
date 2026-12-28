#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::ffi::{c_char, CStr, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;

use crate::at::{component, status};
pub use crate::at::{entries, rename_at, unlink_at};

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Default)]
struct Stat {
    dev: i32,
    mode: u16,
    nlink: u16,
    ino: u64,
    uid: u32,
    gid: u32,
    rdev: i32,
    atime: [i64; 2],
    mtime: [i64; 2],
    ctime: [i64; 2],
    birthtime: [i64; 2],
    size: i64,
    blocks: i64,
    blksize: i32,
    flags: u32,
    generation: u32,
    spare: i32,
    reserved: [i64; 2],
}

extern "C" {
    #[cfg(target_os = "macos")]
    #[cfg_attr(target_arch = "x86_64", link_name = "fstatat$INODE64")]
    // POSIX.1-2017, sys/stat.h: int fstatat(int, const char *, struct stat *, int) as called by peer_feed.py: def _peer_names(directory)
    fn fstatat(fd: i32, path: *const c_char, stat: *mut Stat, flags: i32) -> i32;
    #[cfg(target_os = "macos")]
    // Darwin sys/acl.h: acl_t acl_get_fd_np(int, acl_type_t) as called by peer_feed.py: def _fd_has_extended_acl(fd)
    fn acl_get_fd_np(fd: i32, kind: i32) -> *mut c_void;
    #[cfg(target_os = "macos")]
    // Darwin sys/acl.h: int acl_get_entry(acl_t, int, acl_entry_t *) as called by peer_feed.py: def _fd_has_extended_acl(fd)
    fn acl_get_entry(acl: *mut c_void, which: i32, entry: *mut *mut c_void) -> i32;
    #[cfg(target_os = "macos")]
    // Darwin sys/acl.h: int acl_free(void *) as called by peer_feed.py: def _fd_has_extended_acl(fd)
    fn acl_free(acl: *mut c_void) -> i32;
    // POSIX.1-2017, sys/stat.h: int mkdirat(int, const char *, mode_t) as called by peer_feed.py: def _open_dirs(root, parts, create_last=False)
    fn mkdirat(fd: i32, path: *const c_char, mode: Mode) -> i32;
    // POSIX.1-2017, unistd.h: int close(int) as called by peer_feed.py: def write_presence(doc, share_root, require_mount=None)
    fn close(fd: i32) -> i32;
}

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(target_os = "linux")]
type Mode = u32;

// peer_feed.py: def host_id()
pub fn hostname() -> io::Result<OsString> {
    let name = crate::at::hostname_buffer()?;
    let name = CStr::from_bytes_until_nul(&name).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(OsStr::from_bytes(name.to_bytes()).to_owned())
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
pub fn mkdir_at(directory: &File, name: &OsStr) -> io::Result<()> {
    mkdir_at_mode(directory, name, 0o700)
}

pub fn mkdir_at_mode(directory: &File, name: &OsStr, mode: u16) -> io::Result<()> {
    let name = component(name)?;
    #[cfg(target_os = "linux")]
    let mode = u32::from(mode);
    status(unsafe { mkdirat(directory.as_raw_fd(), name.as_ptr(), mode) })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub(super) fn opened_file(mut open: impl FnMut() -> i32) -> io::Result<File> {
    loop {
        let fd = open();
        if fd >= 0 {
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn create_at(directory: &File, name: &OsStr) -> io::Result<File> {
    create_at_mode(directory, name, 0o600)
}

pub fn create_at_mode(directory: &File, name: &OsStr, mode: i32) -> io::Result<File> {
    #[cfg(target_os = "macos")]
    const O_CREAT_EXCL: i32 = 0x0200 | 0x0800;
    #[cfg(target_os = "linux")]
    const O_CREAT_EXCL: i32 = 0o100 | 0o200;
    let flags = 1 | O_CREAT_EXCL | super::O_CLOEXEC | super::O_NOFOLLOW;
    open_at(directory, name, flags, mode)
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
pub fn blocking_read_at(directory: &File, name: &OsStr) -> io::Result<File> {
    open_at(directory, name, super::O_CLOEXEC | super::O_NOFOLLOW, 0)
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn open_at(directory: &File, name: &OsStr, flags: i32, mode: i32) -> io::Result<File> {
    let name = component(name)?;
    opened_file(|| unsafe { super::ffi::openat(directory.as_raw_fd(), name.as_ptr(), flags, mode) })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn finish_write(file: File) -> io::Result<()> {
    status(unsafe { close(file.into_raw_fd()) })
}

pub struct EntryInfo {
    pub dev: u64,
    pub ino: u64,
    pub regular: bool,
    pub directory: bool,
    pub symlink: bool,
    pub mtime: f64,
}

// peer_feed.py: def _peer_names(directory)
pub fn stat_at(directory: &File, name: &OsStr) -> io::Result<EntryInfo> {
    stat_path_at(directory, &component(name)?)
}

#[cfg(target_os = "macos")]
// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub(super) fn stat_path_at(directory: &File, name: &CStr) -> io::Result<EntryInfo> {
    const AT_SYMLINK_NOFOLLOW: i32 = 0x20;
    let mut info = Stat::default();
    status(unsafe {
        fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            &mut info,
            AT_SYMLINK_NOFOLLOW,
        )
    })?;
    Ok(EntryInfo {
        dev: info.dev as u64,
        ino: info.ino,
        regular: info.mode & 0o170000 == 0o100000,
        directory: info.mode & 0o170000 == 0o040000,
        symlink: info.mode & 0o170000 == 0o120000,
        mtime: info.mtime[0] as f64 + info.mtime[1] as f64 * 1e-9,
    })
}

#[cfg(target_os = "linux")]
// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub(super) fn stat_path_at(directory: &File, name: &CStr) -> io::Result<EntryInfo> {
    use std::os::unix::fs::MetadataExt;
    const O_PATH: i32 = 0o10000000;
    let flags = O_PATH | super::O_CLOEXEC | super::O_NOFOLLOW;
    let file =
        opened_file(|| unsafe { super::ffi::openat(directory.as_raw_fd(), name.as_ptr(), flags) })?;
    let info = file.metadata()?;
    Ok(EntryInfo {
        dev: info.dev(),
        ino: info.ino(),
        regular: info.is_file(),
        directory: info.is_dir(),
        symlink: info.is_symlink(),
        mtime: info.mtime() as f64 + info.mtime_nsec() as f64 * 1e-9,
    })
}

#[cfg(target_os = "macos")]
struct Acl(*mut c_void);

#[cfg(target_os = "macos")]
impl Drop for Acl {
    // peer_feed.py: def _fd_has_extended_acl(fd)
    fn drop(&mut self) {
        unsafe { acl_free(self.0) };
    }
}

#[cfg(target_os = "macos")]
// peer_feed.py: def _fd_has_extended_acl(fd)
fn has_entry(acl: Acl) -> bool {
    let mut entry = std::ptr::null_mut();
    unsafe { acl_get_entry(acl.0, 0, &mut entry) == 0 }
}

#[cfg(target_os = "macos")]
// peer_feed.py: def _fd_has_extended_acl(fd)
pub fn fd_has_extended_acl(file: &File) -> io::Result<bool> {
    crate::at::clear_errno();
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(error)
        };
    }
    Ok(has_entry(Acl(acl)))
}
