use crate::argparse::{ArgumentParser, Help, Kind, Parsed};
use crate::json::{text::utf8_with_message, PyStr};
use crate::python_str::{fs_text, fsdecode, repr, splitlines, universal_newlines, utf8_decode};
use crate::{posix_path, sha256};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

pub const SUM_NAME: &str = "SHA256SUMS.txt";

// make_sha256sums.py: def _files(folder)
fn files(folder: &Path) -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let path = entry.path();
        if name == SUM_NAME || path.is_symlink() || !path.is_file() {
            continue;
        }
        found.push(name);
    }
    found.sort_by_cached_key(|name| fsdecode(name));
    Ok(found)
}

// make_sha256sums.py: def _line(path)
fn line(folder: &Path, name: &OsStr) -> io::Result<PyStr> {
    let digest = sha256::hexdigest(&fs::read(folder.join(name))?);
    Ok(PyStr::from(digest) + "  " + &fsdecode(name) + "\n")
}

// make_sha256sums.py: def write_sums(folder)
pub fn write_sums(folder: &Path) -> io::Result<()> {
    let mut body = PyStr::new();
    for name in files(folder)? {
        body.append(&line(folder, &name)?);
    }
    let temporary = folder.join(format!(".{SUM_NAME}.tmp"));
    let mut file = fs::File::create(&temporary)?;
    let text = utf8_with_message(&body)
        .map_err(|(_, msg)| io::Error::other(format!("UnicodeEncodeError: {msg}")))?;
    file.write_all(text.as_bytes())?;
    drop(file);
    fs::rename(temporary, folder.join(SUM_NAME))
}

// make_sha256sums.py: def check_sums(folder)
pub fn check_sums(folder: &Path) -> io::Result<Vec<String>> {
    let target = folder.join(SUM_NAME);
    if !target.is_file() {
        return Ok(vec![format!("{SUM_NAME} is missing")]);
    }
    let decoded = utf8_decode(&fs::read(target)?)
        .map_err(|error| io::Error::other(format!("UnicodeDecodeError: {error}")))?;
    let text = universal_newlines(&decoded);
    if !text.is_empty() && !text.ends_with('\n') {
        return Ok(vec![format!("{SUM_NAME} does not end with a newline")]);
    }
    let mut seen = HashSet::new();
    let mut listed = Vec::new();
    let mut problems = Vec::new();
    for raw in splitlines(&text) {
        let Some((end, _)) = raw.char_indices().nth(64) else {
            problems.push(format!("bad line: {}", repr(raw)));
            continue;
        };
        let (digest, tail) = raw.split_at(end);
        let Some(name) = tail.strip_prefix("  ") else {
            problems.push(format!("bad line: {}", repr(raw)));
            continue;
        };
        if !digest
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            problems.push(format!("bad digest for {name}"));
        } else if matches!(name, "" | "." | ".." | SUM_NAME) || name.contains('/') {
            problems.push(format!("bad name {}", repr(name)));
        } else if !seen.insert(name) {
            problems.push(format!("duplicate name {name}"));
        } else {
            listed.push((name, digest));
        }
    }
    for name in files(folder)? {
        if !name.to_str().is_some_and(|s| seen.contains(s)) {
            problems.push(format!(
                "missing from {SUM_NAME}: {}",
                fs_text(&fsdecode(&name), None)
            ));
        }
    }
    for (name, digest) in listed {
        let path = folder.join(name);
        if !path.is_file() || path.is_symlink() {
            problems.push(format!("missing file: {name}"));
        } else if sha256::hexdigest(&fs::read(path)?) != digest {
            problems.push(format!("checksum mismatch: {name}"));
        }
    }
    Ok(problems)
}

// make_sha256sums.py: def main(argv=None)
pub fn main(argv: &[String], columns: Option<&str>) -> (u8, String, String) {
    let mut parser = ArgumentParser::new(
        "make_sha256sums.py",
        Some("Write or check SHA256SUMS.txt for a release folder."),
    );
    parser.add_argument(&["folder"], Kind::Store);
    parser.add_argument(&["--check"], Kind::StoreTrue).help =
        Help::Text("verify SHA256SUMS.txt instead of writing it".into());
    let args = match parser.parse_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout, stderr),
        Parsed::Namespace(args) => args,
    };
    let name = posix_path::pure(args["folder"].as_str().unwrap_or_default());
    let folder = Path::new(&name);
    if !folder.is_dir() {
        return (2, String::new(), format!("not a folder: {name}\n"));
    }
    let result = if args["check"].as_bool() {
        check_sums(folder)
    } else {
        write_sums(folder).map(|()| Vec::new())
    };
    match result {
        Ok(problems) if problems.is_empty() => (0, String::new(), String::new()),
        Ok(problems) => (1, String::new(), problems.join("\n") + "\n"),
        Err(error) => (1, String::new(), format!("{error}\n")),
    }
}
