use crate::activity::hex64;
use crate::bundle_nisi::pure_path;
use crate::inference_stats::type_name;
use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::nisi_release_pin::ASSET_HOSTS;
use crate::orchestrator::NISI_REPO;
use crate::python_str::{fs_text, fsdecode, repr};
use crate::service::os_error_class;
use crate::{json_bytes, sha256};
use agiw_posix_sys::{openat_read, peer_feed::entries, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(crate) const MANIFEST: &str = "manifest.json";
const CLI: &str = "bin/nisi.mjs";
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub class: &'static str,
    pub message: String,
}

pub type PackageState = BTreeMap<String, (u32, Option<String>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorState {
    pub dev: u64,
    pub ino: u64,
    pub pin: Option<Vec<u8>>,
    pub package: Option<(u32, PackageState)>,
    pub dest_mode: u32,
    pub pin_mode: Option<u32>,
}

impl Error {
    // vendor-sync.py: def parse_manifest(data)
    pub(crate) fn value(message: impl Into<String>) -> Self {
        Self {
            class: "ValueError",
            message: message.into(),
        }
    }

    // vendor-sync.py: def mode(path)
    pub(crate) fn io(error: io::Error, path: &Path) -> Self {
        if error.raw_os_error().is_none() {
            if path.as_os_str().as_bytes().contains(&0) {
                return Self::value("embedded null byte");
            }
            return Self {
                class: "OSError",
                message: error.to_string(),
            };
        }
        let error = os_error(&error, Some(filename(path)), None);
        Self {
            class: os_error_class(error.code()).unwrap_or("OSError"),
            message: error.text(),
        }
    }
}

// vendor-sync.py: def digest(data)
pub fn digest(data: &[u8]) -> String {
    sha256::hexdigest(data)
}

// vendor-sync.py: def unique_keys(items)
fn unique_keys(data: &[u8]) -> Result<Value, Error> {
    let decode = || {
        let text = json_bytes::decode_unicode(data).map_err(|e| ("UNICODEDECODEERROR", e))?;
        json::decode_with_pairs_hook(&text)
    };
    let decoded = if data
        .iter()
        .filter(|&&b| matches!(b, b'[' | b'{'))
        .nth(128)
        .is_some()
    {
        let mut result = None;
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(crate::http::THREAD_STACK)
                .spawn_scoped(scope, || result = Some(decode()))
                .map(|_| ())
        })
        .map_err(|e| Error {
            class: "OSError",
            message: e.to_string(),
        })?;
        result.ok_or_else(|| Error::value("Missing JSON result"))?
    } else {
        decode()
    };
    decoded.map_err(|(code, message)| {
        let class = match code {
            "OBJECT_PAIRS_HOOK" => return Error::value("Duplicate JSON key"),
            "UNICODEDECODEERROR" => "UnicodeDecodeError",
            "JSONDECODEERROR" => "JSONDecodeError",
            "RECURSIONERROR" => "RecursionError",
            _ => "ValueError",
        };
        Error { class, message }
    })
}

// vendor-sync.py: def asset_url(tag, name)
fn releases() -> String {
    format!("https://{}/{NISI_REPO}/releases", ASSET_HOSTS[0])
}

// vendor-sync.py: def asset_url(tag, name)
pub fn asset_url(tag: &str, name: &str) -> String {
    format!("{}/download/{tag}/{name}", releases())
}

// vendor-sync.py: def path_parts(name)
fn valid_part(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with('.')
        || !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return false;
    }
    let stem = part.split_once('.').map_or(part, |(stem, _)| stem);
    !matches!(
        stem.to_ascii_lowercase().as_bytes(),
        b"con"
            | b"prn"
            | b"aux"
            | b"nul"
            | [b'c', b'o', b'm', b'0'..=b'9']
            | [b'l', b'p', b't', b'0'..=b'9']
    )
}

// vendor-sync.py: def path_parts(name)
pub fn path_parts(name: &PyStr) -> Result<std::str::Split<'_, char>, Error> {
    if let Some(text) = name.as_str() {
        let parts = text.split('/');
        if parts.clone().all(valid_part) {
            return Ok(parts);
        }
    }
    Err(Error::value(format!("Unsafe package path: {}", repr(name))))
}

