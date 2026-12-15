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

#[test]
fn utc_offset_matches_date() {
    for zone in [
        "UTC0",
        "America/Los_Angeles",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
    ] {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "utc_offset_child", "--nocapture"])
            .env("TZ", zone)
            .env("AGIW_UTC_OFFSET_CHILD", "1")
            .output()
            .expect("child");
        assert!(
            output.status.success(),
            "{zone}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn utc_offset_child() {
    if std::env::var("AGIW_UTC_OFFSET_CHILD").is_err() {
        return;
    }
    for epoch in [0_i64, 1_700_000_000, 1_719_800_000, 1_735_700_000] {
        let offset = Command::new("date")
            .args(["-d", &format!("@{epoch}"), "+%z"])
            .output()
            .or_else(|_| {
                Command::new("date")
                    .args(["-r", &epoch.to_string(), "+%z"])
                    .output()
            })
            .expect("date");
        let text = String::from_utf8(offset.stdout).expect("UTF-8");
        let text = text.trim();
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let hours: i64 = text[1..3].parse().expect("hours");
        let minutes: i64 = text[3..5].parse().expect("minutes");
        assert_eq!(
            agiw_posix_sys::utc_offset(epoch),
            Some(sign * (hours * 3600 + minutes * 60)),
            "epoch {epoch}"
        );
    }
}
