use crate::machine_state::resolve;
use crate::mem_guard_common::io_error_parts;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Seek, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

// CPython 3.13, Lib/pathlib/_local.py: def mkdir(self, mode=0o777, parents=False, exist_ok=False)
fn mkdir(path: &Path) -> Result<(), Error> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().expect("absolute lock path");
            if parent == path {
                Err(Error::io(e, Some(path)))
            } else {
                mkdir(parent)?;
                match fs::create_dir(path) {
                    Ok(()) => Ok(()),
                    Err(e) if !path.is_dir() => Err(Error::io(e, Some(path))),
                    Err(_) => Ok(()),
                }
            }
        }
        Err(e) if !path.is_dir() => Err(Error::io(e, Some(path))),
        Err(_) => Ok(()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    // agiw/state_lock.py: def acquire(self)
    fn new(code: &'static str, message: &str) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    // agiw/state_lock.py: def _open_lock(path)
    pub(crate) fn io(error: io::Error, path: Option<&Path>) -> Self {
        let (code, message) = io_error_parts(&error, path);
        Self { code, message }
    }

    // agiw/state_lock.py: def acquire(self)
    fn acquiring(error: io::Error, path: Option<&Path>) -> Self {
        if error.raw_os_error() == Some(13)
            || matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Deadlock
            )
        {
            Self::busy()
        } else {
            Self::io(error, path)
        }
    }

    // agiw/state_lock.py: def acquire(self)
    fn busy() -> Self {
        Self::new("STATELOCKBUSY", "the state folder lock is held")
    }
}

pub trait WindowsLock: std::fmt::Debug + Send {
    // agiw/state_lock.py: def _open_lock(path)
    fn open_shared(
        &self,
        path: &Path,
        access: u32,
        share: u32,
        disposition: u32,
        flags: u32,
    ) -> Result<File, Error>;
    // agiw/state_lock.py: def acquire(self)
    fn is_reparse(&self, file: &File) -> bool;
    // agiw/state_lock.py: def acquire(self)
    fn try_lock(&self, file: &File, count: u32) -> io::Result<()>;
    // agiw/state_lock.py: def release(self)
    fn unlock(&self, file: &File, count: u32) -> io::Result<()>;
}

// agiw/state_lock.py: def _open_lock(path)
fn open_lock(path: &Path, windows: Option<&dyn WindowsLock>) -> Result<File, Error> {
    if let Some(api) = windows {
        return api.open_shared(path, 0xc000_0000, 0x7, 4, 0x80 | 0x0020_0000);
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW)
        .mode(0o600)
        .open(path)
        .map_err(|e| Error::io(e, Some(path)))
}

#[derive(Debug)]
pub struct StateLock {
    state_dir: PathBuf,
    path: PathBuf,
    fd: Option<File>,
    windows: Option<Box<dyn WindowsLock>>,
    stat: fn(&Path) -> io::Result<fs::Metadata>,
    close: fn(File) -> io::Result<()>,
}

impl StateLock {
    // agiw/state_lock.py: def __init__(self, state_dir)
    pub fn new(state_dir: &Path) -> Result<Self, Error> {
        Self::with_io(
            state_dir,
            Path::metadata,
            agiw_posix_sys::peer_feed::finish_write,
        )
    }

    // agiw/state_lock.py: def __init__(self, state_dir)
    pub fn with_io(
        state_dir: &Path,
        stat: fn(&Path) -> io::Result<fs::Metadata>,
        close: fn(File) -> io::Result<()>,
    ) -> Result<Self, Error> {
        let state_dir = resolve(state_dir).map_err(|(code, message)| Error { code, message })?;
        let mut name = state_dir
            .file_name()
            .ok_or_else(|| Error::new("VALUEERROR", "PosixPath('/') has an empty name"))?
            .to_owned();
        name.push(".agiw-lock");
        let path = state_dir.with_file_name(name);
        Ok(Self {
            state_dir,
            path,
            fd: None,
            windows: None,
            stat,
            close,
        })
    }