// vendor-sync.py: def parse_manifest(data)
pub(crate) fn valid_version(version: &str) -> bool {
    let (base, suffix) = match version.split_once('-') {
        Some((base, suffix)) => (base, Some(suffix)),
        None => (version, None),
    };
    let mut numbers = base.split('.');
    (0..3).all(|_| {
        numbers
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    }) && numbers.next().is_none()
        && suffix.is_none_or(|s| {
            s.split(['.', '-'])
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
        })
}

// vendor-sync.py: def parse_manifest(data)
fn field<'a>(manifest: &'a Value, key: &str) -> Result<&'a Value, Error> {
    manifest.get(key).ok_or_else(|| Error {
        class: "KeyError",
        message: repr(key),
    })
}

// vendor-sync.py: def parse_manifest(data)
fn valid_hash(value: &Value, length: usize) -> Result<bool, Error> {
    if !matches!(value, Value::String(_)) {
        return Err(Error {
            class: "TypeError",
            message: format!(
                "expected string or bytes-like object, got '{}'",
                type_name(value)
            ),
        });
    }
    if length == 64 {
        return Ok(hex64(value));
    }
    Ok(value.as_str().is_some_and(|s| {
        s.len() == length && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }))
}

// vendor-sync.py: def parse_manifest(data)
pub(crate) fn files(manifest: &Value) -> Result<&[(PyStr, Value)], Error> {
    match field(manifest, "files")? {
        Value::Object(pairs) if !pairs.is_empty() => Ok(pairs),
        _ => Err(Error::value("Expected package file hashes")),
    }
}

// vendor-sync.py: def parse_manifest(data)
pub fn parse_manifest(data: &[u8]) -> Result<Value, Error> {
    let manifest = unique_keys(data)?;
    if !matches!(manifest.get("schema"), Some(Value::Integer(n)) if n == "1") {
        return Err(Error::value("Expected a schema 1 manifest"));
    }
    let version = field(&manifest, "version")?;
    let Value::String(version) = version else {
        return Err(Error {
            class: "TypeError",
            message: format!(
                "can only concatenate str (not \"{}\") to str",
                type_name(version)
            ),
        });
    };
    let version = version.as_str().unwrap_or_default();
    if !valid_version(version) || field(&manifest, "name")?.as_str() != Some("nisi") {
        return Err(Error::value("Invalid Nisi release identity"));
    }
    let tag = format!("v{version}");
    if field(&manifest, "source_url")? != &Value::string(format!("{}/tag/{tag}", releases()))
        || field(&manifest, "archive_url")?
            != &Value::string(asset_url(&tag, &format!("nisi-{version}.tgz")))
    {
        return Err(Error::value(
            "Manifest URLs must match the Nisi GitHub release tag",
        ));
    }
    if !matches!(field(&manifest, "archive_bytes")?, Value::Integer(n) if matches!(n.parse::<u64>(), Ok(1..=MAX_ARCHIVE_BYTES)))
    {
        return Err(Error::value(format!(
            "Invalid archive size: expected 1 to {MAX_ARCHIVE_BYTES} bytes"
        )));
    }
    if !valid_hash(field(&manifest, "archive_sha256")?, 64)?
        || !valid_hash(field(&manifest, "source_commit")?, 40)?
    {
        return Err(Error::value("Invalid archive hash or source commit"));
    }
    for key in ["license", "node_requirement"] {
        if !matches!(field(&manifest, key)?, Value::String(s) if !s.is_empty()) {
            return Err(Error::value("Invalid package metadata"));
        }
    }
    for (name, expected) in files(&manifest)? {
        let _ = path_parts(name)?;
        if !valid_hash(expected, 64)? {
            return Err(Error::value(format!(
                "Invalid file hash: {}",
                fs_text(name, None)
            )));
        }
    }
    Ok(manifest)
}

// vendor-sync.py: def mode(path)
fn mode(path: &Path) -> Result<Metadata, Error> {
    path.symlink_metadata().map_err(|e| Error::io(e, path))
}

pub(crate) struct Directory {
    path: PathBuf,
    handle: File,
    mode: u32,
}

impl Directory {
    // vendor-sync.py: def package_state(directory, files)
    fn identity(&self) -> Result<(u64, u64), Error> {
        let info = self
            .handle
            .metadata()
            .map_err(|e| Error::io(e, &self.path))?;
        Ok((info.dev(), info.ino()))
    }

