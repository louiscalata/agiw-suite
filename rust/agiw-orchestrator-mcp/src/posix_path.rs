use crate::json::PyStr;
use std::path::{Path, PathBuf};

pub type PathResult<T> = Result<T, (&'static str, String)>;

// CPython 3.13, Lib/pathlib/_abc.py: def exists(self, *, follow_symlinks=True)
pub(crate) fn predicate_stat(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match path_metadata(path) {
        Err(_) if path.as_os_str().as_encoded_bytes().contains(&0) => Ok(None),
        result => result,
    }
}

// CPython 3.13, Modules/posixmodule.c: os_getcwd_impl
pub(crate) fn cwd_error(error: std::io::Error) -> (&'static str, String) {
    if error.raw_os_error().is_none() {
        return ("OSERROR", error.to_string());
    }
    let error = crate::mem_guard_common::os_error(&error, None, None);
    (error.code(), error.text())
}

// CPython 3.13, Lib/pathlib/_local.py: def _parse_path(cls, path) and PurePath.__str__
pub fn pure(text: &str) -> String {
    let anchor = if text.starts_with("//") && !text.starts_with("///") {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = text
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let joined = anchor.to_string() + &parts.join("/");
    if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

// CPython 3.13, Lib/pathlib/_local.py: def _parse_path(cls, path) and PurePath.__str__
pub fn pure_text(text: &PyStr) -> PyStr {
    if let Some(s) = text.as_str() {
        return pure(s).into();
    }
    let anchor = if text.starts_with("//") && !text.starts_with("///") {
        "//"
    } else if text.starts_with("/") {
        "/"
    } else {
        ""
    };
    let parts: Vec<_> = text
        .split('/')
        .filter(|p| !p.is_empty() && p != ".")
        .collect();
    PyStr::from(anchor) + &PyStr::join(&parts, "/")
}

// CPython 3.13, Lib/posixpath.py: def normpath(path)
pub fn normpath(text: &str) -> String {
    if text.is_empty() {
        return ".".to_string();
    }
    let anchor = if text.starts_with("//") && !text.starts_with("///") {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." if !anchor.is_empty() && parts.is_empty() => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = anchor.to_string() + &parts.join("/");
    if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
pub fn expanduser(text: &str, home: Option<&str>) -> String {
    try_expanduser(text, home).unwrap_or_else(|_| text.to_owned())
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
pub fn try_expanduser(text: &str, home: Option<&str>) -> Result<String, &'static str> {
    try_expanduser_with(text, home, agiw_posix_sys::passwd_home)?.into_string()
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
pub fn try_expanduser_with(
    text: &str,
    home: Option<&str>,
    passwd_home: impl FnOnce(Option<&str>) -> Option<std::ffi::OsString>,
) -> Result<PyStr, &'static str> {
    expand_with(&text.into(), home.map(PyStr::from).as_ref(), passwd_home)
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
pub fn try_expanduser_text(text: &PyStr, home: Option<&PyStr>) -> Result<PyStr, &'static str> {
    expand_with(text, home, agiw_posix_sys::passwd_home)
}

// CPython 3.13, Lib/posixpath.py: def expanduser(path)
fn expand_with(
    text: &PyStr,
    home: Option<&PyStr>,
    passwd_home: impl FnOnce(Option<&str>) -> Option<std::ffi::OsString>,
) -> Result<PyStr, &'static str> {
    if !text.starts_with("~") {
        return Ok(text.clone());
    }
    let slash = text
        .codepoints()
        .position(|c| c == 47)
        .unwrap_or(text.len());
    let user = text.slice(1, slash);
    if user.contains("\0") {
        return Err("embedded null byte");
    }
    let directory = match (user.as_str(), home) {
        (Some(""), Some(home)) => home.clone(),
        (Some(name), _) => {
            let Some(directory) = passwd_home((!name.is_empty()).then_some(name)) else {
                return Ok(text.clone());
            };
            crate::python_str::fsdecode(&directory)
        }
        (None, _) => return Ok(text.clone()),
    };
    let end = directory.len()
        - directory
            .codepoints()
            .rev()
            .take_while(|&c| c == u32::from('/'))
            .count();
    let mut expanded = directory.slice(0, end);
    expanded.append(&text.slice(slash, text.len()));
    if expanded.is_empty() {
        expanded.push('/');
    }
    Ok(expanded)
}

// CPython 3.13, Lib/posixpath.py: def join(a, *p) with one component
pub fn posix_join(directory: &str, name: &str) -> String {
    if name.starts_with('/') || directory.is_empty() {
        return name.to_string();
    }
    if directory.ends_with('/') {
        format!("{directory}{name}")
    } else {
        format!("{directory}/{name}")
    }
}

// CPython 3.13, Lib/posixpath.py: def abspath(path)
pub fn absolute_path(path: &Path) -> PathResult<PathBuf> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let absolute = std::path::absolute(path).map_err(cwd_error)?;
    let mut normalized = PathBuf::new();
    for part in absolute.components() {
        if part == std::path::Component::ParentDir {
            normalized.pop();
        } else {
            normalized.push(part);
        }
    }
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.starts_with(b"//") && !raw.starts_with(b"///") {
        let mut anchored = std::ffi::OsString::from("/");
        anchored.push(normalized);
        return Ok(anchored.into());
    }
    Ok(normalized)
}

// CPython 3.13, Lib/posixpath.py: def abspath(path)
pub fn abspath(text: &str) -> PathResult<PathBuf> {
    if text.starts_with('/') {
        return Ok(normpath(text).into());
    }
    absolute_path(Path::new(text))
}

// CPython 3.13, Lib/pathlib/_abc.py: def _ignore_error(exception)
pub(crate) fn path_metadata(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    use std::io::ErrorKind;
    const ELOOP: i32 = if cfg!(target_os = "linux") { 40 } else { 62 };
    const EBADF: i32 = 9;
    match path.metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e)
            if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                || matches!(e.raw_os_error(), Some(ELOOP | EBADF)) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

// CPython 3.13, Lib/pathlib/_local.py: def joinpath(self, *pathsegments)
pub fn join(base: &str, name: &str) -> PathBuf {
    let base = pure(base);
    let joined = if name.starts_with('/') || base == "." {
        name.to_string()
    } else {
        posix_join(&base, name)
    };
    Path::new(&pure(&joined)).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_matches_pathlib() {
        assert_eq!(join("/", "inbox"), Path::new("/inbox"));
        assert_eq!(join("//", "inbox"), Path::new("//inbox"));
        assert_eq!(join("///", "inbox"), Path::new("/inbox"));
        assert_eq!(join("//x/", "inbox"), Path::new("//x/inbox"));
        assert_eq!(join("", "inbox"), Path::new("inbox"));
        assert_eq!(posix_join("/", "free_pool_call.py"), "/free_pool_call.py");
    }

    #[test]
    fn pure_matches_pathlib() {
        assert_eq!(pure("a//./b/"), "a/b");
        assert_eq!(pure("//x"), "//x");
        assert_eq!(pure("///x"), "/x");
        assert_eq!(pure("a/../b"), "a/../b");
        assert_eq!(pure(""), ".");
    }

    #[test]
    fn normpath_matches_posixpath() {
        assert_eq!(normpath("/a/../../b/./c/"), "/b/c");
        assert_eq!(normpath("a/../../b"), "../b");
        assert_eq!(normpath("//a/.."), "//");
        assert_eq!(normpath("a/.."), ".");
    }

    #[test]
    // CPython 3.13, Lib/posixpath.py: def expanduser(path)
    fn expanduser_matches_posixpath() {
        assert_eq!(expanduser("~/x", Some("/home/u/")), "/home/u/x");
        assert_eq!(expanduser("~", Some("/home/u/")), "/home/u");
        assert_eq!(expanduser("~", Some("/")), "/");
        assert_eq!(expanduser("~", Some("")), "/");
        assert_eq!(expanduser("~//x", Some("")), "//x");
        assert_eq!(expanduser("x/~", Some("/home/u")), "x/~");
    }
}
