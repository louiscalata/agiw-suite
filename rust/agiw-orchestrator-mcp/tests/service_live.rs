#![deny(warnings)]

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::service::ServiceIo;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[test]
// agiw/service.py: def real_runner(argv)
fn live_runner_matches_python() {
    let mut io = agiw_orchestrator_mcp::service_live::LiveServiceIo;
    let script = "import sys,json,subprocess,locale\ntry:\n    r=subprocess.run(sys.argv[1:],capture_output=True,timeout=60)\n    e=locale.getpreferredencoding(False)\n    print(json.dumps([r.returncode,r.stdout.decode(e,errors=\"replace\"),r.stderr.decode(e,errors=\"replace\")]))\nexcept Exception as exc:\n    print(json.dumps([\"ERR\", type(exc).__name__, str(exc)]))\n";
    let compare = |io: &mut agiw_orchestrator_mcp::service_live::LiveServiceIo, argv: &[String]| {
        let output = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .args(argv)
            .env("LC_ALL", "C.UTF-8")
            .output()
            .expect("python3");
        let py_stdout = String::from_utf8(output.stdout).expect("python stdout");
        let py_stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "python failed: {py_stderr} {py_stdout}"
        );
        let line = py_stdout.trim();
        let parsed = agiw_orchestrator_mcp::json::loads_with_message(line).expect("json");
        let items = match &parsed {
            Value::Array(items) => items,
            _ => panic!("expected json array"),
        };
        assert_eq!(items.len(), 3);
        let rust = io.run(argv);
        if items[0].as_str() == Some("ERR") {
            let code = items[1].as_str().expect("class").to_ascii_uppercase();
            let message = items[2].as_str().expect("message").to_string();
            let err = match rust {
                Err(err) => err,
                Ok(done) => panic!("rust ok {} python err {code} {message}", done.returncode),
            };
            assert_eq!(err.code, code.as_str());
            assert_eq!(err.message, message);
            return;
        }
        let head = line.trim_start_matches('[');
        let comma = head.find(',').expect("comma");
        let returncode: i32 = head[..comma].trim().parse().expect("returncode");
        let stdout = items[1].as_str().expect("stdout").to_string();
        let stderr = items[2].as_str().expect("stderr").to_string();
        let done = match rust {
            Ok(done) => done,
            Err(err) => panic!(
                "rust err {} {} python ok {returncode}",
                err.code, err.message
            ),
        };
        assert_eq!(done.returncode, returncode);
        assert_eq!(done.stdout, stdout);
        assert_eq!(done.stderr, stderr);
    };
    compare(&mut io, &["/bin/echo".to_string(), "ok".to_string()]);
    compare(
        &mut io,
        &[
            "/bin/sh".to_string(),
            "-c".to_string(),
            "printf bad >&2; exit 3".to_string(),
        ],
    );
    let bulk = [
        "/bin/sh".to_string(),
        "-c".to_string(),
        "i=0; while [ \"$i\" -lt 200 ]; do printf '%1000s' ''; i=$((i+1)); done; i=0; while [ \"$i\" -lt 200 ]; do printf '%1000s' '' >&2; i=$((i+1)); done".to_string(),
    ];
    let bulk_done = io.run(&bulk).expect("bulk");
    assert_eq!(bulk_done.returncode, 0);
    assert_eq!(bulk_done.stdout.len(), 200000);
    assert_eq!(bulk_done.stderr.len(), 200000);
    compare(&mut io, &bulk);
    let invalid = [
        "/bin/sh".to_string(),
        "-c".to_string(),
        r"printf '\377'".to_string(),
    ];
    compare(&mut io, &invalid);
    let signal = [
        "/bin/sh".to_string(),
        "-c".to_string(),
        "kill -TERM $$".to_string(),
    ];
    let signal_done = io.run(&signal).expect("signal");
    assert_eq!(signal_done.returncode, -15);
    compare(&mut io, &signal);
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("agiw-service-live-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let missing = root.join("missing-bin");
    compare(&mut io, &[missing.to_str().unwrap().to_string()]);
    let blocked = root.join("not-exec");
    std::fs::write(&blocked, b"#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = std::fs::metadata(&blocked).unwrap().permissions();
    perms.set_mode(0o644);
    std::fs::set_permissions(&blocked, perms).unwrap();
    compare(&mut io, &[blocked.to_str().unwrap().to_string()]);
    let empty = [
        "/bin/sh".to_string(),
        "-c".to_string(),
        "exit 0".to_string(),
    ];
    let empty_done = io.run(&empty).expect("empty");
    assert!(empty_done.stdout.is_empty());
    compare(&mut io, &empty);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
// agiw/service.py: def _write_definition(self)
fn write_definition_nested_atomic() {
    let mut io = agiw_orchestrator_mcp::service_live::LiveServiceIo;
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("agiw-service-live-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("nested").join("missing").join("unit.service");
    let data = b"defn-\xff\n";
    assert!(io.write_definition(&path, data, true).is_err());
    io.mkdir(path.parent().unwrap()).unwrap();
    io.write_definition(&path, data, true).unwrap();
    assert!(path.parent().unwrap().is_dir());
    assert_eq!(std::fs::read(&path).unwrap(), data);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644 & 0o777);
    let mut stack = vec![root.clone()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).unwrap() {
            let entry = entry.unwrap();
            assert!(!entry.file_name().to_string_lossy().contains(".tmp"));
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
// agiw/service.py: def uninstall(self)
fn remove_definition_file_missing_and_directory() {
    let mut io = agiw_orchestrator_mcp::service_live::LiveServiceIo;
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("agiw-service-live-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let existing = root.join("present");
    std::fs::write(&existing, b"gone").unwrap();
    assert!(io.remove_definition(&existing).unwrap());
    assert!(!existing.exists());
    assert!(!io.remove_definition(&root.join("absent")).unwrap());
    let directory = root.join("full");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("child"), b"x").unwrap();
    assert!(io.remove_definition(&directory).is_err());
    assert!(directory.join("child").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
// agiw/service.py: def install(self)
fn mkdir_nested_existing_and_blocked() {
    let mut io = agiw_orchestrator_mcp::service_live::LiveServiceIo;
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("agiw-service-live-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let nested = root.join("a").join("b").join("c");
    io.mkdir(&nested).unwrap();
    assert!(nested.is_dir());
    io.mkdir(&nested).unwrap();
    assert!(nested.is_dir());
    let file = root.join("regular");
    std::fs::write(&file, b"f").unwrap();
    assert!(io.mkdir(&file.join("child")).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
// agiw/service.py: def real_runner(argv)
fn ascii_service_output() {
    use std::process::Command;
    if std::env::var_os("AGIW_SERVICE_ASCII_CHILD").is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ascii_service_output"])
            .env("LC_ALL", "C")
            .env("PYTHONUTF8", "0")
            .env("AGIW_SERVICE_ASCII_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let args = ["/bin/sh", "-c", r"printf 'caf\303\251' >&2; exit 5"].map(str::to_owned);
    let oracle = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-X",
            "utf8=0",
            "-c",
            include_str!("service_live.pyfragment"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ])
        .args(&args)
        .output()
        .unwrap();
    assert!(oracle.status.success());
    let actual = agiw_orchestrator_mcp::service_live::LiveServiceIo
        .run(&args)
        .unwrap();
    assert_eq!(actual.stderr.as_bytes(), oracle.stdout);
}
