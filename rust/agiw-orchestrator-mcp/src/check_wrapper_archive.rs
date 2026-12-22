use crate::{
    json::PyStr, posix_path, python_str, sha256, vendor_sync::Error, vendor_sync_program::tar,
};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

const SCRIPT: &str = "scripts/appstore-distribution.sh";
pub const REQUIRED: [&str; 10] = [
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-idle.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-generating.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-memory-watch.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-recovering.json",
    SCRIPT,
    "scripts/check-web-edition.sh",
    "scripts/web-edition/test_web_edition.mjs",
    "scripts/web-edition/feature-denylist.txt",
    "scripts/web-edition/engine.mjs",
    "RUNTIME-MANIFEST.sha256",
];
pub const FORBIDDEN: [&str; 2] = [
    "VendorRuntime/NisiNode",
    "App/Resources/node-runtime/bin/node",
];

// check-wrapper-archive.py: def names_of(archive)
fn failure(error: Error) -> io::Error {
    let prefix = if error.class == "ReadError" {
        "Traceback (most recent call last):\ntarfile."
    } else {
        ""
    };
    io::Error::other(format!("{prefix}{}: {}", error.class, error.message))
}

// check-wrapper-archive.py: def names_of(archive)
fn clean(name: &PyStr) -> PyStr {
    name.codepoints()
        .skip_while(|&c| c == 46 || c == 47)
        .collect()
}

// check-wrapper-archive.py: def names_of(archive)
pub fn names_of(archive: &Path) -> io::Result<HashSet<PyStr>> {
    Ok(tar::members(&fs::read(archive)?, &mut Vec::new())
        .map_err(failure)?
        .iter()
        .map(|member| clean(&member.name))
        .filter(|name| !name.is_empty())
        .collect())
}

// posixpath.py: def normpath(path)
fn normalized(name: &PyStr) -> PyStr {
    if let Some(text) = name.as_str() {
        return posix_path::normpath(text).into();
    }
    let anchor = if name.starts_with("//") && !name.starts_with("///") {
        "//"
    } else if name.starts_with("/") {
        "/"
    } else {
        ""
    };
    let mut parts = Vec::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if parts.last().is_some_and(|last: &PyStr| last != "..") {
                parts.pop();
                continue;
            }
            if parts.is_empty() && !anchor.is_empty() {
                continue;
            }
        }
        parts.push(part);
    }
    if parts.is_empty() && anchor.is_empty() {
        return ".".into();
    }
    PyStr::from(anchor) + &PyStr::join(&parts, "/")
}

// check-wrapper-archive.py: def text_of(archive, suffix)
pub fn text_of(archive: &Path, suffix: &str) -> io::Result<String> {
    let bytes = fs::read(archive)?;
    let mut inflated = Vec::new();
    let entries = tar::members(&bytes, &mut inflated).map_err(failure)?;
    let mut index = entries
        .iter()
        .position(|m| clean(&m.name) == suffix)
        .ok_or_else(|| io::Error::other(format!("missing {suffix}")))?;
    const MAX_LINKS: usize = 992;
    let mut visited = HashSet::new();
    let names = std::cell::OnceCell::new();
    while visited.len() <= MAX_LINKS && visited.insert(index) {
        let member = &entries[index];
        match member.kind {
            b'1' | b'2' => {
                let names = names.get_or_init(|| {
                    entries
                        .iter()
                        .map(|m| normalized(&m.name))
                        .collect::<Vec<_>>()
                });
                let (scope, target) = if member.kind == b'1' {
                    (&names[..index], member.link.clone())
                } else {
                    let parent = member
                        .name
                        .rsplit_once("/")
                        .map(|(p, _)| p)
                        .unwrap_or_default();
                    let target = if parent.is_empty() {
                        member.link.clone()
                    } else if member.link.is_empty() {
                        parent
                    } else {
                        parent + "/" + &member.link
                    };
                    (&names[..], target)
                };
                let name = normalized(&target);
                index = scope.iter().rposition(|m| *m == name).ok_or_else(|| {
                    let error = format!("linkname {} not found", python_str::repr(&target));
                    io::Error::other(format!("KeyError: {}", python_str::repr(&error)))
                })?;
            }
            b'3'..=b'6' => return Err(io::Error::other(format!("missing text {suffix}"))),
            _ => {
                return python_str::utf8_decode(&member.read().map_err(failure)?)
                    .map_err(|error| io::Error::other(format!("UnicodeDecodeError: {error}")))
            }
        }
    }
    Err(io::Error::other(
        "RecursionError: maximum recursion depth exceeded",
    ))
}

// check-wrapper-archive.py: def check(archive)
pub fn check(archive: &Path) -> io::Result<Vec<String>> {
    if !archive.is_file() {
        return Ok(vec![format!("missing archive {}", archive.display())]);
    }
    let mut problems = Vec::new();
    let found = names_of(archive)?;
    for path in REQUIRED {
        if !found.contains(&PyStr::from(path)) {
            problems.push(format!("missing {path}"));
        }
    }
    for path in FORBIDDEN {
        if found.contains(&PyStr::from(path)) {
            problems.push(format!("forbidden binary {path}"));
        }
    }
    if problems.is_empty() {
        let script = text_of(archive, SCRIPT)?;
        if !script.contains("RELEASE_XCODE_BUILD=27A266a") {
            problems.push("distribution pin 27A266a is absent".into());
        }
        if script.contains("27A266a") && script.contains("SKIP") {
            problems.push("distribution script names a skip for the pin".into());
        }
    }
    Ok(problems)
}

// check-wrapper-archive.py: def main()
fn report(archive: &Path) -> io::Result<(u8, String)> {
    let problems = check(archive)?;
    let digest = if archive.is_file() {
        sha256::hexdigest(&fs::read(archive)?)
    } else {
        "absent".into()
    };
    if problems.is_empty() {
        return Ok((
            0,
            format!(
                "wrapper archive {digest} OK required={} forbidden=0\n",
                REQUIRED.len()
            ),
        ));
    }
    let mut out = format!("wrapper archive {digest} FAILED\n");
    for problem in problems {
        out.push_str(&format!("- {problem}\n"));
    }
    Ok((1, out))
}

// check-wrapper-archive.py: def main()
pub fn main(argv: &[String]) -> (u8, String, String) {
    let [path] = argv else {
        return (
            1,
            String::new(),
            "usage: check-wrapper-archive.py ARCHIVE\n".into(),
        );
    };
    match report(Path::new(&posix_path::pure(path))) {
        Ok((code, out)) => (code, out, String::new()),
        Err(error) => (1, String::new(), format!("{error}\n")),
    }
}
