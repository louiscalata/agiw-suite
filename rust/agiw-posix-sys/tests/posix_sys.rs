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

#[test]
fn open_flags_match_the_platform() {
    use std::os::unix::fs::OpenOptionsExt;
    let base = std::env::temp_dir().join(format!("agiw-posix-flags-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&base));
    std::fs::create_dir_all(&base).expect("dir");
    std::fs::write(base.join("file"), "x").expect("file");
    std::os::unix::fs::symlink(base.join("file"), base.join("link")).expect("link");
    let open = |name: &str, flags: i32| {
        std::fs::File::options()
            .read(true)
            .custom_flags(flags)
            .open(base.join(name))
            .map(drop)
            .map_err(|error| error.raw_os_error())
    };
    assert_eq!(
        open("link", agiw_posix_sys::O_NOFOLLOW),
        Err(Some(if cfg!(target_os = "linux") { 40 } else { 62 }))
    );
    assert_eq!(open("file", agiw_posix_sys::O_DIRECTORY), Err(Some(20)));
    assert_eq!(
        open(
            "file",
            agiw_posix_sys::O_NOFOLLOW | agiw_posix_sys::O_NONBLOCK
        ),
        Ok(())
    );
    assert_eq!(open(".", agiw_posix_sys::O_DIRECTORY), Ok(()));
    std::fs::remove_dir_all(&base).expect("cleanup");
}

#[test]
fn getppid_is_the_parent_of_a_child() {
    let output = Command::new("sh")
        .args(["-c", "echo $PPID"])
        .output()
        .expect("sh");
    let parent: u32 = String::from_utf8(output.stdout)
        .expect("UTF-8")
        .trim()
        .parse()
        .expect("pid");
    assert_eq!(parent, std::process::id());
    assert!(agiw_posix_sys::getppid() > 0);
}
