use super::*;
use agiw_orchestrator_mcp::{agiw_monitor, telemetry_live};

#[test]
// server.py: def main()
fn deleted_directory() {
    check_deleted(false);
}

#[test]
// server.py: def main()
fn deleted_directory_serves() {
    check_deleted(true);
}

// server.py: def main()
fn check_deleted(serve: bool) {
    if let Some(home) = std::env::var_os("AGIW_DELETED_CHILD").map(PathBuf::from) {
        assert_eq!(home, std::env::temp_dir());
        let cwd = home.join("cwd");
        assert_eq!(
            std::env::current_dir().unwrap(),
            cwd.canonicalize().unwrap()
        );
        fs::remove_dir(cwd).unwrap();
        assert!(std::env::current_dir().is_err());
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let services = agiw_monitor::live_services(&root, &home);
        let mut error = Vec::new();
        let code = finish(services.map(|_| 0), &mut error);
        fs::write(home.join("startup"), error).unwrap();
        if code == 0 {
            assert_eq!(
                telemetry_live::real_root(Path::new(".")).unwrap_err().0,
                "FILENOTFOUNDERROR"
            );
            if serve {
                let result = lifecycle(&home, false, false);
                fs::write(
                    home.join("served"),
                    json::dumps(&result, json::DUMPS_COMPACT),
                )
                .unwrap();
            }
        }
        return;
    }
    let mut oracle = Oracle::new(concat!(
        include_str!("../agiw_monitor_deleted.pyfragment"),
        include_str!("../agiw_monitor_program.pyfragment")
    ));
    let home = oracle.home.clone();
    let cwd = home.join("cwd");
    fs::create_dir(&cwd).unwrap();
    fs::write(home.join("config.json"), "{").unwrap();
    fs::write(home.join("jobs.json"), "[]").unwrap();
    let mut child = process::ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--nocapture",
                "--exact",
                if serve {
                    "deleted::deleted_directory_serves"
                } else {
                    "deleted::deleted_directory"
                },
            ])
            .env_clear()
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("AGIW_DELETED_CHILD", &home)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(start.elapsed() < WAIT + WAIT);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        s(fs::read_to_string(home.join("startup")).unwrap()),
        oracle.ask(&Null)
    );
    assert!(status.success());
    if !serve {
        return;
    }
    let file = fs::read_to_string(home.join("served")).unwrap();
    let json::Parsed::Value(actual) = json::loads(&file, json::LOADS) else {
        panic!("missing result")
    };
    assert_eq!(actual, expected(&mut oracle, "stop"));
}
