extern "C" {
    // POSIX.1-2017, unistd.h: uid_t geteuid(void) as called by server.py: def mac_online_code_controls_enabled()
    fn geteuid() -> u32;
}

// server.py: def mac_online_code_controls_enabled()
pub fn effective_uid() -> u32 {
    unsafe { geteuid() }
}

// server.py: def main()
fn register(sig: i32) -> std::io::Result<()> {
    let previous = unsafe { super::ffi::signal(sig, super::record_interrupt) };
    if previous == usize::MAX {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// server.py: def main()
pub fn record_shutdown() -> std::io::Result<()> {
    super::INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
    register(super::SIGTERM)?;
    register(super::SIGINT)
}

extern "C" {
    // POSIX.1-2017, sys/socket.h: int listen(int socket, int backlog) as called by server.py: def __init__(self, address, store, **options)
    fn listen(socket: i32, backlog: i32) -> i32;
}

// server.py: def __init__(self, address, store, **options)
pub fn set_backlog(listener: &std::net::TcpListener) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    if unsafe { listen(listener.as_raw_fd(), 8) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
