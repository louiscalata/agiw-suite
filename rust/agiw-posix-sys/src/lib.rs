#[cfg(not(unix))]
compile_error!("agiw-posix-sys targets Unix (macOS) hosts");

pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGTERM: i32 = 15;
#[cfg(target_os = "macos")]
pub const SIGSTOP: i32 = 17;
#[cfg(target_os = "macos")]
pub const SIGCONT: i32 = 19;
#[cfg(target_os = "linux")]
pub const SIGSTOP: i32 = 19;
#[cfg(target_os = "linux")]
pub const SIGCONT: i32 = 18;

#[cfg(target_os = "macos")]
pub const O_NONBLOCK: i32 = 0x0004;
#[cfg(target_os = "macos")]
pub const O_NOFOLLOW: i32 = 0x0100;
#[cfg(target_os = "macos")]
pub const O_DIRECTORY: i32 = 0x0010_0000;
#[cfg(target_os = "linux")]
pub const O_NONBLOCK: i32 = 0o4000;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const O_NOFOLLOW: i32 = 0o400_000;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const O_DIRECTORY: i32 = 0o200_000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub const O_DIRECTORY: i32 = 0o40_000;

mod ffi {
    extern "C" {
        // POSIX.1-2017, unistd.h: uid_t getuid(void)
        pub fn getuid() -> u32;
        // POSIX.1-2017, unistd.h: pid_t getppid(void)
        pub fn getppid() -> i32;
        // POSIX.1-2017, signal.h: int kill(pid_t pid, int sig)
        pub fn kill(pid: i32, sig: i32) -> i32;
        // POSIX.1-2017, signal.h: void (*signal(int sig, void (*func)(int)))(int)
        pub fn signal(sig: i32, func: extern "C" fn(i32)) -> usize;
        // POSIX.1-2017, unistd.h: void _exit(int status)
        pub fn _exit(status: i32) -> !;
    }
}

// POSIX.1-2017, unistd.h: uid_t getuid(void)
pub fn getuid() -> u32 {
    unsafe { ffi::getuid() }
}

// POSIX.1-2017, unistd.h: pid_t getppid(void)
pub fn getppid() -> i32 {
    unsafe { ffi::getppid() }
}

// POSIX.1-2017, signal.h: int kill(pid_t pid, int sig)
pub fn kill(pid: i32, sig: i32) -> std::io::Result<()> {
    let status = unsafe { ffi::kill(pid, sig) };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// POSIX.1-2017, unistd.h: void _exit(int status)
extern "C" fn exit_zero(_sig: i32) {
    unsafe { ffi::_exit(0) }
}

// CPython 3.13, Lib/socketserver.py: def serve_forever(self, poll_interval=0.5) as ended by KeyboardInterrupt in agiw/orchestrator_mcp.py: def main(argv)
pub fn exit_zero_on_sigint() {
    let previous = unsafe { ffi::signal(SIGINT, exit_zero) };
    assert_ne!(previous, usize::MAX, "signal(SIGINT) returned SIG_ERR");
}
