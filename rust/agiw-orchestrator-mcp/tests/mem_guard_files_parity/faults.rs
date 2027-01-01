use super::*;
use std::{fs, io::Read, process::Command};

thread_local! {
    static FAIL_CLOSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// mem_guard_common.py: def _write_file(directory, name, obj, *, exclusive)
pub(crate) fn close_file(file: fs::File) -> std::io::Result<()> {
    agiw_posix_sys::peer_feed::finish_write(file)?;
    if FAIL_CLOSE.get() {
        return Err(std::io::Error::from_raw_os_error(5));
    }
    Ok(())
}

struct Home(std::path::PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        FAIL_CLOSE.set(false);
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// mem_guard_common.py: def _write_file(directory, name, obj, *, exclusive)
fn oracle(action: &str) -> (Home, Value) {
    let home = Home(crate::urandom::mkdtemp("file-fault-").unwrap());
    let output = Command::new("python3")
        .args(["-IB", "-c", include_str!("faults.pyfragment")])
        .arg(crate::checkout::fixture::root())
        .arg(action)
        .env("HOME", &home.0)
        .env("TMPDIR", &home.0)
        .current_dir(&home.0)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let output = String::from_utf8(output.stdout).unwrap();
    FAIL_CLOSE.set(action != "read");
    (home, json::loads_with_message(&output).unwrap())
}

#[test]
// mem_guard_common.py: def _read_small_json(path, limit, uid, *, dir_fd=None, inode=None)
fn one_short_read_matches_python() {
    let (home, expected) = oracle("read");
    let data = fs::read(home.0.join("state.json")).unwrap();
    let reader = data[..1].chain(&data[1..]);
    assert_eq!(
        read_small_from(reader, 64, 0)
            .unwrap()
            .unwrap_or(Value::Null),
        expected
    );
}

#[test]
fn small_json_read_propagates_io_error() {
    struct FailingReader;
    impl Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(5)) // EIO
        }
    }

    let error = read_small_from(FailingReader, 64, 0).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(5));
}

#[test]
// mem_guard_common.py: def _write_file(directory, name, obj, *, exclusive)
fn close_precedes_install() {
    let (home, expected) = oracle("write");
    let path = home.0.join("state.json");
    let mut results = Vec::new();
    for exclusive in [false, true] {
        if exclusive {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, "old").unwrap();
        }
        let error = write_file(&home.0, "state.json", &Value::Object(vec![]), exclusive);
        let errno = match error {
            Err(Error::OSError { errno, .. }) => errno,
            _ => 0,
        };
        let temps = fs::read_dir(&home.0)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|s| s == "tmp")
            })
            .count();
        results.push(Value::Array(vec![
            Value::integer(errno.into()),
            fs::read_to_string(&path).map_or(Value::Null, Value::string),
            Value::integer(temps as i128),
        ]));
    }
    assert_eq!(Value::Array(results), expected);
}

#[test]
// telemetry.py: def _windows_jobs(now)
fn journal_close_error_matches_python() {
    let (home, expected) = oracle("jobs");
    let (summary, source) = crate::telemetry_windows_jobs::windows_jobs(
        &home.0.join("state.json"),
        agiw_posix_sys::getuid(),
        100.,
        &|_| false,
    )
    .unwrap();
    assert_eq!(Value::Array(vec![summary, source]), expected);
}

#[test]
// telemetry.py: def _canary(now)
fn canary_close_error_matches_python() {
    let (home, expected) = oracle("canary");
    let (summary, source) =
        crate::telemetry_canary::canary(&home.0, agiw_posix_sys::getuid(), 100.);
    assert_eq!(Value::Array(vec![summary, source]), expected);
}
