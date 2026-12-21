use crate::peer_feed::{opened_file, stat_path_at};
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub fn open_directory_at(parent: &File, path: &CStr) -> io::Result<File> {
    let flags = crate::O_DIRECTORY | crate::O_NOFOLLOW | crate::O_CLOEXEC;
    opened_file(|| unsafe { crate::ffi::openat(parent.as_raw_fd(), path.as_ptr(), flags) })
}

// pair_status.py: def _open_directory(path, *, dir_fd=None)
pub fn is_symlink_at(parent: &File, path: &CStr) -> bool {
    stat_path_at(parent, path).is_ok_and(|info| info.symlink)
}
