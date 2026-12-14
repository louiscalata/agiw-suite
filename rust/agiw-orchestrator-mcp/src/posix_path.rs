use std::path::{Path, PathBuf};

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
    let Some(home) = home else {
        return text.to_string();
    };
    let rest = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => return text.to_string(),
    };
    let joined = home.trim_end_matches('/').to_string() + rest;
    if joined.is_empty() {
        "/".to_string()
    } else {
        joined
    }
}

// CPython 3.13, Lib/posixpath.py: def abspath(path)
pub fn abspath(text: &str) -> String {
    if text.starts_with('/') {
        return normpath(text);
    }
    let cwd = std::env::current_dir().expect("os.getcwd");
    normpath(&format!("{}/{}", cwd.to_str().expect("cwd is UTF-8"), text))
}

// CPython 3.13, Lib/pathlib/_local.py: def joinpath(self, *pathsegments)
pub fn join(base: &str, name: &str) -> PathBuf {
    Path::new(&pure(&format!("{base}/{name}"))).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn expanduser_matches_posixpath() {
        assert_eq!(expanduser("~/x", Some("/home/u/")), "/home/u/x");
        assert_eq!(expanduser("~", Some("/home/u/")), "/home/u");
        assert_eq!(expanduser("~", Some("/")), "/");
        assert_eq!(expanduser("~other/x", Some("/home/u")), "~other/x");
        assert_eq!(expanduser("x/~", Some("/home/u")), "x/~");
    }
}
