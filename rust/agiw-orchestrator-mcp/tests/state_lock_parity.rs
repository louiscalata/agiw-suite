pub mod cli_support;

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::state_lock::{Error, StateLock};
use cli_support::{fuzz, Oracle};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

// agiw/state_lock.py: def acquire(self)
fn observe(path: &Path, op: &str) -> Result<Value, Error> {
    let mut lock = StateLock::new(path)?;
    if op == "unheld" {
        lock.remove_if_state_gone()?;
        return Ok(Value::Null);
    }
    if op == "twice" {
        lock.release()?;
        lock.release()?;
        return Ok(Value::Null);
    }
    lock.acquire()?;
    match op {
        "reentrant" => {
            lock.acquire()?;
        }
        "replaced" => {
            fs::remove_file(lock.path()).unwrap();
            fs::File::create(lock.path()).unwrap();
        }
        "missing" => fs::remove_file(lock.path()).unwrap(),
        _ => {}
    }
    let mode = lock.path().metadata().map_or(Value::Null, |m| {
        Value::integer((m.permissions().mode() & 0o7777).into())
    });
    if op != "keep" {
        lock.remove_if_state_gone()?;
    }
    Ok(Value::Array(vec![
        Value::Bool(lock.path().exists()),
        mode,
        Value::Bool(true),
    ]))
}

// agiw/state_lock.py: def acquire(self)
fn result(path: &Path, op: &str) -> Value {
    observe(path, op)
        .unwrap_or_else(|e| Value::Array(vec![Value::string(e.code), Value::string(e.message)]))
}

// agiw/state_lock.py: def __enter__(self)
fn ask(oracle: &mut Oracle, path: &Path, op: &str) -> Value {
    oracle.ask(&Value::Array(vec![
        Value::string(path.to_str().unwrap()),
        Value::string(op),
    ]))
}

#[test]
// agiw/state_lock.py: def remove_if_state_gone(self)
fn state_lifecycle() {
    let (mut rng, n) = fuzz(0x51a7e, 128);
    let mut oracle = Oracle::new(include_str!("state_lock.pyfragment"));
    let ops = [
        "keep",
        "remove",
        "reentrant",
        "replaced",
        "missing",
        "existing",
        "directory",
        "symlink",
        "unheld",
        "twice",
        "busy",
        "alias",
    ];
    for i in 0..ops.len() + n {
        let op = if i < ops.len() {
            ops[i]
        } else {
            *rng.choice(&ops)
        };
        let root = oracle.home.join(i.to_string());
        fs::create_dir(&root).unwrap();
        let path = root.join("state");
        let lock = root.join("state.agiw-lock");
        match op {
            "existing" => fs::create_dir(&path).unwrap(),
            "directory" => fs::create_dir(&lock).unwrap(),
            "symlink" => symlink(&path, &lock).unwrap(),
            "alias" => symlink(root.join("target"), &path).unwrap(),
            "busy" => {
                let guard = StateLock::enter(&path).unwrap();
                let expected = ask(&mut oracle, &path, "keep");
                drop(guard);
                assert_eq!(ask(&mut oracle, &path, "hold"), Value::Bool(true));
                assert_eq!(result(&path, "keep"), expected);
                assert_eq!(ask(&mut oracle, &path, "free"), Value::Bool(true));
                continue;
            }
            _ => {}
        }
        let expected = ask(&mut oracle, &path, op);
        if !matches!(op, "directory" | "symlink") && lock.exists() {
            fs::remove_file(&lock).unwrap();
        }
        assert_eq!(result(&path, op), expected, "{op} {i}");
    }
    let path = Path::new("/");
    assert_eq!(result(path, "unheld"), ask(&mut oracle, path, "unheld"));
    oracle.finish();
}

use agiw_orchestrator_mcp::state_lock::WindowsLock;
use std::io::{self, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Api {
    op: &'static str,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl Api {
    // agiw/state_lock.py: def acquire(self)
    fn record(&self, mut file: &fs::File, mode: i128, count: u32) -> io::Result<()> {
        self.calls.lock().unwrap().push(Value::Array(vec![
            Value::integer(mode),
            Value::integer(count.into()),
            Value::integer(file.stream_position()?.into()),
            Value::integer(file.metadata()?.len().into()),
        ]));
        Ok(())
    }
}

impl WindowsLock for Api {
    // agiw/state_lock.py: def _open_lock(path)
    fn open_shared(
        &self,
        path: &Path,
        access: u32,
        share: u32,
        disposition: u32,
        flags: u32,
    ) -> Result<fs::File, Error> {
        self.calls.lock().unwrap().push(Value::Array(
            [access, share, disposition, flags]
                .into_iter()
                .map(|v| Value::integer(v.into()))
                .collect(),
        ));
        Ok(fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW)
            .open(path)
            .unwrap())
    }
    // agiw/state_lock.py: def acquire(self)
    fn is_reparse(&self, _: &fs::File) -> bool {
        self.op == "win-reparse"
    }
    // agiw/state_lock.py: def acquire(self)
    fn try_lock(&self, file: &fs::File, count: u32) -> io::Result<()> {
        self.record(file, 1, count)?;
        if self.op == "win-busy" {
            return Err(io::Error::from_raw_os_error(13));
        }
        if self.op == "release-denied" {
            return file.try_lock().map_err(Into::into);
        }
        Ok(())
    }
    // agiw/state_lock.py: def release(self)
    fn unlock(&self, file: &fs::File, count: u32) -> io::Result<()> {
        if self.op == "release-denied" {
            return Err(io::Error::from_raw_os_error(13));
        }
        self.record(file, 0, count)
    }
}

