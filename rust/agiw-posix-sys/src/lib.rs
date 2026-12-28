#[cfg(not(unix))]
compile_error!("agiw-posix-sys targets Unix (macOS) hosts");

use std::os::unix::process::CommandExt;

pub mod at;
pub mod entropy;
pub mod gap_getpass;
pub mod gap_owner_names;
pub mod gap_signals;
pub mod gap_tcp_probe;
#[cfg(target_os = "macos")]
pub mod libproc;
pub mod listdir;
pub mod online_code_repair;
pub mod pair_status;
mod passwd;
pub mod peer_feed;
pub mod peer_socket;
pub mod server;
pub mod status_stdio;
pub mod subprocess;
pub mod tempfile;
pub use passwd::passwd_home;

pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGTERM: i32 = 15;
const F_GETFD: i32 = 1;
const F_SETFD: i32 = 2;
const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const FD_CLOEXEC: i32 = 1;
const X_OK: i32 = 1;
#[cfg(target_os = "linux")]
const CS_PATH: i32 = 0;
#[cfg(target_os = "macos")]
const CS_PATH: i32 = 1;
#[cfg(target_os = "linux")]
const SC_OPEN_MAX: i32 = 4;
#[cfg(target_os = "linux")]
const CLOSE_RANGE_CLOEXEC: i32 = 4;
#[cfg(target_os = "macos")]
const SEEK_SET: i32 = 0;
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
#[cfg(target_os = "macos")]
const O_CLOEXEC: i32 = 0x0100_0000;
#[cfg(target_os = "linux")]
const O_CLOEXEC: i32 = 0o2_000_000;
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

const P_PID: i32 = 1;
const WNOHANG: i32 = 1;
const WEXITED: i32 = 4;
#[cfg(target_os = "macos")]
const WNOWAIT: i32 = 0x20;
#[cfg(target_os = "linux")]
const WNOWAIT: i32 = 0x0100_0000;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_DUMPED: i32 = 3;
const POLLIN: i16 = 1;

#[repr(C)]
#[derive(Default)]
struct ChildInfo {
    signo: i32,
    errno: i32,
    code: i32,
    #[cfg(target_os = "linux")]
    alignment: i32,
    pid: i32,
    uid: u32,
    status: i32,
    #[cfg(target_os = "macos")]
    rest: [u64; 10],
    #[cfg(target_os = "linux")]
    rest: [u64; 12],
}

#[cfg(target_os = "macos")]
type PollCount = u32;
#[cfg(target_os = "linux")]
type PollCount = usize;

#[repr(C)]
#[derive(Default)]
struct SigAction {
    handler: usize,
    #[cfg(target_os = "macos")]
    mask: u32,
    #[cfg(target_os = "linux")]
    mask: [u64; 16],
    flags: i32,
    #[cfg(target_os = "linux")]
    restorer: usize,
}

#[repr(C)]
#[derive(Default)]
struct WinSize {
    rows: u16,
    cols: u16,
    xpixel: u16,
    ypixel: u16,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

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
        // POSIX.1-2017, unistd.h: off_t lseek(int fildes, off_t offset, int whence) as called for telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
        // Darwin libSystem: ssize_t __getdirentries64(int fd, void *buf, size_t bufsize, off_t *basep) as called for telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn __getdirentries64(fd: i32, buf: *mut u8, bufsize: usize, basep: *mut i64) -> isize;
        // macOS SDK, sys/sysctl.h: int sysctlbyname(const char *name, void *oldp, size_t *oldlenp, void *newp, size_t newlen)
        pub fn sysctlbyname(
            name: *const std::ffi::c_char,
            oldp: *mut u8,
            oldlenp: *mut usize,
            newp: *mut u8,
            newlen: usize,
        ) -> i32;
    }

    #[link(name = "proc")]
    extern "C" {
        // macOS SDK, libproc.h: int proc_pidpath(int pid, void *buffer, uint32_t buffersize) as called by telemetry.py: def _listener_executable(pid: int) -> str | None
        pub fn proc_pidpath(pid: i32, buffer: *mut u8, buffer_size: u32) -> i32;
    }
}

