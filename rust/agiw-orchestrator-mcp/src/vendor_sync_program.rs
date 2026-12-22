pub(crate) mod tar;

use crate::argparse::{ArgumentParser, Kind, Parsed};
use crate::bundle_nisi::pure_path;
use crate::json::{PyStr, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::python_str::{fs_text, fsdecode, fsencode};
use crate::vendor_sync::{
    asset_url, check, files, parse_manifest, valid_version, vendor_state, Directory, Error,
    MANIFEST, MAX_ARCHIVE_BYTES,
};
use agiw_posix_sys::{O_NOFOLLOW, O_NONBLOCK};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
pub use tar::unpack;

pub type Download<'a> = dyn Fn(&str, u64) -> Result<Vec<u8>, Error> + 'a;
pub type Rename<'a> = dyn Fn(&Path, &Path) -> io::Result<()> + 'a;

// vendor-sync.py: def download(url, limit)
pub fn unavailable(url: &str, _limit: u64) -> Result<Vec<u8>, Error> {
    Err(Error::value(format!("Could not download {url}")))
}

// vendor-sync.py: def regular_bytes(path, limit=None)
fn regular_bytes(path: &Path, limit: Option<u64>) -> Result<Vec<u8>, Error> {
    let name = fs_text(&fsdecode(path.file_name().unwrap_or_default()), None);
    Directory::read_regular(path.to_owned(), &name, limit, |path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(path)
    })
    .map(|(_, bytes)| bytes)
}

// vendor-sync.py: def pinned_manifest(tag, pin, archive)
fn sibling(path: &Path, suffix: Option<&str>) -> Result<PathBuf, Error> {
    let Some(parent) = path.parent().filter(|_| path != Path::new(".")) else {
        return Err(Error::value(format!(
            "PosixPath({}) has an empty name",
            filename(path)
        )));
    };
    let Some(suffix) = suffix else {
        return Ok(parent.join(MANIFEST));
    };
    let mut name = path
        .components()
        .next_back()
        .map(|part| part.as_os_str().to_owned())
        .unwrap_or_default();
    name.push(suffix);
    Ok(parent.join(name))
}

// vendor-sync.py: def pinned_manifest(tag, pin, archive)
pub fn pinned_manifest(
    tag: &str,
    pin: Option<&[u8]>,
    archive: Option<&Path>,
    download: &Download<'_>,
) -> Result<(Value, Vec<u8>), Error> {
    let matches = |manifest: &Value| {
        tag.strip_prefix('v')
            .is_some_and(|version| manifest.get("version").and_then(Value::as_str) == Some(version))
    };
    if let Some(pin) = pin {
        let current = parse_manifest(pin)?;
        if matches(&current) {
            return Ok((current, pin.to_vec()));
        }
    }
    let data = if let Some(path) = archive {
        regular_bytes(&sibling(&pure_path(path), None)?, None)?
    } else {
        let data = download(&asset_url(tag, MANIFEST), 65_536)?;
        if data.len() > 65_536 {
            return Err(Error::value("Release manifest too large"));
        }
        data
    };
    let manifest = parse_manifest(&data)?;
    if !matches(&manifest) {
        return Err(Error::value("Manifest version does not match --tag"));
    }
    Ok((manifest, data))
}

// vendor-sync.py: def rename_no_replace(source, target)
fn ctypes_path(path: &Path) -> &Path {
    let bytes = path.as_os_str().as_bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Path::new(OsStr::from_bytes(&bytes[..end]))
}

// vendor-sync.py: def rename_no_replace(source, target)
fn nul_rename_error(source: &Path, target: &Path) -> Option<io::Error> {
    const EEXIST: i32 = 17;
    let old = ctypes_path(source);
    let new = ctypes_path(target);
    if let Err(error) = old.symlink_metadata() {
        return Some(error);
    }
    match new.symlink_metadata() {
        Ok(_) => Some(io::Error::from_raw_os_error(EEXIST)),
        Err(e) if e.kind() != io::ErrorKind::NotFound || new.as_os_str().is_empty() => Some(e),
        Err(_) => new
            .parent()
            .filter(|p| !p.as_os_str().is_empty())?
            .metadata()
            .err(),
    }
}

// vendor-sync.py: def rename_no_replace(source, target)
pub fn rename_no_replace(source: &Path, target: &Path, rename: &Rename<'_>) -> Result<(), Error> {
    rename(source, target).map_err(|e| {
        let e = if e.kind() == io::ErrorKind::InvalidInput
            && e.raw_os_error().is_none()
            && [source, target]
                .iter()
                .any(|p| p.as_os_str().as_bytes().contains(&0))
        {
            let Some(error) = nul_rename_error(source, target) else {
                return Error::value("embedded null byte");
            };
            error
        } else {
            e
        };
        if e.raw_os_error().is_none() {
            return Error::io(e, source);
        }
        let detail = os_error(&e, Some(filename(source)), Some(filename(target)));
        Error {
            class: detail.os_error_class(),
            message: detail.text(),
        }
    })
}

