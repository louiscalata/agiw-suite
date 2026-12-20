use crate::at::status;
pub use crate::at::{rmdir_at, unlink_at};
use crate::peer_feed::stat_at;
use std::ffi::{c_char, CString, OsString};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(target_os = "linux")]
type Mode = u32;

extern "C" {
    #[cfg(target_os = "macos")]
    // tempfile.py: def _resetflags(path)
    fn lchflags(path: *const c_char, flags: u32) -> i32;
    // tempfile.py: def _resetperms_at(name, dir_fd, path)
    fn fchmodat(fd: i32, name: *const c_char, mode: Mode, flags: i32) -> i32;
}

// shutil.py: def _rmtree_safe_fd(stack, onexc)
pub fn scandir(directory: &File) -> io::Result<Vec<(OsString, bool)>> {
    const DT_UNKNOWN: u8 = 0;
    const DT_DIR: u8 = 4;
    crate::at::read_entries(directory, usize::MAX, |name, kind| {
        let is_dir = kind == DT_DIR
            || (kind == DT_UNKNOWN && stat_at(directory, &name).is_ok_and(|info| info.directory));
        (name, is_dir)
    })
}

#[cfg(target_os = "macos")]
// tempfile.py: def _resetflags(path)
pub fn reset_flags(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    status(unsafe { lchflags(path.as_ptr(), 0) })
}

// tempfile.py: def _resetperms_at(name, dir_fd, path)
pub fn reset_perms_at(parent: Option<&File>, path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    const AT_FDCWD: i32 = -2;
    #[cfg(target_os = "macos")]
    const AT_SYMLINK_NOFOLLOW: i32 = 0x20;
    #[cfg(target_os = "linux")]
    const AT_FDCWD: i32 = -100;
    #[cfg(target_os = "linux")]
    const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    #[cfg(target_os = "macos")]
    reset_flags(path)?;
    let (fd, name) = if let Some(dir) = parent {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        #[cfg(target_os = "linux")]
        if stat_at(dir, name)?.symlink {
            return Ok(());
        }
        (dir.as_raw_fd(), crate::at::component(name)?)
    } else {
        #[cfg(target_os = "linux")]
        if path.is_symlink() {
            return Ok(());
        }
        (AT_FDCWD, CString::new(path.as_os_str().as_bytes())?)
    };
    status(unsafe { fchmodat(fd, name.as_ptr(), 0o700, AT_SYMLINK_NOFOLLOW) })
}
