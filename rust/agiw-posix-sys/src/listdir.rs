use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;

#[cfg(target_os = "macos")]
use super::read_directory_entries;

#[cfg(target_os = "linux")]
extern "C" {
    // Linux getdents64(2): ssize_t getdents64(int fd, void *dirp, size_t count) for freeze_build_inputs.py: def open_input(name)
    fn getdents64(fd: i32, buffer: *mut u8, size: usize) -> isize;
}

#[cfg(target_os = "linux")]
// freeze_build_inputs.py: def open_input(name)
fn read_directory_entries(fd: i32, buffer: &mut [u8], _base: &mut i64) -> io::Result<usize> {
    let result = unsafe { getdents64(fd, buffer.as_mut_ptr(), buffer.len()) };
    usize::try_from(result).map_err(|_| io::Error::last_os_error())
}

// freeze_build_inputs.py: def open_input(name)
pub fn listdir(directory: &File) -> io::Result<Vec<OsString>> {
    #[cfg(target_os = "macos")]
    const NAME: usize = 21;
    #[cfg(target_os = "linux")]
    const NAME: usize = 19;
    let stream = super::openat_read(directory, ".".as_ref(), true)?;
    let mut names = Vec::new();
    let mut buffer = [0; 16384];
    let mut base = 0;
    loop {
        let size = read_directory_entries(stream.as_raw_fd(), &mut buffer, &mut base)?;
        if size == 0 {
            return Ok(names);
        }
        let mut entries = &buffer[..size];
        while !entries.is_empty() {
            if entries.len() <= NAME {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let length = usize::from(u16::from_ne_bytes([entries[16], entries[17]]));
            let field = entries
                .get(NAME..length)
                .ok_or(io::ErrorKind::InvalidData)?;
            let end = field
                .iter()
                .position(|&b| b == 0)
                .ok_or(io::ErrorKind::InvalidData)?;
            let name = &field[..end];
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name.to_vec()));
            }
            entries = &entries[length..];
        }
    }
}