#[test]
// agiw/state_lock.py: def release(self)
fn release_errors_and_second_release() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CLOSES: AtomicUsize = AtomicUsize::new(0);

    // agiw/state_lock.py: def release(self)
    fn close(file: fs::File) -> io::Result<()> {
        CLOSES.fetch_add(1, Ordering::SeqCst);
        agiw_posix_sys::peer_feed::finish_write(file)
    }

    let mut oracle = Oracle::new(include_str!("state_lock.pyfragment"));
    for op in ["release-ok", "release-eio", "release-denied"] {
        let path = oracle.home.join(op);
        let expected = ask(&mut oracle, &path, op);
        let mut lock = match op {
            "release-denied" => StateLock::windows(
                &path,
                Box::new(Api {
                    op,
                    calls: Default::default(),
                }),
            ),
            "release-eio" => StateLock::with_io(&path, Path::metadata, |file| {
                close(file)?;
                Err(io::Error::from_raw_os_error(5))
            }),
            _ => StateLock::with_io(&path, Path::metadata, close),
        }
        .unwrap();
        lock.acquire().unwrap();
        let results = [(); 2].map(|()| {
            let result = lock.release();
            assert!(StateLock::enter(&path).is_ok(), "{op}");
            match result {
                Ok(()) => Value::Null,
                Err(e) => Value::Array(vec![Value::string(e.code), Value::string(e.message)]),
            }
        });
        drop(lock);
        assert_eq!(Value::Array(results.into()), expected, "{op}");
        if op != "release-denied" {
            assert_eq!(CLOSES.swap(0, Ordering::SeqCst), 1, "{op}");
        }
    }
    oracle.finish();
}

#[test]
// agiw/state_lock.py: def _open_lock(path)
fn windows_lock_callbacks() {
    let mut oracle = Oracle::new(include_str!("state_lock.pyfragment"));
    for op in ["win-empty", "win-existing", "win-busy", "win-reparse"] {
        let state = oracle.home.join(op);
        let path = state.with_file_name(format!("{op}.agiw-lock"));
        let prepare = || {
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            if op == "win-existing" {
                fs::write(&path, [0, 0, 0]).unwrap();
            }
        };
        prepare();
        let expected = ask(&mut oracle, &state, op);
        prepare();
        let api = Api {
            op,
            calls: Default::default(),
        };
        let mut lock = StateLock::windows(&state, Box::new(api.clone())).unwrap();
        let result = match lock.acquire() {
            Ok(held) => {
                held.remove_if_state_gone().unwrap();
                let exists = held.path().exists();
                held.release().unwrap();
                Value::Bool(exists)
            }
            Err(e) => Value::Array(vec![Value::string(e.code), Value::string(e.message)]),
        };
        assert_eq!(
            Value::Array(vec![
                result,
                Value::Array(std::mem::take(&mut *api.calls.lock().unwrap()))
            ]),
            expected,
            "{op}"
        );
    }
    oracle.finish();
}

#[test]
// CPython 3.13, Lib/pathlib/_local.py: def mkdir(self, mode=0o777, parents=False, exist_ok=False)
fn uncreatable_lock_folder_names_the_same_path() {
    let mut oracle = Oracle::new(include_str!("state_lock.pyfragment"));
    let home = oracle.home.clone();
    let ro = home.join("ro");
    fs::create_dir(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o500)).unwrap();
    fs::write(home.join("plain"), b"plain").unwrap();

    let cases = [
        home.join("ro/a/b/state"),
        home.join("ro/a/state"),
        home.join("ro/state"),
        home.join("plain/a/b/state"),
        home.join("plain/state"),
        home.join("fresh/a/b/state"),
    ];

    let rust: Vec<_> = cases.iter().map(|path| result(path, "keep")).collect();
    fs::remove_dir_all(home.join("fresh")).unwrap();
    let py: Vec<_> = cases
        .iter()
        .map(|path| ask(&mut oracle, path, "keep"))
        .collect();

    assert_eq!(rust, py);
    let Value::Array(items) = &rust[0] else {
        panic!("error expected")
    };
    let Value::String(message) = &items[1] else {
        panic!("message expected")
    };
    assert!(message.as_str().unwrap().ends_with("ro/a'"));

    fs::set_permissions(&ro, fs::Permissions::from_mode(0o700)).unwrap();
    oracle.finish();
}