    // vendor-sync.py: def vendor_state(path)
    fn root(path: &Path, refusal: &str) -> Result<(Self, bool, bool), Error> {
        let path = pure_path(path);
        let info = mode(&path)?;
        if !info.is_dir() {
            return Err(Error::value(refusal));
        }
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK)
            .open(&path)
            .map_err(|e| Error::io(e, &path))?;
        let mut pin = false;
        let mut package = false;
        for name in entries(&handle, 3).map_err(|e| Error::io(e, &path))? {
            if name == MANIFEST {
                pin = true;
            } else if name == "package" {
                package = true;
            } else {
                return Err(Error::value(refusal));
            }
        }
        Ok((
            Self {
                path,
                handle,
                mode: info.mode(),
            },
            pin,
            package,
        ))
    }

    // vendor-sync.py: def package_state(directory, files)
    fn child(&self, name: &str) -> Result<Self, Error> {
        let path = pure_path(&self.path.join(name));
        let info = mode(&path)?;
        if !info.is_dir() {
            return Err(Error::value(format!(
                "Expected a package directory: {name}"
            )));
        }
        let handle =
            openat_read(&self.handle, OsStr::new(name), true).map_err(|e| Error::io(e, &path))?;
        Ok(Self {
            path,
            handle,
            mode: info.mode(),
        })
    }

    // vendor-sync.py: def regular_bytes(path, limit=None)
    fn regular_bytes(&self, name: &str, limit: Option<u64>) -> Result<(u32, Vec<u8>), Error> {
        let path = pure_path(&self.path.join(name));
        Self::read_regular(path, name, limit, |_| {
            openat_read(&self.handle, OsStr::new(name), false)
        })
    }

    // vendor-sync.py: def regular_bytes(path, limit=None)
    pub(crate) fn read_regular(
        path: PathBuf,
        name: &str,
        limit: Option<u64>,
        open: impl FnOnce(&Path) -> io::Result<File>,
    ) -> Result<(u32, Vec<u8>), Error> {
        let info = mode(&path)?;
        let invalid = || Error::value(format!("Expected a regular file: {name}"));
        if !info.is_file() {
            return Err(invalid());
        }
        let file = open(&path).map_err(|e| Error::io(e, &path))?;
        let opened = file.metadata().map_err(|e| Error::io(e, &path))?;
        if !opened.is_file() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        let mut source = file.take(limit.map_or(opened.len(), |n| n.saturating_add(1)));
        let mut buffer = [0; 8192];
        while source.limit() != 0 {
            let count = source.read(&mut buffer).map_err(|e| Error::io(e, &path))?;
            if count == 0 {
                break;
            }
            data.try_reserve(count).map_err(|_| Error {
                class: "MemoryError",
                message: String::new(),
            })?;
            data.extend_from_slice(&buffer[..count]);
        }
        Ok((info.mode(), data))
    }
}

struct Frame<'a> {
    identity: Option<(u64, u64)>,
    prefix: String,
    pending: std::vec::IntoIter<(&'a str, Vec<&'a str>)>,
}

// vendor-sync.py: def package_state(directory, files)
fn children<'a>(
    directory: &Directory,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<(&'a str, Vec<&'a str>)>, Error> {
    let mut allowed = BTreeMap::<&str, Vec<&str>>::new();
    for name in names {
        if let Some((head, tail)) = name.split_once('/') {
            allowed.entry(head).or_default().push(tail);
        } else {
            allowed.entry(name).or_default();
        }
    }
    let actual = entries(&directory.handle, allowed.len().saturating_add(1))
        .map_err(|e| Error::io(e, &directory.path))?;
    let mut result = Vec::new();
    for name in actual {
        let Some(entry) = name.to_str().and_then(|s| allowed.remove_entry(s)) else {
            let base = directory
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            return Err(Error::value(format!(
                "Package entries differ from manifest: {base}"
            )));
        };
        result.push(entry);
    }
    Ok(result)
}

