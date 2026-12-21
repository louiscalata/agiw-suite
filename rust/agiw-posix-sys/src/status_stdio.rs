use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};

static CLOSED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];

#[macro_export]
macro_rules! record_status_stdio {
    () => {
        #[used]
        #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
        #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
        static STATUS_STDIO_INIT: extern "C" fn() = $crate::status_stdio::record;
    };
}

// agiw_status.py: def main(argv=None)
pub extern "C" fn record() {
    const EBADF: i32 = 9;
    for (fd, closed) in (0..3).zip(&CLOSED) {
        let missing = crate::descriptor_flags(fd).is_err_and(|e| e.raw_os_error() == Some(EBADF));
        closed.store(missing, Ordering::Relaxed);
    }
}

// agiw_status.py: def main(argv=None)
pub fn was_closed(fd: BorrowedFd<'_>) -> bool {
    CLOSED
        .get(fd.as_raw_fd() as usize)
        .is_some_and(|closed| closed.load(Ordering::Relaxed))
}
