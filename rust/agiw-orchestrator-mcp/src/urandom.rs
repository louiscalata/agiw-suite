use std::fs::DirBuilder;
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

// CPython 3.13, Modules/posixmodule.c: os_urandom_impl
pub fn bytes(count: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; count];
    agiw_posix_sys::entropy::fill(&mut buffer).expect("os.urandom");
    buffer
}

// CPython 3.13, Lib/secrets.py: def token_hex(nbytes=None)
pub fn token_hex(count: usize) -> String {
    bytes(count).iter().map(|b| format!("{b:02x}")).collect()
}

const NAME_CHARACTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

// CPython 3.13, Lib/tempfile.py: class _RandomNameSequence.__next__(self)
pub(crate) fn random_name(data: &[u8]) -> String {
    data.iter()
        .map(|b| NAME_CHARACTERS[*b as usize % NAME_CHARACTERS.len()] as char)
        .collect()
}

// CPython 3.13, Lib/tempfile.py: def _candidate_tempdir_list()
pub fn gettempdir() -> PathBuf {
    for name in ["TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            let path = PathBuf::from(value);
            if path.is_dir() {
                return crate::posix_path::absolute_path(&path);
            }
        }
    }
    PathBuf::from("/tmp")
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
pub fn mkdtemp(prefix: &str) -> PathBuf {
    try_mkdtemp(&gettempdir(), prefix).expect("mkdtemp")
}

// CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
pub(crate) fn try_mkdtemp(parent: &Path, prefix: &str) -> io::Result<PathBuf> {
    temporary(parent, prefix, 238_328, |path| {
        DirBuilder::new().mode(0o700).create(path)
    })
    .map(|(path, ())| path)
    .map_err(|error| match error {
        TempError::Entropy(e) | TempError::Create(_, e) => e,
        TempError::Exhausted => ErrorKind::AlreadyExists.into(),
    })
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
        let mut data = [0; 8];
        agiw_posix_sys::entropy::fill(&mut data).map_err(TempError::Entropy)?;
        let path = parent.join(format!("{prefix}{}", random_name(&data)));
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
        let token = token_hex(3);
        assert_eq!(token.len(), 6);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn mkdtemp_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = mkdtemp("agiw-test-");
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777,
            0o700
        );
        std::fs::remove_dir(&path).expect("rmdir");
    }
}
