use crate::mem_guard_common::{filename, os_error};
use crate::peer_feed::errno_name;
use crate::service::os_error_class;
use std::ffi::OsStr;
use std::io;
use std::path::Path;

// pc_tunnel.py: def supervise(config, stop, spawn=subprocess.Popen, pause=2.0)
pub fn exception(program: &OsStr, error: &io::Error) -> (&'static str, String) {
    let Some(errno) = error.raw_os_error() else {
        return ("OSError", error.to_string());
    };
    let exception = os_error(error, Some(filename(Path::new(program))), None);
    let code = match errno_name(errno) {
        "EINPROGRESS" | "EALREADY" => "BLOCKINGIOERROR",
        "ESHUTDOWN" => "BROKENPIPEERROR",
        "ECHILD" => "CHILDPROCESSERROR",
        "ESRCH" => "PROCESSLOOKUPERROR",
        _ => exception.code(),
    };
    (os_error_class(code).unwrap_or("OSError"), exception.text())
}
