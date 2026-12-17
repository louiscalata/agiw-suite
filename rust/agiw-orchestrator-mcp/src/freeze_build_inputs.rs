use crate::inference_stats::type_name;
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::python_str::{fsdecode, utf8_decode};
use agiw_posix_sys::{listdir::listdir, openat_read, O_DIRECTORY, O_NOFOLLOW};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

type Outcome<T> = Result<T, Refusal>;

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn refusal(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

// freeze_build_inputs.py: def open_input(name)
fn file_error(error: io::Error, path: Option<&Path>) -> Refusal {
    if error.raw_os_error().is_none() && path.is_some_and(|p| p.as_os_str().as_bytes().contains(&0))
    {
        return refusal("VALUEERROR", "open: embedded null character in path");
    }
    let error = os_error(&error, path.map(filename), None);
    refusal(error.code(), error.text())
}

// freeze_build_inputs.py: def open_input(name)
fn open(parent: &File, name: &OsStr, directory: bool) -> Outcome<File> {
    openat_read(parent, name, directory).map_err(|e| file_error(e, Some(Path::new(name))))
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn decoding_failure(raw: &[u8]) -> Refusal {
    use crate::json_bytes::Encoding::*;
    let (unit, big) = match crate::json_bytes::detect_encoding(raw) {
        Utf8 | Utf8Sig => {
            let bytes = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
            return refusal("UNICODEDECODEERROR", utf8_decode(bytes).expect_err("UTF-8"));
        }
        Utf16 => (2, raw[0] == 0xfe),
        Utf16Be => (2, true),
        Utf16Le => (2, false),
        Utf32 => (4, raw[0] == 0),
        Utf32Be => (4, true),
        Utf32Le => (4, false),
    };
    let encoding = format!("utf-{}-{}", unit * 8, if big { "be" } else { "le" });
    let invalid = (unit == 4)
        .then(|| {
            raw.as_chunks::<4>().0.iter().position(|&word| {
                let code = if big {
                    u32::from_be_bytes(word)
                } else {
                    u32::from_le_bytes(word)
                };
                code > 0x10ffff
            })
        })
        .flatten();
    let (start, end, reason) = if let Some(i) = invalid {
        (i * 4, i * 4 + 3, "code point not in range(0x110000)")
    } else {
        (
            raw.len() - raw.len() % unit,
            raw.len() - 1,
            "truncated data",
        )
    };
    let location = if start == end {
        format!("byte 0x{:02x} in position {start}", raw[start])
    } else {
        format!("bytes in position {start}-{end}")
    };
    refusal(
        "UNICODEDECODEERROR",
        format!("'{encoding}' codec can't decode {location}: {reason}"),
    )
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn manifest_files(mut file: &File) -> Outcome<HashSet<OsString>> {
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)
        .map_err(|e| file_error(e, None))?;
    file.rewind().map_err(|e| file_error(e, None))?;
    let text = crate::json_bytes::decode(&raw).ok_or_else(|| decoding_failure(&raw))?;
    let manifest = json::loads_with_message(&text).map_err(|message| {
        let code = if message.starts_with("Exceeds the limit") {
            "VALUEERROR"
        } else if message.starts_with("maximum recursion") {
            "RECURSIONERROR"
        } else {
            "JSONDECODEERROR"
        };
        refusal(code, message)
    })?;
    let files = match &manifest {
        Value::Object(_) => manifest
            .get("files")
            .ok_or_else(|| refusal("KEYERROR", "'files'"))?,
        Value::Array(_) => {
            return Err(refusal(
                "TYPEERROR",
                "list indices must be integers or slices, not str",
            ))
        }
        Value::String(_) => {
            return Err(refusal(
                "TYPEERROR",
                "string indices must be integers, not 'str'",
            ))
        }
        _ => {
            return Err(refusal(
                "TYPEERROR",
                format!("'{}' object is not subscriptable", type_name(&manifest)),
            ))
        }
    };
    let mut expected = HashSet::from([OsString::from("vendor/nisi/manifest.json")]);
    let mut add = |name: &str| {
        expected.insert(OsString::from(format!("vendor/nisi/package/{name}")));
    };
    match files {
        Value::Object(pairs) => {
            for (name, _) in pairs {
                add(name);
            }
        }
        Value::Array(items) => {
            for item in items {
                let Value::String(name) = item else {
                    return Err(refusal(
                        "TYPEERROR",
                        format!(
                            "can only concatenate str (not \"{}\") to str",
                            type_name(item)
                        ),
                    ));
                };
                add(name);
            }
        }
        Value::String(chars) => {
            for c in chars.chars() {
                add(&c.to_string());
            }
        }
        _ => {
            return Err(refusal(
                "TYPEERROR",
                format!("'{}' object is not iterable", type_name(files)),
            ))
        }
    }
    Ok(expected)
}

struct Input {
    name: OsString,
    file: File,
    before: Metadata,
}

#[derive(Default)]
pub struct Retained {
    directories: HashMap<OsString, File>,
    files: Vec<Input>,
    indices: HashMap<OsString, usize>,
}

impl Retained {
    // freeze_build_inputs.py: def open_input(name)
    fn open_input(&mut self, root: &File, name: &OsStr) -> Outcome<()> {
        let path = Path::new(name);
        if path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::RootDir))
        {
            return Err(refusal("VALUEERROR", "Unsafe build input path"));
        }
        let last = path
            .file_name()
            .ok_or_else(|| refusal("VALUEERROR", "Unsafe build input path"))?;
        let mut parent = root;
        let mut prefix = PathBuf::new();
        for part in path.parent().expect("relative file").components() {
            if let Component::Normal(part) = part {
                prefix.push(part);
                if !self.directories.contains_key(prefix.as_os_str()) {
                    let dir = open(parent, part, true)?;
                    self.directories.insert(prefix.as_os_str().to_owned(), dir);
                }
                parent = &self.directories[prefix.as_os_str()];
            }
        }
        let file = open(parent, last, false)?;
        let before = file.metadata().map_err(|e| file_error(e, None))?;
        if before.is_dir() {
            let mut children = listdir(&file).map_err(|e| file_error(e, None))?;
            children.sort();
            self.directories.insert(name.to_owned(), file);
            for child in children {
                let mut full = name.to_owned();
                full.push("/");
                full.push(child);
                self.open_input(root, &full)?;
            }
        } else if before.is_file() {
            let input = Input {
                name: name.to_owned(),
                file,
                before,
            };
            if let Some(&i) = self.indices.get(name) {
                self.files[i] = input;
            } else {
                self.indices.insert(name.to_owned(), self.files.len());
                self.files.push(input);
            }
        } else {
            return Err(refusal(
                "VALUEERROR",
                format!("Nonregular build input: {}", fsdecode(name)),
            ));
        }
        Ok(())
    }

    // freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
    fn verify_payload(&self) -> Outcome<()> {
        let index = self
            .indices
            .get(OsStr::new("vendor/nisi/manifest.json"))
            .ok_or_else(|| refusal("KEYERROR", "'vendor/nisi/manifest.json'"))?;
        let expected = manifest_files(&self.files[*index].file)?;
        let parents: HashSet<_> = expected
            .iter()
            .flat_map(|name| Path::new(name).ancestors().skip(1))
            .map(Path::as_os_str)
            .filter(|p| p.as_bytes().starts_with(b"vendor/nisi"))
            .collect();
        let files: HashSet<_> = self
            .indices
            .keys()
            .filter(|name| name.as_bytes().starts_with(b"vendor/nisi/"))
            .cloned()
            .collect();
        let dirs: HashSet<_> = self
            .directories
            .keys()
            .filter(|name| name.as_bytes().starts_with(b"vendor/nisi"))
            .map(OsString::as_os_str)
            .collect();
        if files != expected || dirs != parents {
            return Err(refusal("VALUEERROR", "Nisi payload file set mismatch"));
        }
        Ok(())
    }

    // freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
    pub fn retain(root: &File, names: &[impl AsRef<OsStr>]) -> Outcome<Self> {
        let mut retained = Self::default();
        for name in names {
            retained.open_input(root, name.as_ref())?;
        }
        if names.iter().any(|name| name.as_ref() == "vendor/nisi") {
            retained.verify_payload()?;
        }
        Ok(retained)
    }

    // freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
    pub fn copy_to(self, destination: &Path) -> Outcome<()> {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(destination)
            .map_err(|e| file_error(e, Some(destination)))?;
        let mut buffer = vec![0; 1024 * 1024];
        for Input {
            name,
            mut file,
            before,
        } in self.files
        {
            let target = destination.join(&name);
            let parent = target.parent().expect("target parent");
            if !parent.is_dir() {
                fs::create_dir_all(parent.parent().expect("ancestor"))
                    .map_err(|e| file_error(e, Some(parent)))?;
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| file_error(e, Some(parent)))?;
            }
            let mut output = File::create_new(&target).map_err(|e| file_error(e, Some(&target)))?;
            loop {
                let n = file.read(&mut buffer).map_err(|e| file_error(e, None))?;
                if n == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..n])
                    .map_err(|e| file_error(e, None))?;
            }
            drop(output);
            let after = file.metadata().map_err(|e| file_error(e, None))?;
            let version = |m: &Metadata| {
                (
                    m.size(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            };
            if version(&before) != version(&after) {
                return Err(refusal(
                    "VALUEERROR",
                    format!("Build input changed while freezing: {}", fsdecode(&name)),
                ));
            }
            let mode = if before.mode() & 0o100 != 0 {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                .map_err(|e| file_error(e, Some(&target)))?;
        }
        Ok(())
    }
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
pub fn freeze_inputs(
    source_fd: &File,
    destination: &Path,
    inputs: &[impl AsRef<OsStr>],
) -> Outcome<()> {
    Retained::retain(source_fd, inputs)?.copy_to(destination)
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
pub fn main(argv: &[String]) -> Outcome<()> {
    if argv.is_empty() {
        return Err(refusal("INDEXERROR", "list index out of range"));
    }
    let root = Path::new(&argv[0]);
    let source = File::options()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(root)
        .map_err(|e| file_error(e, Some(root)))?;
    let destination = argv
        .get(1)
        .ok_or_else(|| refusal("INDEXERROR", "list index out of range"))?;
    freeze_inputs(&source, Path::new(destination), &argv[2..])
}
