use super::Exporter;
use agiw_posix_sys::gap_owner_names::{group_name, user_name};
use std::ffi::OsString;
use std::io;
use std::process::Command;

// tarfile.py: def gettarinfo(self, name=None, arcname=None, fileobj=None)
fn name(result: io::Result<Option<OsString>>) -> io::Result<OsString> {
    const ERANGE: i32 = 34;
    match result {
        Ok(value) => Ok(value.unwrap_or_default()),
        Err(error) => match error.raw_os_error() {
            None | Some(ERANGE) => Err(error),
            Some(_) => Ok(OsString::new()),
        },
    }
}

impl Exporter {
    // export-build-inputs.py: def main()
    pub fn with_system_owners(git: Box<dyn Fn() -> Command>) -> Self {
        Self::new(
            Box::new(|uid, gid| Ok((name(user_name(uid))?, name(group_name(gid))?))),
            git,
        )
    }
}
