use std::ffi::{c_char, CStr, CString, OsString};
use std::os::unix::ffi::OsStringExt;

#[repr(C)]
#[derive(Default)]
struct Passwd {
    name: *mut c_char,
    passwd: *mut c_char,
    uid: u32,
    gid: u32,
    #[cfg(target_os = "macos")]
    change: i64,
    #[cfg(target_os = "macos")]
    class: *mut c_char,
    gecos: *mut c_char,
    dir: *mut c_char,
    shell: *mut c_char,
    #[cfg(target_os = "macos")]
    expire: i64,
}

extern "C" {
    // POSIX.1-2017, pwd.h: int getpwnam_r(const char *, struct passwd *, char *, size_t, struct passwd **) as used by CPython 3.13, Lib/posixpath.py: def expanduser(path)
    fn getpwnam_r(
        name: *const c_char,
        entry: *mut Passwd,
        buf: *mut c_char,
        len: usize,
        result: *mut *mut Passwd,
    ) -> i32;
    // POSIX.1-2017, pwd.h: int getpwuid_r(uid_t, struct passwd *, char *, size_t, struct passwd **) as used by CPython 3.13, Lib/posixpath.py: def expanduser(path)
    fn getpwuid_r(
        uid: u32,
        entry: *mut Passwd,
        buf: *mut c_char,
        len: usize,
        result: *mut *mut Passwd,
    ) -> i32;
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn by_name(name: &CStr, entry: &mut Passwd, buf: &mut [u8], result: &mut *mut Passwd) -> i32 {
    unsafe {
        getpwnam_r(
            name.as_ptr(),
            entry,
            buf.as_mut_ptr().cast(),
            buf.len(),
            result,
        )
    }
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn by_uid(uid: u32, entry: &mut Passwd, buf: &mut [u8], result: &mut *mut Passwd) -> i32 {
    unsafe { getpwuid_r(uid, entry, buf.as_mut_ptr().cast(), buf.len(), result) }
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
pub fn passwd_home(name: Option<&str>) -> Option<OsString> {
    const ERANGE: i32 = 34;
    let name = name.map(CString::new).transpose().ok()?;
    let mut buf = vec![0; 1024];
    loop {
        let mut entry = Passwd::default();
        let mut result = std::ptr::null_mut();
        let code = match &name {
            Some(name) => by_name(name, &mut entry, &mut buf, &mut result),
            None => by_uid(super::getuid(), &mut entry, &mut buf, &mut result),
        };
        if code == ERANGE {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if code != 0 || result.is_null() {
            return None;
        }
        let offset = entry.dir.addr().checked_sub(buf.as_ptr().addr())?;
        let dir = CStr::from_bytes_until_nul(buf.get(offset..)?).ok()?;
        return Some(OsString::from_vec(dir.to_bytes().to_vec()));
    }
}