// vendor-sync.py: def sync(tag, dest, archive)
fn archive_size(manifest: &Value) -> Result<u64, Error> {
    if let Some(Value::Integer(value)) = manifest.get("archive_bytes") {
        if let Ok(n @ 0..=MAX_ARCHIVE_BYTES) = value.parse() {
            return Ok(n);
        }
    }
    Err(Error::value("Archive size or SHA-256 mismatch"))
}

// vendor-sync.py: def sync(tag, dest, archive)
fn present(path: &Path) -> Result<bool, Error> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.raw_os_error().map(crate::peer_feed::errno_name),
                Some("ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP")
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(Error::io(e, path)),
    }
}

// vendor-sync.py: def sync(tag, dest, archive)
pub fn sync(
    tag: &str,
    dest: &Path,
    archive: Option<&Path>,
    download: &Download<'_>,
    rename: &Rename<'_>,
    stderr: &mut String,
) -> Result<Value, Error> {
    if !tag.strip_prefix('v').is_some_and(valid_version) {
        return Err(Error::value("Expected a release tag such as v0.3.2"));
    }
    let dest = pure_path(dest);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(e, parent))?;
    }
    let work = sibling(&dest, Some(".sync"))?;
    let stage = work.join("next");
    let previous = work.join("previous");
    fs::create_dir(&work).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Error::value(format!(
                "Sync workspace already exists: {}. See the Nisi guide for recovery.",
                work.display()
            ))
        } else {
            Error::io(e, &work)
        }
    })?;
    let mut backup_moved = false;
    let publish = (|| {
        let before = present(&dest)?.then(|| vendor_state(&dest)).transpose()?;
        let pin = before.as_ref().and_then(|state| state.pin.as_deref());
        let (manifest, pin) = pinned_manifest(tag, pin, archive, download)?;
        let size = archive_size(&manifest)?;
        let data = match archive {
            Some(path) => regular_bytes(&pure_path(path), Some(size))?,
            None => download(
                manifest
                    .get("archive_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                size,
            )?,
        };
        fs::create_dir(&stage).map_err(|e| Error::io(e, &stage))?;
        unpack(&data, &stage, &manifest)?;
        let path = stage.join(MANIFEST);
        File::create_new(&path)
            .and_then(|mut file| file.write_all(&pin))
            .map_err(|e| Error::io(e, &path))?;
        check(&stage)?;
        if let Some(before) = before {
            rename_no_replace(&dest, &previous, rename)?;
            backup_moved = true;
            if vendor_state(&previous)? != before {
                return Err(Error::value("Vendor destination changed during staging"));
            }
        }
        rename_no_replace(&stage, &dest, rename)?;
        Ok(manifest)
    })();
    if publish.is_err() {
        if backup_moved && !present(&dest)? {
            rename_no_replace(&previous, &dest, rename)?;
        }
        if !present(&previous)? {
            fs::remove_dir_all(&work).map_err(|e| Error::io(e, &work))?;
        }
    } else if backup_moved {
        stderr.push_str(&format!(
            "Published {}. Previous bundle retained at {} for manual cleanup.\n",
            dest.display(),
            previous.display()
        ));
    } else if fs::remove_dir(&work).is_err() {
        stderr.push_str(&format!(
            "Published {}. Workspace cleanup is pending at {}.\n",
            dest.display(),
            work.display()
        ));
    }
    publish
}

// vendor-sync.py: def main()
pub fn main(
    argv: &[PyStr],
    columns: Option<&str>,
    download: &Download<'_>,
    rename: &Rename<'_>,
) -> (u8, String, String) {
    let mut parser = ArgumentParser::new(
        "vendor-sync.py",
        Some("Sync or check a vendored Nisi GitHub release."),
    );
    parser.add_subparsers("command", true);
    let sync_args = parser.add_parser("sync", None);
    sync_args.add_argument(&["--tag"], Kind::Store).required = true;
    sync_args.add_argument(&["--archive"], Kind::Store);
    sync_args.add_argument(&["--dest"], Kind::Store).required = true;
    parser
        .add_parser("check", None)
        .add_argument(&["--dest"], Kind::Store)
        .required = true;
    let args = match parser.parse_py_args(argv, columns) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => return (code, stdout, stderr),
        Parsed::Namespace(args) => args,
    };
    let text = |key: &str| {
        args.get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
    };
    let path = |key: &str| {
        args.get(key)
            .and_then(|value| value.as_pystr())
            .and_then(|value| fsencode(value).ok())
            .map(PathBuf::from)
    };
    let command = text("command");
    let mut stderr = String::new();
    let run = (|| {
        let dest = pure_path(&path("dest").unwrap_or_default());
        let dest = std::path::absolute(&dest).map_err(|e| Error::io(e, &dest))?;
        let manifest = if command == "sync" {
            sync(
                text("tag"),
                &dest,
                path("archive").as_deref(),
                download,
                rename,
                &mut stderr,
            )?
        } else {
            check(&dest)?
        };
        let version = manifest
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok::<_, Error>(format!(
            "Nisi {version} {command} passed ({} files)\n",
            files(&manifest)?.len()
        ))
    })();
    match run {
        Ok(stdout) => (0, stdout, stderr),
        Err(error) => {
            stderr.push_str(&format!(
                "Nisi vendor {command} failed: {}\n",
                error.message
            ));
            (1, String::new(), stderr)
        }
    }
}
