use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};

static CLOSED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
static RECORDED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
#[unsafe(link_section = "__DATA,__mod_init_func")]
pub static STATUS_STDIO_INIT: extern "C" fn() = record;

#[cfg(not(target_os = "macos"))]
#[cfg_attr(target_os = "linux", used)]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
static STATUS_STDIO_INIT: extern "C" fn() = record;

// agiw_status.py: def main(argv=None)
extern "C" fn record() {
    const EBADF: i32 = 9;
    for (fd, closed) in (0..3).zip(&CLOSED) {
        let missing =
            matches!(crate::descriptor_flags(fd), Err(e) if e.raw_os_error() == Some(EBADF));
        closed.store(missing, Ordering::Relaxed);
    }
    RECORDED.store(true, Ordering::Release);
}

// agiw_status.py: def main(argv=None)
pub fn was_closed(fd: BorrowedFd<'_>) -> std::io::Result<bool> {
    #[cfg(not(target_os = "macos"))]
    std::hint::black_box(&STATUS_STDIO_INIT);
    if !RECORDED.load(Ordering::Acquire) {
        return Err(std::io::Error::other(
            "standard descriptors were not recorded",
        ));
    }
    let Some(closed) = CLOSED.get(fd.as_raw_fd() as usize) else {
        return Ok(false);
    };
    Ok(closed.load(Ordering::Relaxed))
}
