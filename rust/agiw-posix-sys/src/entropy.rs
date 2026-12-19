use std::io::{self, ErrorKind};

extern "C" {
    #[cfg(target_os = "macos")]
    // macOS SDK, sys/random.h: int getentropy(void *buffer, size_t size)
    fn getentropy(buffer: *mut u8, size: usize) -> i32;
    #[cfg(target_os = "linux")]
    // Linux sys/random.h: ssize_t getrandom(void *buffer, size_t size, unsigned int flags)
    fn getrandom(buffer: *mut u8, size: usize, flags: u32) -> isize;
}

#[cfg(target_os = "macos")]
// CPython 3.13, Python/bootstrap_hash.c: py_getentropy
fn read(buffer: &mut [u8]) -> io::Result<usize> {
    let size = buffer.len().min(256);
    if unsafe { getentropy(buffer.as_mut_ptr(), size) } == 0 {
        Ok(size)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
// CPython 3.13, Python/bootstrap_hash.c: py_getrandom
fn read(buffer: &mut [u8]) -> io::Result<usize> {
    let count = unsafe { getrandom(buffer.as_mut_ptr(), buffer.len(), 0) };
    if count < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count as usize)
    }
}

// CPython 3.13, Python/bootstrap_hash.c: _PyOS_URandom
pub fn fill(mut buffer: &mut [u8]) -> io::Result<()> {
    while !buffer.is_empty() {
        match read(buffer) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    // CPython 3.13, Python/bootstrap_hash.c: _PyOS_URandom
    fn fills_only_requested_bytes_across_chunks() {
        let mut data = [0; 578];
        super::fill(&mut data[..0]).unwrap();
        assert_eq!(data, [0; 578]);
        super::fill(&mut data[1..577]).unwrap();
        assert_eq!((data[0], data[577]), (0, 0));
        for chunk in data[1..577].chunks(256) {
            assert!(chunk.iter().any(|&b| b != 0));
        }
    }
}
