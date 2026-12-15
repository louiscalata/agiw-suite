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

#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const u8,
}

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
        // POSIX.1-2017, time.h: void tzset(void)
        pub fn tzset();
        // POSIX.1-2017, time.h: struct tm *localtime_r(const time_t *restrict timer, struct tm *restrict result)
        pub fn localtime_r(timer: *const i64, result: *mut super::Tm) -> *mut super::Tm;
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

// POSIX.1-2017, time.h: struct tm *localtime_r(const time_t *restrict timer, struct tm *restrict result) as read by CPython 3.13, Modules/timemodule.c: static PyObject * time_localtime(PyObject *module, PyObject *args)
pub fn utc_offset(epoch: i64) -> Option<i64> {
    let mut result = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    unsafe { ffi::tzset() };
    let filled = unsafe { ffi::localtime_r(&epoch, &mut result) };
    (!filled.is_null()).then_some(result.tm_gmtoff)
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
