use crate::passwd::{by_uid, Passwd};
use std::ffi::{c_char, CStr, OsString};
use std::io;
use std::os::unix::ffi::OsStringExt;

pub(super) const ERANGE: i32 = 34;
pub(super) const MAX_BUFFER: usize = 1024 * 1024;

#[repr(C)]
#[derive(Default)]
struct Group {
    name: *mut c_char,
    passwd: *mut c_char,
    gid: u32,
    members: *mut *mut c_char,
}

extern "C" {
    // CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
    fn getgrgid_r(
        gid: u32,
        entry: *mut Group,
        buf: *mut c_char,
        len: usize,
        result: *mut *mut Group,
    ) -> i32;
}

// CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
fn by_gid(gid: u32, entry: &mut Group, buf: &mut [u8], result: &mut *mut Group) -> i32 {
    unsafe { getgrgid_r(gid, entry, buf.as_mut_ptr().cast(), buf.len(), result) }
}

// CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
pub(super) fn lookup_field<T: Default>(
    initial: usize,
    mut lookup: impl FnMut(&mut T, &mut [u8], &mut *mut T) -> i32,
    field: impl FnOnce(&T) -> *mut c_char,
) -> io::Result<Option<OsString>> {
    let mut buf = vec![0; initial.clamp(1, MAX_BUFFER)];
    loop {
        let mut entry = T::default();
        let mut result = std::ptr::null_mut();
        let code = lookup(&mut entry, &mut buf, &mut result);
        if code == ERANGE && buf.len() < MAX_BUFFER {
            buf.resize((buf.len() * 2).min(MAX_BUFFER), 0);
            continue;
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        if result.is_null() {
            return Ok(None);
        }
        let value = field(&entry)
            .addr()
            .checked_sub(buf.as_ptr().addr())
            .and_then(|offset| buf.get(offset..))
            .and_then(|bytes| CStr::from_bytes_until_nul(bytes).ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        return Ok(Some(OsString::from_vec(value.to_bytes().to_vec())));
    }
}

// CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
pub fn user_name(uid: u32) -> io::Result<Option<OsString>> {
    lookup_field(
        1024,
        |entry, buf, result| by_uid(uid, entry, buf, result),
        |entry: &Passwd| entry.name,
    )
}

// CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
pub fn group_name(gid: u32) -> io::Result<Option<OsString>> {
    lookup_field(
        1024,
        |entry, buf, result| by_gid(gid, entry, buf, result),
        |entry| entry.name,
    )
}

#[cfg(test)]
#[path = "../../agiw-orchestrator-mcp/tests/suite_oracle/inputs.rs"]
pub mod suite_oracle;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gap_getpass::tests::{oracle_io, ChildGuard};
    use std::io::Read;
    use std::mem::{align_of, offset_of, size_of};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    // CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
    fn record_layouts() {
        assert_eq!(offset_of!(Passwd, name), 0);
        assert_eq!(align_of::<Passwd>(), 8);
        #[cfg(target_os = "macos")]
        assert_eq!(size_of::<Passwd>(), 72);
        #[cfg(target_os = "linux")]
        assert_eq!(size_of::<Passwd>(), 48);
        assert_eq!(offset_of!(Group, name), 0);
        assert_eq!(offset_of!(Group, gid), 16);
        assert_eq!(offset_of!(Group, members), 24);
        assert_eq!(align_of::<Group>(), 8);
        assert_eq!(size_of::<Group>(), 32);
    }

    // CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
    fn python_owners() -> Vec<u8> {
        let temp = std::env::temp_dir();
        let mut child = ChildGuard(
            Command::new(oracle_io::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("../tests/gap_owner_names.pyfragment"),
                ])
                .env_clear()
                .env("HOME", &temp)
                .env("TMPDIR", &temp)
                .env("XDG_CONFIG_HOME", &temp)
                .env("XDG_STATE_HOME", &temp)
                .current_dir(&temp)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .expect("owner oracle"),
        );
        assert!(child
            .wait_bounded()
            .expect("owner oracle timeout")
            .success());
        let mut bytes = Vec::new();
        let mut stdout = child.0.stdout.take().unwrap();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    // CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
    fn owner_names_match_python() {
        let bytes = python_owners();
        let mut fields = bytes.split(|&b| b == 0);
        let parse_id = |id: &[u8]| std::str::from_utf8(id).unwrap().parse::<u32>().unwrap();
        let gid = parse_id(fields.next().unwrap());
        let missing = parse_id(fields.next().unwrap());
        let (mut rng, cases) = suite_oracle::corpus(8);
        for (uid, gid) in [(crate::getuid(), gid), (0, 0), (missing, missing)] {
            let mut next_name = || {
                let field = fields.next().unwrap();
                if field == b"-" {
                    None
                } else {
                    Some(OsString::from_vec(
                        field.strip_prefix(b"+").unwrap().to_vec(),
                    ))
                }
            };
            let user = next_name();
            let group = next_name();
            assert!(user_name(uid).unwrap() == user);
            assert!(group_name(gid).unwrap() == group);
            for initial in std::iter::once(1).chain((0..cases).map(|_| rng.below(1024) + 1)) {
                let actual_user = lookup_field(
                    initial,
                    |entry, buf, result| by_uid(uid, entry, buf, result),
                    |entry| entry.name,
                );
                let actual_group = lookup_field(
                    initial,
                    |entry, buf, result| by_gid(gid, entry, buf, result),
                    |entry| entry.name,
                );
                assert!(actual_user.unwrap() == user);
                assert!(actual_group.unwrap() == group);
            }
        }
        assert!(fields.next().is_none());
    }

    #[test]
    // CPython 3.13, Lib/tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
    fn lookup_preserves_errors_and_stops_at_limit() {
        const EIO: i32 = 5;
        for code in [EIO, ERANGE] {
            let mut sizes = Vec::new();
            let error = lookup_field(
                MAX_BUFFER / 2 + 1,
                |_, buf, _| {
                    sizes.push(buf.len());
                    code
                },
                |entry: &Group| entry.name,
            )
            .unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
            if code == ERANGE {
                assert_eq!(sizes, [MAX_BUFFER / 2 + 1, MAX_BUFFER]);
            } else {
                assert_eq!(sizes, [MAX_BUFFER / 2 + 1]);
            }
        }
    }
}