#[cfg(any(target_os = "macos", target_env = "musl"))]
type Pthread = *mut std::ffi::c_void;
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
type Pthread = std::ffi::c_ulong;

mod ffi {
    extern "C" {
        // POSIX.1-2017, fcntl.h: int openat(int fd, const char *path, int oflag, ...) as called by eci_tuning.py: def _read_dataset(source, expected)
        pub fn openat(fd: i32, path: *const std::ffi::c_char, oflag: i32, ...) -> i32;
        // POSIX.1-2017, sys/statvfs.h: int statvfs(const char *restrict path, struct statvfs *restrict buf)
        pub fn statvfs(path: *const std::ffi::c_char, buf: *mut super::Statvfs) -> i32;
        // POSIX.1-2017, unistd.h: uid_t getuid(void)
        pub fn getuid() -> u32;
        // POSIX.1-2017, unistd.h: pid_t getppid(void)
        pub fn getppid() -> i32;
        // POSIX.1-2017, pthread.h: pthread_t pthread_self(void)
        pub fn pthread_self() -> super::Pthread;
        // POSIX.1-2017, signal.h: int kill(pid_t pid, int sig)
        pub fn kill(pid: i32, sig: i32) -> i32;
        // POSIX.1-2017, sys/wait.h: int waitid(idtype_t, id_t, siginfo_t *, int) as called for telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn waitid(kind: i32, id: u32, info: *mut super::ChildInfo, flags: i32) -> i32;
        // Unix sys/ioctl.h: int ioctl(int fd, unsigned long request, ...) as used by CPython 3.13, Lib/shutil.py: def get_terminal_size(fallback=(80, 24))
        pub fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        // POSIX.1-2017, poll.h: int poll(struct pollfd *, nfds_t, int) as called for telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
        pub fn poll(fds: *mut super::PollFd, count: super::PollCount, timeout: i32) -> i32;
        // POSIX.1-2017, fcntl.h: int fcntl(int fildes, int cmd, ...) as called by telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn fcntl(fd: i32, command: i32, ...) -> i32;
        // POSIX.1-2017, unistd.h: pid_t setsid(void) as called by telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn setsid() -> i32;
        #[cfg(target_os = "linux")]
        // POSIX.1-2017, unistd.h: long sysconf(int name) as called by telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn sysconf(name: i32) -> i64;
        // POSIX.1-2017, unistd.h: int access(const char *path, int amode) as called by telemetry.py: def _find_lms() -> str | None
        pub fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
        // POSIX.1-2017, unistd.h: size_t confstr(int name, char *buf, size_t len) as called by telemetry.py: def _find_lms() -> str | None
        pub fn confstr(name: i32, buffer: *mut std::ffi::c_char, length: usize) -> usize;
        #[cfg(target_os = "linux")]
        // Linux man-pages 6.15, close_range(2): int close_range(unsigned int first, unsigned int last, int flags) as called by telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
        pub fn close_range(first: u32, last: u32, flags: i32) -> i32;
        // POSIX.1-2017, signal.h: int sigaction(int sig, const struct sigaction *act, struct sigaction *oldact) as used by mem_guard.py: def _cmd_watch(ctx, interval, ticks)
        pub fn sigaction(
            sig: i32,
            action: *const super::SigAction,
            old: *mut super::SigAction,
        ) -> i32;
        // POSIX.1-2017, signal.h: void (*signal(int sig, void (*func)(int)))(int)
        pub fn signal(sig: i32, func: extern "C" fn(i32)) -> usize;
        // POSIX.1-2017, time.h: void tzset(void)
        pub fn tzset();
        // POSIX.1-2017, time.h: struct tm *localtime_r(const time_t *restrict timer, struct tm *restrict result)
        pub fn localtime_r(timer: *const i64, result: *mut super::Tm) -> *mut super::Tm;
        // POSIX.1-2017, unistd.h: ssize_t read(int fildes, void *buf, size_t nbyte)
        pub fn read(fd: i32, buf: *mut std::ffi::c_void, count: usize) -> isize;
        // POSIX.1-2017, unistd.h: int close(int fildes)
        pub fn close(fd: i32) -> i32;
        // POSIX.1-2017, unistd.h: void _exit(int status)
        pub fn _exit(status: i32) -> !;
        // POSIX.1-2017, string.h: char *strerror(int errnum)
        pub fn strerror(errnum: i32) -> *const std::ffi::c_char;
    }
}

