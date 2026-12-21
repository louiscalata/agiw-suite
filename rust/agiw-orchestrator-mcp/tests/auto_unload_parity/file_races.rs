use super::*;
use crate::{process, urandom};
use std::cell::Cell;
use std::os::unix::fs::{symlink, FileTypeExt};

struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// auto_unload.py: def __init__(self, *, unload_fn, clock, now, config_path, journal_path, lock_path, status_fn, busy_fn, route_check_fn, journal_cap)
fn fixture() -> (Home, AutoUnloader) {
    let home = Home(urandom::mkdtemp("auto-race-").expect("mkdtemp"));
    let mut options = Options::new(&home.0, |_| panic!("unexpected unload"));
    options.config_path = home.0.join("config");
    options.journal_path = home.0.join("journal");
    options.journal_cap = 1024;
    (home, AutoUnloader::new(options))
}

thread_local! {
    static SWAP: Cell<Option<PathBuf>> = const { Cell::new(None) };
}

// auto_unload.py: def _compact(self)
pub(super) fn swap_if_scheduled(path: &Path) {
    if let Some(replacement) = SWAP.take() {
        std::thread::scope(|scope| {
            scope.spawn(|| fs::rename(&replacement, path).unwrap());
        });
    }
}

#[test]
// auto_unload.py: def _reload_config(self)
fn config_replaced_after_signature_does_not_enable() {
    let (home, unloader) = fixture();
    let config = &unloader.options.config_path;
    let other = home.0.join("other");
    let swap = home.0.join("swap");
    fs::write(config, "{}").unwrap();
    fs::write(&other, r#"{"enabled":true}"#).unwrap();
    symlink(&other, &swap).unwrap();
    SWAP.set(Some(swap));
    let state = unloader.tick(&Value::Null);
    assert!(config.is_symlink());
    assert_eq!(state.get("enabled"), Some(&Value::Bool(false)));
    assert_eq!(
        state.get("configError"),
        Some(&Value::string("config unreadable or a symlink"))
    );
}

#[test]
// auto_unload.py: def _take_lock(self)
fn lock_and_journal_reject_swaps_before_open() {
    for lock in [true, false] {
        for fifo in [false, true] {
            let (home, unloader) = fixture();
            let path = home.0.join(if lock { LOCK_NAME } else { "journal" });
            if lock {
                unloader.close();
            }
            fs::write(&path, "").unwrap();
            let swap = home.0.join("swap");
            let other = home.0.join("other");
            fs::write(&other, "untouched").unwrap();
            fs::set_permissions(&other, Permissions::from_mode(0o644)).unwrap();
            if fifo {
                let root = home.0.to_str().unwrap().to_owned();
                let result = process::run(
                    &[
                        "python3".into(),
                        "-IBc".into(),
                        "import os; os.mkfifo('swap')".into(),
                    ],
                    Some(&home.0),
                    &[
                        ("PATH".into(), std::env::var("PATH").unwrap()),
                        ("HOME".into(), root.clone()),
                        ("TMPDIR".into(), root),
                    ],
                    Duration::from_secs(10),
                );
                assert_eq!(
                    result,
                    process::Outcome::Exited {
                        code: Some(0),
                        stdout: String::new(),
                        stderr: String::new()
                    }
                );
            } else {
                symlink(&other, &swap).unwrap();
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let mut release = None;
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    SWAP.set(Some(swap));
                    let refused = if lock {
                        take_lock(&path).is_err()
                    } else {
                        let target = Candidate {
                            model: "x".into(),
                            instance: "x".into(),
                            idle: 60.0,
                            eta: 0,
                            blocked: None,
                            tight: true,
                        };
                        unloader.attempt(&target, 160.0, 1000.0, "tight").unwrap();
                        let engine = unloader.engine.lock().unwrap();
                        engine.journal_error.is_some() && engine.attempts.is_empty()
                    };
                    tx.send(refused).unwrap();
                });
                let result = rx.recv_timeout(Duration::from_secs(5));
                if result.is_err() && fifo {
                    release = Some(
                        OpenOptions::new()
                            .read(true)
                            .write(true)
                            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
                            .open(&path)
                            .unwrap(),
                    );
                }
                result
            });
            drop(release);
            assert!(result.expect("nonblocking open"));
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            assert!(if fifo {
                kind.is_fifo()
            } else {
                kind.is_symlink()
            });
            assert_eq!(fs::read(&other).unwrap(), b"untouched");
            assert_eq!(fs::metadata(other).unwrap().mode() & 0o777, 0o644);
        }
    }
}

#[test]
// auto_unload.py: def _compact(self)
fn compaction_reads_one_inode_across_swap() {
    let (home, unloader) = fixture();
    let journal = &unloader.options.journal_path;
    let other = home.0.join("other");
    let swap = home.0.join("swap");
    fs::write(journal, format!("{}\nold tail\n", "x".repeat(65536))).unwrap();
    fs::write(&other, "replacement\n").unwrap();
    fs::hard_link(&other, &swap).unwrap();
    SWAP.set(Some(swap.clone()));
    let mut engine = unloader.engine.lock().unwrap();
    engine.compact();
    assert!(engine.journal_error.is_none());
    assert!(!swap.exists());
    assert_eq!(fs::read(journal).unwrap(), b"old tail\n");
    assert_eq!(fs::metadata(journal).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read(other).unwrap(), b"replacement\n");
}

#[test]
// auto_unload.py: def _flush_unwritten(self)
fn failed_write_retries_after_partial_line() {
    let (home, unloader) = fixture();
    let journal = &unloader.options.journal_path;
    fs::write(journal, b"partial").unwrap();
    let mut engine = unloader.engine.lock().unwrap();
    let row = Value::object(vec![("result", Value::string("refused"))]);
    engine
        .record(row.clone(), Some(File::open(journal).unwrap()))
        .unwrap();
    assert_eq!(
        engine.journal_error.as_deref(),
        Some("journal write failed (OSError)")
    );
    assert_eq!(engine.unwritten.front(), Some(&row));
    let held = home.0.join("held");
    fs::rename(journal, &held).unwrap();
    fs::create_dir(journal).unwrap();
    engine.flush_unwritten().unwrap();
    assert_eq!(engine.unwritten.front(), Some(&row));
    fs::remove_dir(journal).unwrap();
    fs::rename(held, journal).unwrap();
    engine.flush_unwritten().unwrap();
    assert!(engine.journal_error.is_none());
    assert!(engine.unwritten.is_empty());
    assert_eq!(engine.recent.len(), 1);
    assert_eq!(
        fs::read(journal).unwrap(),
        b"partial\n{\"result\":\"refused\"}\n"
    );
}
