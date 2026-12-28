use crate::argparse::{ArgumentParser, Help, Kind, Parsed};
use crate::export_build_inputs::file_error;
use crate::json::{text::utf8_with_message, PyStr};
use crate::python_casefold::casefold;
use crate::python_str::{fs_text, fsdecode, repr, splitlines, universal_newlines, utf8_decode};
use crate::{posix_path, sha256, urandom};
use agiw_posix_sys::{at, openat_read, peer_feed};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

pub const SUM_NAME: &str = "SHA256SUMS.txt";

fn entry(directory: &fs::File, name: &OsStr) -> io::Result<Option<peer_feed::EntryInfo>> {
    match peer_feed::stat_at(directory, name) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn files(directory: &fs::File, writing: bool) -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    let listed = at::entries(directory, usize::MAX)?;
    let target = entry(directory, OsStr::new(SUM_NAME))?;
    let canonical = listed.iter().any(|n| n == SUM_NAME);
    for name in listed {
        if name == SUM_NAME {
            continue;
        }
        let Some(info) = entry(directory, &name)? else {
            continue;
        };
        if !canonical
            && name
                .to_str()
                .is_some_and(|s| casefold(s) == casefold(SUM_NAME))
            && target
                .as_ref()
                .is_some_and(|t| (t.dev, t.ino) == (info.dev, info.ino))
        {
            if writing {
                return Err(io::Error::other(format!(
                    "refusing to replace {}: matches {SUM_NAME} on this volume",
                    name.to_string_lossy()
                )));
            }
            continue;
        }
        if info.regular {
            found.push(name);
        }
    }
    found.sort_by_cached_key(|name| fsdecode(name));
    Ok(found)
}

fn digest(directory: &fs::File, name: &OsStr) -> io::Result<String> {
    let file = openat_read(directory, name, false)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    sha256::hexdigest_reader(file)
}

fn line(directory: &fs::File, name: &OsStr) -> io::Result<PyStr> {
    let text = name.to_string_lossy();
    if splitlines(&text) != [text.as_ref()] {
        return Err(io::Error::other(
            "refusing to write checksums for a file name containing a line break",
        ));
    }
    let digest = digest(directory, name)?;
    Ok(PyStr::from(digest) + "  " + &fsdecode(name) + "\n")
}

// make_sha256sums.py: def write_sums(folder)
pub fn write_sums(folder: &Path) -> io::Result<()> {
    write_sums_with(folder, |file, bytes| file.write_all(bytes))
}

// make_sha256sums.py: def write_sums(folder)
pub(crate) fn write_sums_with(
    folder: &Path,
    write: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let parent = fs::File::open(folder).map_err(|e| file_error(e, Some(folder), None))?;
    let target_name = OsStr::new(SUM_NAME);
    let previous = entry(&parent, target_name)?;
    let mut body = PyStr::new();
    for name in files(&parent, true)? {
        body.append(&line(&parent, &name)?);
    }
    let directory = posix_path::absolute_path(folder).map_err(|(_, msg)| io::Error::other(msg))?;
    let (mut temporary, mut pin) =
        urandom::temporary(&directory, &format!(".{SUM_NAME}."), 20, |base| {
            let mut name = base
                .file_name()
                .ok_or(io::ErrorKind::InvalidInput)?
                .to_owned();
            name.push(".tmp");
            peer_feed::create_at(&parent, &name)
        })
        .map_err(|error| match error {
            urandom::TempError::Entropy(e) => file_error(e, None, None),
            urandom::TempError::Create(mut path, e) => {
                path.as_mut_os_string().push(".tmp");
                file_error(e, Some(&path), None)
            }
            urandom::TempError::Exhausted => {
                io::Error::other("FileExistsError: [Errno 17] No usable temporary file name found")
            }
        })?;
    temporary.as_mut_os_string().push(".tmp");
    let name = temporary.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let opened = pin.metadata().map_err(|e| file_error(e, None, None))?;
    let owns_entry = || match peer_feed::stat_at(&parent, name) {
        Ok(info) => Ok(info.dev == opened.dev() && info.ino == opened.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(file_error(e, Some(&temporary), None)),
    };
    // Pin the inode across rename and cleanup without duplicating the writer:
    // the checked close below must close the last writable handle.
    let publish = || -> io::Result<()> {
        // The umask may leave the private file write-only. Use the creating
        // descriptor until the completed sums have their release permissions.
        let text = utf8_with_message(&body)
            .map_err(|(_, msg)| io::Error::other(format!("UnicodeEncodeError: {msg}")))?;
        write(&mut pin, text.as_bytes()).map_err(|e| file_error(e, None, None))?;
        pin.set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| file_error(e, Some(&temporary), None))?;
        let reader = agiw_posix_sys::openat_read(&parent, name, false)
            .map_err(|e| file_error(e, Some(&temporary), None))?;
        let info = reader.metadata().map_err(|e| file_error(e, None, None))?;
        if info.dev() != opened.dev() || info.ino() != opened.ino() {
            return Err(io::Error::other("Temporary checksum file changed"));
        }
        let writer = std::mem::replace(&mut pin, reader);
        peer_feed::finish_write(writer).map_err(|e| file_error(e, None, None))?;
        let target = crate::bundle_nisi::pure_path(&folder.join(SUM_NAME));
        let current = folder.metadata()?;
        let original = parent.metadata()?;
        if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
            return Err(io::Error::other("Checksum directory changed"));
        }
        let refuse = || io::Error::other(format!("refusing to replace {SUM_NAME}"));
        if let Some(old) = &previous {
            let current = entry(&parent, target_name)?.ok_or_else(refuse)?;
            if current.symlink || (old.dev, old.ino) != (current.dev, current.ino) {
                return Err(refuse());
            }
        }
        if !owns_entry()? {
            return Err(io::Error::other("Temporary checksum file changed"));
        }
        if previous.is_none() {
            at::rename_no_replace_at(&parent, name, target_name).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    refuse()
                } else {
                    file_error(e, Some(&temporary), Some(&target))
                }
            })
        } else {
            peer_feed::rename_at(&parent, name, target_name)
                .map_err(|e| file_error(e, Some(&temporary), Some(&target)))
        }
    };
    let result = publish();
    if result.is_err() && owns_entry()? {
        if let Err(error) = peer_feed::unlink_at(&parent, name) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(file_error(error, Some(&temporary), None));
            }
        }
    }
    drop(pin);
    result
}

// make_sha256sums.py: def check_sums(folder)
pub fn check_sums(folder: &Path) -> io::Result<Vec<String>> {
    let directory = fs::File::open(folder)?;
    if !entry(&directory, OsStr::new(SUM_NAME))?.is_some_and(|info| info.regular) {
        return Ok(vec![format!("{SUM_NAME} is missing")]);
    }
    let mut data = Vec::new();
    std::io::Read::read_to_end(
        &mut openat_read(&directory, OsStr::new(SUM_NAME), false)?,
        &mut data,
    )?;
    let decoded = utf8_decode(&data)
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
    for name in files(&directory, false)? {
        if !name.to_str().is_some_and(|s| seen.contains(s)) {
            problems.push(format!(
                "missing from {SUM_NAME}: {}",
                fs_text(&fsdecode(&name), None)
            ));
        }
    }
    for (name, expected) in listed {
        if name.contains('\0')
            || !entry(&directory, OsStr::new(name))?.is_some_and(|info| info.regular)
        {
            problems.push(format!("missing file: {name}"));
        } else if digest(&directory, OsStr::new(name))? != expected {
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