// eci_tuning.py: def _read_dataset(source, expected)
fn read_descriptor_at(parent: &std::fs::File, name: &std::ffi::CStr, directory: bool) -> i32 {
    use std::os::fd::AsRawFd;
    let flags = O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK | if directory { O_DIRECTORY } else { 0 };
    unsafe { ffi::openat(parent.as_raw_fd(), name.as_ptr(), flags) }
}

// eci_tuning.py: def _read_dataset(source, expected)
pub fn openat_read(
    parent: &std::fs::File,
    name: &std::ffi::OsStr,
    directory: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().contains(&b'/') || name == ".." {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    peer_feed::opened_file(|| read_descriptor_at(parent, &name, directory))
}

// POSIX.1-2017, unistd.h: uid_t getuid(void)
pub fn getuid() -> u32 {
    unsafe { ffi::getuid() }
}

// eci_fast_check_adapter.py: def safe_text(value)
pub fn gethostname() -> std::io::Result<String> {
    let name = at::hostname_buffer()?;
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    Ok(String::from_utf8_lossy(&name[..end]).into_owned())
}

// POSIX.1-2017, unistd.h: pid_t getppid(void)
pub fn getppid() -> i32 {
    unsafe { ffi::getppid() }
}

// POSIX.1-2017, pthread.h: pthread_t pthread_self(void)
pub fn pthread_self() -> usize {
    unsafe { ffi::pthread_self() as usize }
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

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub fn peek_exit_code(child: &std::process::Child) -> std::io::Result<Option<i32>> {
    peek_pid_exit_code(child.id())
}

/// Inspect one child without consuming its exit status.
pub fn peek_pid_exit_code(pid: u32) -> std::io::Result<Option<i32>> {
    let mut info = ChildInfo::default();
    let flags = WEXITED | WNOHANG | WNOWAIT;
    let result = unsafe { ffi::waitid(P_PID, pid, &mut info, flags) };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if info.pid == 0 {
        return Ok(None);
    }
    match info.code {
        CLD_EXITED => Ok(Some(info.status)),
        CLD_KILLED | CLD_DUMPED => Ok(Some(-info.status)),
        _ => panic!("unexpected child status"),
    }
}

// CPython 3.13, Lib/shutil.py: def get_terminal_size(fallback=(80, 24))
pub fn terminal_columns(output: &impl std::os::fd::AsFd) -> Option<u16> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
    let mut size = WinSize::default();
    let fd = output.as_fd().as_raw_fd();
    let status = unsafe { ffi::ioctl(fd, TIOCGWINSZ, std::ptr::from_mut(&mut size)) };
    (status == 0 && size.cols > 0).then_some(size.cols)
}

// telemetry.py: def _bounded_lms_json(arguments: list[str], limit: int, *, timeout: float = _LMS_COMMAND_TIMEOUT) -> Any
pub fn pipe_ready(pipe: &impl std::os::fd::AsFd) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    poll_readable(pipe.as_fd().as_raw_fd(), 0)
}

