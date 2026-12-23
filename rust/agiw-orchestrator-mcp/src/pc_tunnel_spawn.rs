use crate::mem_guard_common::{filename, os_error};
use std::ffi::OsStr;
use std::io;
use std::path::Path;

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn exception(program: &OsStr, error: &io::Error) -> (&'static str, String) {
    if error.raw_os_error().is_none() {
        return ("OSError", error.to_string());
    }
    let exception = os_error(error, Some(filename(Path::new(program))), None);
    (exception.os_error_class(), exception.text())
}
