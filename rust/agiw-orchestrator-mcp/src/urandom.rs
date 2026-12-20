use std::fs::DirBuilder;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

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
fn random_name() -> std::io::Result<String> {
    let mut random = [0; 8];
    agiw_posix_sys::entropy::fill(&mut random)?;
    Ok(random
        .iter()
        .map(|b| NAME_CHARACTERS[*b as usize % NAME_CHARACTERS.len()] as char)
        .collect())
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
pub(crate) fn try_mkdtemp(parent: &std::path::Path, prefix: &str) -> std::io::Result<PathBuf> {
    for _ in 0..238328 {
        let path = parent.join(format!("{prefix}{}", random_name()?));
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hex_shape() {
        let token = token_hex(3);
        assert_eq!(token.len(), 6);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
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
