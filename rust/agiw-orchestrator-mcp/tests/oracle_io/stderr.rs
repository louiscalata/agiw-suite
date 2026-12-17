use std::path::Path;
use std::process::ExitStatus;

// CPython 3.13, Lib/subprocess.py: def _translate_newlines(self, data, encoding, errors)
pub fn read(path: &Path, status: ExitStatus) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{status}: read stderr: {e}"));
    String::from_utf8(bytes)
        .unwrap_or_else(|e| panic!("{status}: invalid stderr: {}", e.as_bytes().escape_ascii()))
}