    // agiw/state_lock.py: def __init__(self, state_dir)
    pub fn windows(state_dir: &Path, api: Box<dyn WindowsLock>) -> Result<Self, Error> {
        let mut lock = Self::new(state_dir)?;
        lock.windows = Some(api);
        Ok(lock)
    }

    // agiw/state_lock.py: def __init__(self, state_dir)
    pub fn path(&self) -> &Path {
        &self.path
    }

    // agiw/state_lock.py: def acquire(self)
    fn verify(
        &self,
        fd: &File,
        message: &str,
        error: fn(io::Error, Option<&Path>) -> Error,
    ) -> Result<(), Error> {
        let held = fd.metadata().map_err(|e| error(e, None))?;
        let named = (self.stat)(&self.path).map_err(|e| error(e, Some(&self.path)))?;
        if (held.dev(), held.ino()) != (named.dev(), named.ino()) {
            return Err(Error::new("OSERROR", message));
        }
        Ok(())
    }

    // agiw/state_lock.py: def acquire(self)
    pub fn acquire(&mut self) -> Result<&mut Self, Error> {
        if self.fd.is_some() {
            return Err(Error::new(
                "RUNTIMEERROR",
                "state lock is already held by this object",
            ));
        }
        let parent = self.path.parent().expect("absolute lock path");
        mkdir(parent)?;
        let mut fd = open_lock(&self.path, self.windows.as_deref())?;
        if let Err(error) = self.lock_file(&mut fd) {
            (self.close)(fd).map_err(|e| Error::io(e, None))?;
            return Err(error);
        }
        self.fd = Some(fd);
        Ok(self)
    }

    // agiw/state_lock.py: def acquire(self)
    fn lock_file(&self, fd: &mut File) -> Result<(), Error> {
        let windows = self.windows.as_deref();
        let error = |e| Error::acquiring(e, None);
        let metadata = fd.metadata().map_err(error)?;
        if !metadata.is_file() || windows.is_some_and(|api| api.is_reparse(fd)) {
            return Err(Error::new(
                "OSERROR",
                "the state lock is not a regular file",
            ));
        }
        let locked = if let Some(api) = windows {
            if metadata.len() == 0 {
                fd.write_all(&[0]).map_err(error)?;
            }
            fd.rewind().map_err(error)?;
            api.try_lock(fd, 1).map_err(TryLockError::Error)
        } else {
            fd.try_lock()
        };
        match locked {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::busy()),
            Err(TryLockError::Error(e)) => return Err(error(e)),
        }
        self.verify(
            fd,
            "the state lock file changed; retry the command",
            Error::acquiring,
        )
    }

    // agiw/state_lock.py: def remove_if_state_gone(self)
    pub fn remove_if_state_gone(&self) -> Result<(), Error> {
        let fd = self
            .fd
            .as_ref()
            .ok_or_else(|| Error::new("RUNTIMEERROR", "state lock is not held"))?;
        match self.state_dir.symlink_metadata() {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.verify(fd, "the state lock file changed during purge", Error::io)?;
                fs::remove_file(&self.path).map_err(|e| Error::io(e, Some(&self.path)))
            }
            Err(e) => Err(Error::io(e, Some(&self.state_dir))),
        }
    }

    // agiw/state_lock.py: def release(self)
    pub fn release(&mut self) -> Result<(), Error> {
        if let Some(mut fd) = self.fd.take() {
            let unlocked = if let Some(api) = &self.windows {
                fd.rewind().and_then(|()| api.unlock(&fd, 1))
            } else {
                fd.unlock()
            };
            (self.close)(fd).map_err(|e| Error::io(e, None))?;
            unlocked.map_err(|e| Error::io(e, None))?;
        }
        Ok(())
    }

    // agiw/state_lock.py: def __enter__(self)
    pub fn enter(state_dir: &Path) -> Result<Self, Error> {
        let mut lock = Self::new(state_dir)?;
        lock.acquire()?;
        Ok(lock)
    }
}

impl Drop for StateLock {
    // agiw/state_lock.py: def __exit__(self, *_exc)
    fn drop(&mut self) {
        let _ = self.release();
    }
}