// CPython 3.13, Lib/getpass.py: def _raw_input(prompt="", stream=None, input=None)
fn poll_readable(fd: i32, timeout_ms: i32) -> std::io::Result<bool> {
    let mut fd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    let ready = unsafe { ffi::poll(&mut fd, 1, timeout_ms) };
    if ready < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(ready != 0)
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn file_status_flags(fd: i32) -> std::io::Result<i32> {
    let flags = unsafe { ffi::fcntl(fd, F_GETFL) };
    if flags == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(flags)
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn replace_file_status_flags(fd: i32, flags: i32) -> std::io::Result<()> {
    let status = unsafe { ffi::fcntl(fd, F_SETFL, flags) };
    if status == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub fn set_nonblocking<F>(descriptor: &F) -> std::io::Result<()>
where
    F: std::os::fd::AsFd,
{
    use std::os::fd::AsRawFd;
    let fd = descriptor.as_fd().as_raw_fd();
    replace_file_status_flags(fd, file_status_flags(fd)? | O_NONBLOCK)
}

// telemetry.py: def _find_lms() -> str | None
pub fn access_executable(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    (unsafe { ffi::access(path.as_ptr(), X_OK) }) == 0
}

// telemetry.py: def _find_lms() -> str | None
pub fn default_search_path() -> Option<std::ffi::OsString> {
    search_path_with(read_search_path)
}

// telemetry.py: def _find_lms() -> str | None
fn read_search_path(buffer: &mut [u8]) -> usize {
    unsafe { ffi::confstr(CS_PATH, buffer.as_mut_ptr().cast(), buffer.len()) }
}

// telemetry.py: def _find_lms() -> str | None
fn search_path_with(mut read: impl FnMut(&mut [u8]) -> usize) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0_u8; 256];
    loop {
        let length = read(&mut buffer);
        if length == 0 {
            return None;
        }
        if length <= buffer.len() {
            buffer.truncate(length - 1);
            return Some(std::ffi::OsString::from_vec(buffer));
        }
        buffer.resize(length, 0);
    }
}

#[cfg(target_os = "macos")]
// telemetry.py: def _listener_executable(pid: int) -> str | None
pub fn process_path(pid: i32) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0_u8; 4096];
    let status = unsafe { darwin::proc_pidpath(pid, buffer.as_mut_ptr(), buffer.len() as u32) };
    if status <= 0 {
        return None;
    }
    let length = buffer
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(buffer.len());
    buffer.truncate(length);
    Some(std::ffi::OsString::from_vec(buffer))
}