// vendor-sync.py: def package_state(directory, files)
fn package_state(directory: &Directory, files: &[(PyStr, Value)]) -> Result<PackageState, Error> {
    let names = files.iter().filter_map(|(name, _)| name.as_str());
    let mut state = PackageState::new();
    let mut current: Option<Directory> = None;
    let mut stack = vec![Frame {
        identity: None,
        prefix: String::new(),
        pending: children(directory, names)?.into_iter(),
    }];
    while let Some(frame) = stack.last_mut() {
        let Some((name, tails)) = frame.pending.next() else {
            stack.pop();
            current = None;
            continue;
        };
        let key = format!("{}{name}", frame.prefix);
        if let (None, Some(identity)) = (&current, frame.identity) {
            for part in frame.prefix.split_terminator('/') {
                current = Some(current.as_ref().unwrap_or(directory).child(part)?);
            }
            let reopened = current
                .as_ref()
                .ok_or_else(|| Error::value("Missing package directory"))?;
            if reopened.identity()? != identity {
                return Err(Error::value(
                    "Package directory changed during verification",
                ));
            }
        }
        let parent = current.as_ref().unwrap_or(directory);
        if tails.is_empty() {
            let (mode, bytes) = parent.regular_bytes(name, None)?;
            state.insert(key, (mode, Some(digest(&bytes))));
        } else {
            let child = parent.child(name)?;
            let pending = children(&child, tails)?.into_iter();
            let prefix = format!("{key}/");
            state.insert(key, (child.mode, None));
            stack.push(Frame {
                identity: Some(child.identity()?),
                prefix,
                pending,
            });
            current = Some(child);
        }
    }
    Ok(state)
}

// vendor-sync.py: def check(dest)
pub fn check(dest: &Path) -> Result<Value, Error> {
    const REFUSAL: &str = "Expected a vendor directory containing only manifest.json and package/";
    let (root, pin, package) = Directory::root(dest, REFUSAL)?;
    if !pin || !package {
        return Err(Error::value(REFUSAL));
    }
    let manifest = parse_manifest(&root.regular_bytes(MANIFEST, None)?.1)?;
    let files = files(&manifest)?;
    if !files.iter().any(|(name, _)| name == "package.json") {
        return Err(Error::value("Manifest must include package.json"));
    }
    let package = root.child("package")?;
    let state = package_state(&package, files)?;
    let mismatch = || Error::value("Package entries differ from manifest: package");
    if state.values().filter(|(_, hash)| hash.is_some()).count() != files.len()
        || files.iter().any(|(name, _)| {
            !matches!(name.as_str().and_then(|s| state.get(s)), Some((_, Some(_))))
        })
    {
        return Err(mismatch());
    }
    for (name, expected) in files {
        let name = name.as_str().ok_or_else(mismatch)?;
        if state.get(name).and_then(|(_, hash)| hash.as_deref()) != expected.as_str() {
            let path = package.path.join(name);
            return Err(Error::value(format!(
                "File hash mismatch: {}",
                fs_text(&fsdecode(path.as_os_str()), None)
            )));
        }
    }
    let Some((cli_mode, Some(_))) = state.get(CLI) else {
        return Err(Error::value(format!("Manifest must include {CLI}")));
    };
    if cli_mode & 0o100 == 0 {
        return Err(Error::value(format!(
            "Expected an owner-executable CLI: {CLI}"
        )));
    }
    let metadata = unique_keys(&package.regular_bytes("package.json", None)?.1)?;
    if ["name", "version"]
        .iter()
        .any(|key| metadata.get(key) != manifest.get(key))
    {
        return Err(Error::value(
            "package.json name or version does not match the manifest",
        ));
    }
    if metadata.get("license") != manifest.get("license") {
        return Err(Error::value(
            "package.json license does not match the manifest",
        ));
    }
    if metadata.get("engines").and_then(|e| e.get("node")) != manifest.get("node_requirement") {
        return Err(Error::value(
            "package.json engines.node does not match the manifest",
        ));
    }
    Ok(manifest)
}

// vendor-sync.py: def vendor_state(path)
pub fn vendor_state(path: &Path) -> Result<VendorState, Error> {
    const REFUSAL: &str = "Expected a dedicated vendor destination";
    let (root, has_pin, has_package) = Directory::root(path, REFUSAL)?;
    if has_package && !has_pin {
        return Err(Error::value(REFUSAL));
    }
    let mut pin = None;
    let mut pin_mode = None;
    let mut package = None;
    if has_pin {
        let (mode, data) = root.regular_bytes(MANIFEST, None)?;
        let manifest = parse_manifest(&data)?;
        pin = Some(data);
        pin_mode = Some(mode);
        if has_package {
            let dir = root.child("package")?;
            package = Some((dir.mode, package_state(&dir, files(&manifest)?)?));
        }
    }
    let identity = mode(&root.path)?;
    Ok(VendorState {
        dev: identity.dev(),
        ino: identity.ino(),
        pin,
        package,
        dest_mode: root.mode,
        pin_mode,
    })
}
