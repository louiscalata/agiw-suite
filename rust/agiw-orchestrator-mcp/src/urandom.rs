use crate::mem_guard_common::io_error_parts;
use crate::posix_path::PathResult;
use crate::python_str::{fsdecode, repr};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

// CPython 3.13, Modules/posixmodule.c: os_urandom_impl
pub fn bytes(count: usize) -> io::Result<Vec<u8>> {
    bytes_with(count, agiw_posix_sys::entropy::fill)
}

// CPython 3.13, Modules/posixmodule.c: os_urandom_impl
fn bytes_with(count: usize, fill: impl FnOnce(&mut [u8]) -> io::Result<()>) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; count];
    fill(&mut buffer)?;
    Ok(buffer)
}

// CPython 3.13, Lib/secrets.py: def token_hex(nbytes=None)
pub fn token_hex(count: usize) -> io::Result<String> {
    token_hex_with(count, agiw_posix_sys::entropy::fill)
}

// CPython 3.13, Lib/secrets.py: def token_hex(nbytes=None)
pub fn token_hex_with(
    count: usize,
    fill: impl FnOnce(&mut [u8]) -> io::Result<()>,
) -> io::Result<String> {
    Ok(bytes_with(count, fill)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

const NAME_CHARACTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
const TMP_MAX: usize = 20;

// CPython 3.13, Lib/tempfile.py: class _RandomNameSequence.__next__(self)
fn random_name() -> io::Result<String> {
    let mut bytes = [0; 8];
    agiw_posix_sys::entropy::fill(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|b| NAME_CHARACTERS[*b as usize % NAME_CHARACTERS.len()] as char)
        .collect())
}

// CPython 3.13, Lib/tempfile.py: def _candidate_tempdir_list()
fn candidate_tempdir_list(
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = ["TMPDIR", "TEMP", "TMP"]
        .into_iter()
        .filter_map(environment)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .collect();
    dirs.extend(["/tmp", "/var/tmp", "/usr/tmp"].map(PathBuf::from));
    dirs.push(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    dirs
}

// CPython 3.13, Lib/posixpath.py: def abspath(path)
fn abspath(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let raw = absolute.as_os_str().as_encoded_bytes();
    let mut result = if raw.starts_with(b"//") && !raw.starts_with(b"///") {
        PathBuf::from("//")
    } else {
        PathBuf::from("/")
    };
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::Normal(name) => result.push(name),
            _ => {}
        }
    }
    Ok(result)
}

// CPython 3.13, Lib/tempfile.py: def _get_default_tempdir(dirlist=None)
fn probe(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(agiw_posix_sys::O_NOFOLLOW)
        .mode(0o600)
        .open(path)?;
    let written = loop {
        match file.write(b"blat") {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            result => break result,
        }
    };
    let closed = agiw_posix_sys::peer_feed::finish_write(file);
    fs::remove_file(path)?;
    closed?;
    written.map(|_| ())
}

// CPython 3.13, Lib/tempfile.py: def _get_default_tempdir(dirlist=None)
fn default_tempdir(dirs: &[PathBuf]) -> io::Result<PathBuf> {
    for dir in dirs {
        let dir = if dir.as_os_str() == "." {
            dir.clone()
        } else {
            abspath(dir)?
        };
        for _ in 0..TMP_MAX {
            match probe(&dir.join(random_name()?)) {
                Ok(()) => return Ok(dir),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
    }
    let names = dirs
        .iter()
        .map(|dir| repr(&fsdecode(dir.as_os_str())))
        .collect::<Vec<_>>()
        .join(", ");
    Err(io::Error::new(
        ErrorKind::NotFound,
        format!("No usable temporary directory found in [{names}]"),
    ))
}

// CPython 3.13, Lib/tempfile.py: def _gettempdir()
pub fn gettempdir() -> io::Result<PathBuf> {
    static TEMPDIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut cached = TEMPDIR.lock().expect("tempdir lock");
    if let Some(dir) = cached.as_ref() {
        return Ok(dir.clone());
    }
    let dir = default_tempdir(&candidate_tempdir_list(|name| std::env::var_os(name)))?;
    *cached = Some(dir.clone());
    Ok(dir)
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
pub(crate) fn mkdtemp_with(
    prefix: &str,
    environment: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> PathResult<PathBuf> {
    let dir = default_tempdir(&candidate_tempdir_list(environment))
        .map_err(|e| io_error_parts(&e, None))?;
    mkdtemp_in(prefix, &dir).map_err(mkdir_error)
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
pub fn mkdtemp(prefix: &str) -> PathResult<PathBuf> {
    let dir = gettempdir().map_err(|e| io_error_parts(&e, None))?;
    mkdtemp_in(prefix, &dir).map_err(mkdir_error)
}

// CPython 3.13, Modules/posixmodule.c: os_mkdir_impl
fn mkdir_error((error, path): (io::Error, Option<PathBuf>)) -> (&'static str, String) {
    if path
        .as_ref()
        .is_some_and(|p| p.as_os_str().as_encoded_bytes().contains(&0))
    {
        return (
            "VALUEERROR",
            "mkdir: embedded null character in path".into(),
        );
    }
    io_error_parts(&error, path.as_deref())
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
pub(crate) fn mkdtemp_in(
    prefix: &str,
    parent: &Path,
) -> Result<PathBuf, (io::Error, Option<PathBuf>)> {
    match temporary(parent, prefix, TMP_MAX, |path| {
        DirBuilder::new().mode(0o700).create(path)
    }) {
        Ok((path, ())) => abspath(&path).map_err(|error| (error, None)),
        Err(TempError::Entropy(error)) => Err((error, None)),
        Err(TempError::Create(path, error)) => Err((error, Some(path))),
        Err(TempError::Exhausted) => Err((
            io::Error::new(
                ErrorKind::AlreadyExists,
                "No usable temporary directory name found",
            ),
            None,
        )),
    }
}

pub(crate) enum TempError {
    Entropy(io::Error),
    Create(PathBuf, io::Error),
    Exhausted,
}

// CPython 3.13, Lib/tempfile.py: def _mkstemp_inner(dir, pre, suf, flags, output_type)
pub(crate) fn temporary<T>(
    parent: &Path,
    prefix: &str,
    attempts: usize,
    create: impl Fn(&Path) -> io::Result<T>,
) -> Result<(PathBuf, T), TempError> {
    for _ in 0..attempts {
        let name = random_name().map_err(TempError::Entropy)?;
        let path = parent.join(format!("{prefix}{name}"));
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(TempError::Create(path, error)),
        }
    }
    Err(TempError::Exhausted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // CPython 3.13, Lib/secrets.py: def token_hex(nbytes=None)
    fn token_hex_shape() {
        let token = token_hex(3).unwrap();
        assert_eq!(token.len(), 6);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn mkdtemp_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = mkdtemp("agiw-test-").expect("mkdtemp");
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777,
            0o700
        );
        std::fs::remove_dir(&path).expect("rmdir");
    }
}
