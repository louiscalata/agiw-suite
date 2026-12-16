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

#[cfg(target_os = "macos")]
#[repr(C)]
struct Statvfs {
    f_bsize: u64,
    f_frsize: u64,
    f_blocks: u32,
    f_bfree: u32,
    f_bavail: u32,
    f_files: u32,
    f_ffree: u32,
    f_favail: u32,
    f_fsid: u64,
    f_flag: u64,
    f_namemax: u64,
    spare: [u64; 8],
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct Statvfs {
    f_bsize: u64,
    f_frsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_favail: u64,
    f_fsid: u64,
    f_flag: u64,
    f_namemax: u64,
    spare: [u64; 8],
}

#[cfg(target_os = "macos")]
mod darwin {
    extern "C" {
        // macOS SDK, libproc.h: int proc_pidpath(int pid, void *buffer, uint32_t buffersize) as called by telemetry.py: def _listener_executable(pid: int) -> str | None
        pub fn proc_pidpath(pid: i32, buffer: *mut u8, buffersize: u32) -> i32;
        // macOS SDK, sys/sysctl.h: int sysctlbyname(const char *name, void *oldp, size_t *oldlenp, void *newp, size_t newlen)
        pub fn sysctlbyname(
            name: *const std::ffi::c_char,
            oldp: *mut u8,
            oldlenp: *mut usize,
            newp: *mut u8,
            newlen: usize,
        ) -> i32;
    }
}

mod ffi {
    extern "C" {
        // POSIX.1-2017, sys/statvfs.h: int statvfs(const char *restrict path, struct statvfs *restrict buf)
        pub fn statvfs(path: *const std::ffi::c_char, buf: *mut super::Statvfs) -> i32;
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
        // POSIX.1-2017, string.h: char *strerror(int errnum)
        pub fn strerror(errnum: i32) -> *const std::ffi::c_char;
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

// POSIX.1-2017, time.h: void tzset(void) as used by CPython 3.13, Modules/timemodule.c: time.tzset()
fn tzset() {
    unsafe { ffi::tzset() };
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
    tzset();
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

// POSIX.1-2017, sys/statvfs.h: int statvfs(const char *restrict path, struct statvfs *restrict buf) as read by CPython 3.13, Modules/posixmodule.c: static PyObject * os_statvfs_impl(PyObject *module, path_t *path)
pub fn statvfs_available(path: &std::path::Path) -> std::io::Result<u128> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut info = Statvfs {
        f_bsize: 0,
        f_frsize: 0,
        f_blocks: 0,
        f_bfree: 0,
        f_bavail: 0,
        f_files: 0,
        f_ffree: 0,
        f_favail: 0,
        f_fsid: 0,
        f_flag: 0,
        f_namemax: 0,
        spare: [0; 8],
    };
    let status = unsafe { ffi::statvfs(name.as_ptr(), &mut info) };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(u128::from(info.f_bavail) * u128::from(info.f_frsize))
}

#[cfg(target_os = "macos")]
// macOS SDK, sys/sysctl.h: int sysctlbyname(const char *name, void *oldp, size_t *oldlenp, void *newp, size_t newlen) as called by agiw-suite mem_guard.py: def _ctypes_sysctl(name, size)
pub fn sysctl_by_name(name: &str, size: usize) -> Option<Vec<u8>> {
    let key = std::ffi::CString::new(name).ok()?;
    let mut buffer = vec![0_u8; size];
    let mut length = size;
    let status = unsafe {
        darwin::sysctlbyname(
            key.as_ptr(),
            buffer.as_mut_ptr(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    buffer.truncate(length);
    Some(buffer)
}

#[cfg(not(target_os = "macos"))]
// agiw-suite mem_guard.py: def _ctypes_sysctl(name, size)
pub fn sysctl_by_name(_name: &str, _size: usize) -> Option<Vec<u8>> {
    None
}

// POSIX.1-2017, string.h: char *strerror(int errnum) as used by CPython 3.13, Modules/posixmodule.c: os.strerror(code)
fn strerror_ptr(errnum: i32) -> *const std::ffi::c_char {
    unsafe { ffi::strerror(errnum) }
}

// CPython 3.13, Modules/posixmodule.c: os.strerror(code)
pub fn strerror(errnum: i32) -> String {
    let text = strerror_ptr(errnum);
    assert!(!text.is_null(), "strerror returned NULL");
    unsafe { std::ffi::CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "macos")]
// telemetry.py: def _listener_executable(pid: int) -> str | None
pub fn proc_pidpath(pid: i32) -> Option<String> {
    let mut path = [0_u8; 4096];
    let size = unsafe { darwin::proc_pidpath(pid, path.as_mut_ptr(), path.len() as u32) };
    if size <= 0 {
        return None;
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&path).ok()?;
    path.to_str().ok().map(str::to_owned)
}

#[cfg(not(target_os = "macos"))]
// telemetry.py: def _listener_executable(pid: int) -> str | None
pub fn proc_pidpath(_pid: i32) -> Option<String> {
    None
}
