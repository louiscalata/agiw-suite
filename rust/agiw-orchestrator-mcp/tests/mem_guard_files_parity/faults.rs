use super::*;
use crate::mem_guard_registry::{Registry, Tree};
use std::cell::Cell;
use std::collections::{BTreeMap, TryReserveError};
use std::os::unix::fs::MetadataExt;
use std::{fs, io::Read, process::Command};

thread_local! {
    static FAIL_CLOSE: Cell<bool> = const { Cell::new(false) };
    static LOCKED_READ_FAULT: Cell<Option<ReadFault>> = const { Cell::new(None) };
    static NEXT_FAULT: Cell<Option<ReadFault>> = const { Cell::new(None) };
    static STOP_COUNT: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadFault {
    Metadata,
    MultipleReads,
    ReadingTail,
    EarlyEof,
    ReturnEof,
    Allocation,
}

pub(super) fn reserve_read_buffer(
    data: &mut Vec<u8>,
    length: usize,
) -> Result<(), TryReserveError> {
    if length == (256 << 10) + 1 && LOCKED_READ_FAULT.get() == Some(ReadFault::Allocation) {
        LOCKED_READ_FAULT.set(None);
        // Obtain the same error type without exhausting system memory.
        return data.try_reserve_exact(usize::MAX);
    }
    data.try_reserve_exact(length)
}

pub(super) struct ReadFaultFile {
    file: fs::File,
    paused_record: bool,
}

impl ReadFaultFile {
    pub(super) fn new(file: fs::File, path: &Path) -> Self {
        Self {
            file,
            paused_record: path.file_name().is_some_and(|name| name == "paused.json"),
        }
    }

    pub(super) fn metadata(&self) -> std::io::Result<fs::Metadata> {
        if self.paused_record && LOCKED_READ_FAULT.get() == Some(ReadFault::Metadata) {
            LOCKED_READ_FAULT.set(None);
            return Err(std::io::Error::from_raw_os_error(5)); // EIO
        }
        self.file.metadata()
    }
}

impl Read for ReadFaultFile {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.paused_record {
            match LOCKED_READ_FAULT.get() {
                Some(ReadFault::MultipleReads | ReadFault::EarlyEof) => {
                    let size = self.file.read(&mut buffer[..1])?;
                    assert_eq!(&buffer[..size], b"{");
                    let next = if LOCKED_READ_FAULT.get() == Some(ReadFault::EarlyEof) {
                        ReadFault::ReturnEof
                    } else {
                        ReadFault::ReadingTail
                    };
                    LOCKED_READ_FAULT.set(Some(next));
                    return Ok(size);
                }
                Some(ReadFault::ReturnEof) => {
                    LOCKED_READ_FAULT.set(None);
                    return Ok(0);
                }
                _ => {}
            }
        }
        let size = self.file.read(buffer)?;
        if self.paused_record
            && size == 0
            && LOCKED_READ_FAULT.get() == Some(ReadFault::ReadingTail)
        {
            LOCKED_READ_FAULT.set(None);
        }
        Ok(size)
    }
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
        LOCKED_READ_FAULT.set(None);
        NEXT_FAULT.set(None);
        STOP_COUNT.set(0);
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn check_locked_record_read(fault: ReadFault) {
    let home = Home(crate::urandom::mkdtemp("paused-read-fault-").unwrap());
    let uid = agiw_posix_sys::getuid();
    let registry = Registry::new(home.0.clone(), uid, 999998, || 1000.0).with_processes(
        || {
            // The first read succeeded. Arm the fault for the reread under the lock.
            LOCKED_READ_FAULT.set(NEXT_FAULT.take());
            let uid = i128::from(agiw_posix_sys::getuid());
            Some(Tree::from([(42, (1, uid)), (999999, (1, uid))]))
        },
        |pids| {
            let identity = Value::object(vec![
                ("uid", Value::integer(agiw_posix_sys::getuid().into())),
                ("ppid", Value::integer(1)),
                ("comm", Value::string("worker")),
                ("startTime", Value::string("fixture")),
            ]);
            Some(
                pids.iter()
                    .copied()
                    .filter(|pid| matches!(pid, 42 | 999999))
                    .map(|pid| (pid, identity.clone()))
                    .collect::<BTreeMap<_, _>>(),
            )
        },
        |_, signal| {
            assert_eq!(signal, agiw_posix_sys::SIGSTOP);
            STOP_COUNT.set(STOP_COUNT.get() + 1);
            Ok(())
        },
    );
    let entries = home.0.join("pausable");
    fs::create_dir(&entries).unwrap();
    let add_entry = |pid| {
        fs::write(
            entries.join(format!("{pid}.json")),
            format!(
                r#"{{"schemaVersion":1,"pid":{pid},"label":"worker","startTime":"fixture","comm":"worker"}}"#
            ),
        )
        .unwrap();
    };
    add_entry(42);
    assert_eq!(registry.pause_all(&[], None).unwrap().len(), 1);
    add_entry(999999);
    let path = home.0.join("paused.json");
    let original = fs::read_to_string(&path).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();

    NEXT_FAULT.set(Some(fault));
    let mut added = registry.pause_all(&[], None).unwrap();
    assert_eq!(NEXT_FAULT.get(), None);
    assert_eq!(LOCKED_READ_FAULT.get(), None);
    if fault != ReadFault::MultipleReads {
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert!(added.is_empty());
        assert_eq!(STOP_COUNT.get(), 1);
        added = registry.pause_all(&[], None).unwrap();
    }
    assert_eq!(added.len(), 1);
    assert_eq!(STOP_COUNT.get(), 2);
    assert_eq!(added[0].get("pid"), Some(&Value::integer(999999)));
    let paused = registry.paused().unwrap();
    assert_eq!(paused.len(), 2);
    assert_eq!(paused[0].get("pid"), Some(&Value::integer(42)));
    assert_eq!(paused[1].get("pid"), Some(&Value::integer(999999)));
}

#[test]
fn locked_metadata_failure_preserves_recovery_record() {
    check_locked_record_read(ReadFault::Metadata);
}

#[test]
fn locked_record_in_multiple_reads_is_extended() {
    check_locked_record_read(ReadFault::MultipleReads);
}

#[test]
fn locked_early_eof_preserves_recovery_record() {
    check_locked_record_read(ReadFault::EarlyEof);
}

#[test]
fn locked_allocation_failure_preserves_recovery_record() {
    check_locked_record_read(ReadFault::Allocation);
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
        read_small_from(reader, 64, 0, None)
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

    let error = read_small_from(FailingReader, 64, 0, None).unwrap_err();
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
