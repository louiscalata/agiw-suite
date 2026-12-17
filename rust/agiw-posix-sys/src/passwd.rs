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

// POSIX.1-2017, pwd.h: int getpwnam_r(const char *, struct passwd *, char *, size_t, struct passwd **) as called by fleet_jev_task.py: def resolve_jev_task_bin(configured=None, env=None)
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
    let name = name.map(CString::new).transpose().ok()?;
    lookup_home(|entry, buf, result| match &name {
        Some(name) => by_name(name, entry, buf, result),
        None => by_uid(super::getuid(), entry, buf, result),
    })
}

const ERANGE: i32 = 34;
const MAX_BUFFER: usize = 1024 * 1024;

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn lookup_home(
    mut lookup: impl FnMut(&mut Passwd, &mut [u8], &mut *mut Passwd) -> i32,
) -> Option<OsString> {
    let mut buf = vec![0; 1024];
    loop {
        let mut entry = Passwd::default();
        let mut result = std::ptr::null_mut();
        let code = lookup(&mut entry, &mut buf, &mut result);
        if code == ERANGE && buf.len() < MAX_BUFFER {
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

#[test]
// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn passwd_retries_erange_up_to_limit() {
    let mut size = 1024;
    let home = lookup_home(|entry, buf, result| {
        assert_eq!(buf.len(), size);
        if size < MAX_BUFFER {
            size *= 2;
            return ERANGE;
        }
        buf[..2].copy_from_slice(b"/\0");
        entry.dir = buf.as_mut_ptr().cast();
        *result = entry;
        0
    });
    assert_eq!(home, Some(OsString::from("/")));
    assert_eq!(
        lookup_home(|_, buf, _| {
            assert!(buf.len() <= MAX_BUFFER);
            ERANGE
        }),
        None
    );
}
