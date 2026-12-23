use std::ffi::c_void;
use std::io;
use std::mem::{size_of, size_of_val};

const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDT_SHORTBSDINFO: i32 = 13;
const ESRCH: i32 = 3;

#[repr(C)]
#[derive(Default)]
pub struct Short {
    pid: u32,
    pub ppid: u32,
    pgid: u32,
    status: u32,
    comm: [u8; 16],
    flags: u32,
    pub uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Bsd {
    flags: u32,
    status: u32,
    xstatus: u32,
    pid: u32,
    pub ppid: u32,
    pub uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
    pub comm: [u8; 16],
    name: [u8; 32],
    nfiles: u32,
    pgid: u32,
    pjobc: u32,
    tdev: u32,
    tpgid: u32,
    nice: i32,
    pub start_sec: u64,
    start_usec: u64,
}

const _: () = assert!(size_of::<Short>() == 64 && size_of::<Bsd>() == 136);

#[link(name = "proc")]
extern "C" {
    // macOS SDK, libproc.h: int proc_listallpids(void *buffer, int buffersize) as called by mem_guard_probes.py: def pids(self)
    fn proc_listallpids(buffer: *mut c_void, size: i32) -> i32;
    // macOS SDK, libproc.h: int proc_pidinfo(int pid, int flavor, uint64_t arg, void *buffer, int buffersize) as called by mem_guard_probes.py: def _info(self, pid, flavor, struct_type)
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
}

// mem_guard_probes.py: def pids(self)
fn list_all_pids(buffer: &mut [i32]) -> Option<usize> {
    let size = i32::try_from(size_of_val(buffer)).ok()?;
    let ptr = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    let count = unsafe { proc_listallpids(ptr, size) };
    (count > 0).then_some(count as usize)
}

// mem_guard_probes.py: def pids(self)
pub fn pids() -> Option<Vec<i32>> {
    for _ in 0..4 {
        let capacity = (list_all_pids(&mut [])? + 256).min(1 << 20);
        let mut buffer = vec![0; capacity];
        let count = list_all_pids(&mut buffer)?;
        if count < capacity {
            buffer.truncate(count);
            buffer.retain(|pid| *pid > 0);
            return Some(buffer);
        }
    }
    None
}

// mem_guard_probes.py: def _info(self, pid, flavor, struct_type)
fn checked<T>(pid: i32, size: i32, returned_pid: u32, info: T) -> io::Result<Option<T>> {
    if size <= 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ESRCH) {
            return Ok(None);
        }
        return Err(error);
    }
    if size as usize != size_of::<T>() || returned_pid != pid as u32 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(info))
}

// mem_guard_probes.py: def short(self, pid)
pub fn short(pid: i32) -> io::Result<Option<Short>> {
    if pid <= 0 {
        return Ok(None);
    }
    let mut info = Short::default();
    let ptr = std::ptr::from_mut(&mut info).cast();
    let size = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDT_SHORTBSDINFO,
            0,
            ptr,
            size_of::<Short>() as i32,
        )
    };
    checked(pid, size, info.pid, info)
}

// mem_guard_probes.py: def bsd(self, pid)
pub fn bsd(pid: i32) -> io::Result<Option<Bsd>> {
    if pid <= 0 {
        return Ok(None);
    }
    let mut info = Bsd::default();
    let ptr = std::ptr::from_mut(&mut info).cast();
    let size = unsafe { proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, ptr, size_of::<Bsd>() as i32) };
    checked(pid, size, info.pid, info)
}
