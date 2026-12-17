use std::ffi::{c_char, c_void, CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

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
    // POSIX.1-2017, unistd.h: int gethostname(char *, size_t) as called by peer_feed.py: def host_id()
    fn gethostname(name: *mut c_char, size: usize) -> i32;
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
    // errno.h: int * __error(void) or int *__errno_location(void) as called by peer_feed.py: def _peer_names(directory)
    fn errno_location() -> *mut i32;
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
    // POSIX.1-2017, unistd.h: int unlinkat(int, const char *, int) as called by peer_feed.py: def _sweep_own_temps(directory, host, now=None)
    fn unlinkat(fd: i32, path: *const c_char, flags: i32) -> i32;
    // POSIX.1-2017, stdio.h: int renameat(int, const char *, int, const char *) as called by peer_feed.py: def write_presence(doc, share_root, require_mount=None)
    fn renameat(fd: i32, old: *const c_char, new_fd: i32, new: *const c_char) -> i32;
    // POSIX.1-2017, unistd.h: int close(int) as called by peer_feed.py: def write_presence(doc, share_root, require_mount=None)
    fn close(fd: i32) -> i32;
}

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(target_os = "linux")]
type Mode = u32;

// peer_feed.py: def host_id()
pub fn hostname() -> io::Result<OsString> {
    let mut name = [0u8; 1024];
    status(unsafe { gethostname(name.as_mut_ptr().cast(), name.len()) })?;
    let name = CStr::from_bytes_until_nul(&name).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(OsStr::from_bytes(name.to_bytes()).to_owned())
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn status(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

// peer_feed.py: def _open_dirs(root, parts, create_last=False)
pub fn mkdir_at(directory: &File, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    status(unsafe { mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) })
}

// peer_feed.py: def _sweep_own_temps(directory, host, now=None)
pub fn unlink_at(directory: &File, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    status(unsafe { unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn rename_at(directory: &File, old: &OsStr, new: &OsStr) -> io::Result<()> {
    let fd = directory.as_raw_fd();
    let old = component(old)?;
    let new = component(new)?;
    status(unsafe { renameat(fd, old.as_ptr(), fd, new.as_ptr()) })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn opened_file(fd: i32) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn create_at(directory: &File, name: &OsStr) -> io::Result<File> {
    #[cfg(target_os = "macos")]
    const O_CREAT_EXCL: i32 = 0x0200 | 0x0800;
    #[cfg(target_os = "linux")]
    const O_CREAT_EXCL: i32 = 0o100 | 0o200;
    let flags = 1 | O_CREAT_EXCL | super::O_CLOEXEC | super::O_NOFOLLOW;
    let name = component(name)?;
    opened_file(unsafe {
        super::ffi::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o600_i32)
    })
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
pub fn finish_write(file: File) -> io::Result<()> {
    status(unsafe { close(file.into_raw_fd()) })
}

pub struct EntryInfo {
    pub dev: u64,
    pub ino: u64,
    pub regular: bool,
    pub mtime: f64,
}

#[cfg(target_os = "macos")]
// peer_feed.py: def _peer_names(directory)
pub fn stat_at(directory: &File, name: &OsStr) -> io::Result<EntryInfo> {
    const AT_SYMLINK_NOFOLLOW: i32 = 0x20;
    let name = component(name)?;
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
        mtime: info.mtime[0] as f64 + info.mtime[1] as f64 * 1e-9,
    })
}

#[cfg(target_os = "linux")]
// peer_feed.py: def _peer_names(directory)
pub fn stat_at(directory: &File, name: &OsStr) -> io::Result<EntryInfo> {
    use std::os::unix::fs::MetadataExt;
    const O_PATH: i32 = 0o10000000;
    let flags = O_PATH | super::O_CLOEXEC | super::O_NOFOLLOW;
    let name = component(name)?;
    let file =
        opened_file(unsafe { super::ffi::openat(directory.as_raw_fd(), name.as_ptr(), flags) })?;
    let info = file.metadata()?;
    Ok(EntryInfo {
        dev: info.dev(),
        ino: info.ino(),
        regular: info.is_file(),
        mtime: info.mtime() as f64 + info.mtime_nsec() as f64 * 1e-9,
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
    let handle = super::openat_read(directory, OsStr::new("."), true)?;
    let dir = unsafe { fdopendir(handle.as_raw_fd()) };
    if dir.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = handle.into_raw_fd();
    Ok(Stream(dir))
}

// peer_feed.py: def _peer_names(directory)
fn clear_errno() {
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
            names.push(OsString::from_vec(name.to_vec()));
        }
    }
    Ok(names)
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
    clear_errno();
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