#[cfg(not(target_os = "macos"))]
// telemetry.py: def _listener_executable(pid: int) -> str | None
pub fn process_path(_pid: i32) -> Option<std::ffi::OsString> {
    None
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn descriptor_flags(fd: i32) -> std::io::Result<i32> {
    let flags = unsafe { ffi::fcntl(fd, F_GETFD) };
    if flags == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(flags)
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn replace_descriptor_flags(fd: i32, flags: i32) -> std::io::Result<()> {
    let status = unsafe { ffi::fcntl(fd, F_SETFD, flags) };
    if status == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn create_session() -> std::io::Result<()> {
    let session = unsafe { ffi::setsid() };
    if session == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
pub fn set_inheritable<F>(descriptor: &F) -> std::io::Result<()>
where
    F: std::os::fd::AsFd,
{
    use std::os::fd::AsRawFd;
    let fd = descriptor.as_fd().as_raw_fd();
    replace_descriptor_flags(fd, descriptor_flags(fd)? & !FD_CLOEXEC)
}

// CPython 3.13, Modules/_posixsubprocess.c: child_exec pass_fds
pub fn keep_inheritable(fd: i32) -> std::io::Result<()> {
    replace_descriptor_flags(fd, descriptor_flags(fd)? & !FD_CLOEXEC)
}

pub fn fd_is_open(fd: i32) -> bool {
    descriptor_flags(fd).is_ok()
}

// free_pool_call.py: def _read_inherited_key()
pub fn read_and_close(fd: i32, limit: usize) -> std::io::Result<Vec<u8>> {
    let result = (|| {
        let mut data = Vec::new();
        let mut buf = [0_u8; 512];
        loop {
            let count = unsafe { ffi::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if count < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if count == 0 {
                return Ok(data);
            }
            data.extend_from_slice(&buf[..count as usize]);
            if data.len() > limit {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
        }
    })();
    let _ = unsafe { ffi::close(fd) };
    result
}

#[cfg(target_os = "linux")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn open_descriptor_limit() -> i64 {
    unsafe { ffi::sysconf(SC_OPEN_MAX) }
}

#[cfg(target_os = "linux")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn mark_descriptor_range_close_on_exec(limit: i32) -> std::io::Result<()> {
    for fd in 3..limit {
        if let Ok(flags) = descriptor_flags(fd) {
            replace_descriptor_flags(fd, flags | FD_CLOEXEC)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn close_range_on_exec() -> std::io::Result<()> {
    let status = unsafe { ffi::close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC) };
    if status == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn rewind_directory(fd: i32) -> std::io::Result<()> {
    if unsafe { darwin::lseek(fd, 0, SEEK_SET) } == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn read_directory_entries(fd: i32, buffer: &mut [u8], base: &mut i64) -> std::io::Result<usize> {
    let count = unsafe { darwin::__getdirentries64(fd, buffer.as_mut_ptr(), buffer.len(), base) };
    if count < 0 {
        Err(std::io::Error::last_os_error())
    } else if count as usize > buffer.len() {
        Err(std::io::Error::from(std::io::ErrorKind::InvalidData))
    } else {
        Ok(count as usize)
    }
}

#[cfg(target_os = "macos")]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn mark_descriptors_close_on_exec(directory: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    rewind_directory(directory.as_raw_fd())?;
    let mut buffer = [0_u8; 16_384];
    let mut base = 0_i64;
    loop {
        let count = read_directory_entries(directory.as_raw_fd(), &mut buffer, &mut base)?;
        if count == 0 {
            return Ok(());
        }
        let mut offset = 0;
        while offset < count {
            if offset + 21 > count {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            let record_length = usize::from(u16::from_ne_bytes([
                buffer[offset + 16],
                buffer[offset + 17],
            ]));
            let name_length = usize::from(u16::from_ne_bytes([
                buffer[offset + 18],
                buffer[offset + 19],
            ]));
            if record_length < 21
                || offset + record_length > count
                || 21 + name_length > record_length
            {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            let name = &buffer[offset + 21..offset + 21 + name_length];
            if let Ok(fd) = std::str::from_utf8(name).unwrap_or("").parse::<i32>() {
                if fd > 2 {
                    if let Ok(flags) = descriptor_flags(fd) {
                        replace_descriptor_flags(fd, flags | FD_CLOEXEC)?;
                    }
                }
            }
            offset += record_length;
        }
    }
}

#[cfg(any(target_os = "linux", test))]
// telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
fn mark_linux_descriptors(
    limit: i64,
    close_range: impl FnOnce() -> std::io::Result<()>,
    fallback: impl FnOnce(i32) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match close_range() {
        Err(error) if matches!(error.raw_os_error(), Some(1 | 22 | 38)) => {
            let limit = i32::try_from(limit)
                .ok()
                .filter(|value| *value > 3)
                .ok_or(error)?;
            fallback(limit)
        }
        result => result,
    }
}

// CPython 3.13, Modules/_posixsubprocess.c: child_exec
pub fn start_new_session(command: &mut std::process::Command) -> std::io::Result<()> {
    unsafe { command.pre_exec(create_session) };
    close_fds(command)
}

#[cfg(target_os = "macos")]
// CPython 3.13, Modules/_posixsubprocess.c: _close_open_fds
fn close_fds(command: &mut std::process::Command) -> std::io::Result<()> {
    let directory = std::fs::File::open("/dev/fd")?;
    unsafe { command.pre_exec(move || mark_descriptors_close_on_exec(&directory)) };
    Ok(())
}

#[cfg(target_os = "linux")]
// CPython 3.13, Modules/_posixsubprocess.c: _close_open_fds
fn close_fds(command: &mut std::process::Command) -> std::io::Result<()> {
    let limit = open_descriptor_limit();
    unsafe {
        command.pre_exec(move || {
            mark_linux_descriptors(
                limit,
                close_range_on_exec,
                mark_descriptor_range_close_on_exec,
            )
        })
    };
    Ok(())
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

// The fleet worker runs one analyzer at a time, outside its foreground group.
static ANALYZER_GROUP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

pub struct AnalyzerGroup(i32);

impl AnalyzerGroup {
    pub fn track(child: &std::process::Child) -> Self {
        let group = i32::try_from(child.id()).expect("child pid");
        ANALYZER_GROUP.store(group, std::sync::atomic::Ordering::Relaxed);
        Self(group)
    }
}

impl Drop for AnalyzerGroup {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let _ = ANALYZER_GROUP.compare_exchange(self.0, 0, Relaxed, Relaxed);
    }
}

// POSIX.1-2017, unistd.h: void _exit(int status)
extern "C" fn exit_zero(_sig: i32) {
    let group = ANALYZER_GROUP.load(std::sync::atomic::Ordering::Relaxed);
    if group > 1 {
        unsafe { ffi::kill(-group, SIGINT) };
    }
    unsafe { ffi::_exit(0) }
}

// CPython 3.13, Lib/socketserver.py: def serve_forever(self, poll_interval=0.5) as ended by KeyboardInterrupt in agiw/orchestrator_mcp.py: def main(argv)
pub fn exit_zero_on_sigint() {
    let previous = unsafe { ffi::signal(SIGINT, exit_zero) };
    assert_ne!(previous, usize::MAX, "signal(SIGINT) returned SIG_ERR");
}

const SIG_IGN: usize = 1;
static SIGINT_SCOPE: std::sync::Mutex<()> = std::sync::Mutex::new(());

// CPython 3.13, Lib/getpass.py: def unix_getpass(prompt='Password: ', stream=None)
fn try_sigint_action(action: Option<&SigAction>) -> std::io::Result<SigAction> {
    let mut old = SigAction::default();
    let action = action.map_or(std::ptr::null(), std::ptr::from_ref);
    let status = unsafe { ffi::sigaction(SIGINT, action, &mut old) };
    if status == 0 {
        Ok(old)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
fn sigint_action(action: Option<&SigAction>) -> SigAction {
    try_sigint_action(action).expect("sigaction")
}

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
extern "C" fn record_interrupt(_sig: i32) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
pub fn record_sigint() {
    if sigint_action(None).handler != SIG_IGN {
        sigint_action(Some(&SigAction {
            handler: record_interrupt as *const () as usize,
            ..SigAction::default()
        }));
    }
}

// mem_guard.py: def _cmd_watch(ctx, interval, ticks)
pub fn interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // mem_guard.py: def _cmd_watch(ctx, interval, ticks)
    fn sigint_does_not_restart_blocking_calls() {
        let _scope = SIGINT_SCOPE.lock().expect("SIGINT scope");
        #[cfg(target_os = "macos")]
        const SA_RESTART: i32 = 2;
        #[cfg(target_os = "linux")]
        const SA_RESTART: i32 = 0x1000_0000;
        let previous = sigint_action(Some(&SigAction::default()));
        record_sigint();
        let recorded = sigint_action(Some(&previous));
        assert_eq!(recorded.flags & SA_RESTART, 0);
        assert_eq!(recorded.handler, record_interrupt as *const () as usize);
    }

    #[test]
    // telemetry.py: def _find_lms() -> str | None
    fn long_confstr_is_not_truncated() {
        let expected = "/path/to/bin:".repeat(512);
        let path = search_path_with(|buffer| {
            if buffer.len() > expected.len() {
                buffer[..expected.len()].copy_from_slice(expected.as_bytes());
                buffer[expected.len()] = 0;
            }
            expected.len() + 1
        });
        assert_eq!(path.as_deref(), Some(std::ffi::OsStr::new(&expected)));
    }

    #[test]
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn linux_close_range_does_not_need_open_max() {
        for limit in [-1, i64::from(i32::MAX) + 1] {
            mark_linux_descriptors(limit, || Ok(()), |_| panic!("unexpected fallback"))
                .expect("close_range succeeded");
        }
    }

    #[test]
    // telemetry.py: def _bounded_command(arguments, *, limit=8192, timeout=0.5, cancel=None, ok_codes=(0,), merge_stderr=False, env=None)
    fn linux_close_range_falls_back_after_eperm() {
        for errno in [1, 22, 38] {
            let mut scanned = None;
            mark_linux_descriptors(
                1234,
                || Err(std::io::Error::from_raw_os_error(errno)),
                |limit| {
                    scanned = Some(limit);
                    Ok(())
                },
            )
            .expect("fcntl fallback");
            assert_eq!(scanned, Some(1234));
        }
    }
}
