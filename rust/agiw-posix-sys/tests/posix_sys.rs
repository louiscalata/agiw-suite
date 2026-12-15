use std::os::unix::fs::MetadataExt;
use std::process::Command;

#[test]
fn getuid_owns_new_files() {
    let path = std::env::temp_dir().join(format!("agiw-posix-sys-{}", std::process::id()));
    std::fs::write(&path, "x").expect("write");
    let owner = std::fs::metadata(&path).expect("stat").uid();
    std::fs::remove_file(&path).expect("cleanup");
    assert_eq!(agiw_posix_sys::getuid(), owner);
}

#[test]
fn kill_reports_errno_and_delivers_signals() {
    let missing = agiw_posix_sys::kill(i32::MAX, 0).expect_err("no such pid");
    assert_eq!(missing.raw_os_error(), Some(3));
    let mut child = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    let pid = i32::try_from(child.id()).expect("pid");
    agiw_posix_sys::kill(pid, 0).expect("child exists");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGSTOP).expect("stop");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGCONT).expect("continue");
    agiw_posix_sys::kill(pid, agiw_posix_sys::SIGTERM).expect("terminate");
    let status = child.wait().expect("wait");
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(agiw_posix_sys::SIGTERM));
}
