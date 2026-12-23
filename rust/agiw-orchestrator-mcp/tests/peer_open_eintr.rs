mod sigint;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{json::Value, process::ChildGuard};
use agiw_posix_sys::{gap_getpass, peer_feed};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn main() {
    if let Some(home) = std::env::var_os("AGIW_FIFO_CHILD") {
        assert_eq!(std::path::Path::new(&home), std::env::temp_dir());
        assert_eq!(
            fs::canonicalize(home).unwrap(),
            std::env::current_dir().unwrap()
        );
        let directory = File::open(".").unwrap();
        let signal = gap_getpass::capture_sigint().unwrap().unwrap();
        fs::write("ready", []).unwrap();
        let result = peer_feed::blocking_read_at(&directory, "fifo".as_ref());
        assert!(signal.received());
        drop(signal);
        let outcome = result.map_or_else(|err| format!("{:?}", err.kind()), |_| "opened".into());
        fs::write("result", outcome).unwrap();
        return;
    }
    let mut oracle = suite_oracle::Oracle::with_command(
        include_str!("peer_open_eintr.pyfragment"),
        sigint::command(Command::new(suite_oracle::oracle_io::python())),
    );
    let expected = oracle.ask(&Value::Null);
    let home = &oracle.home;
    let mut child = ChildGuard(
        sigint::command(Command::new(std::env::current_exe().unwrap()))
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("AGIW_FIFO_CHILD", home)
            .current_dir(home)
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let timeout = Duration::from_secs(5);
    let mut deadline = Instant::now() + timeout;
    let mut sent = None;
    let mut writer = None;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success() && sent.is_some());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "rust PID {pid} timed out waiting for {}",
            if sent.is_some() {
                "exit after SIGINT"
            } else {
                "FIFO readiness"
            }
        );
        if sent.is_none() && home.join("ready").exists() {
            std::thread::sleep(Duration::from_millis(50));
            agiw_posix_sys::kill(pid.try_into().unwrap(), agiw_posix_sys::SIGINT).unwrap();
            let at = Instant::now();
            sent = Some(at);
            deadline = at + timeout;
        }
        if writer.is_none() && sent.is_some_and(|at| at.elapsed() >= Duration::from_millis(100)) {
            writer = OpenOptions::new()
                .write(true)
                .custom_flags(agiw_posix_sys::O_NONBLOCK)
                .open(home.join("fifo"))
                .ok();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        Value::string(fs::read_to_string(home.join("result")).unwrap()),
        expected
    );
    assert!(writer.is_some());
}
