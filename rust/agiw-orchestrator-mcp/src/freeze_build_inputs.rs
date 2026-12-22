use crate::inference_stats::type_name;
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::python_str::fsdecode;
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
fn manifest_files(mut file: &File) -> Outcome<HashSet<json::PyStr>> {
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)
        .map_err(|e| file_error(e, None))?;
    file.rewind().map_err(|e| file_error(e, None))?;
    let manifest = crate::json_bytes::decode_with_message(&raw, json::LOADS)
        .map_err(|(code, message)| refusal(code, message))?;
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
    let mut expected = HashSet::from([json::PyStr::from("vendor/nisi/manifest.json")]);
    let mut add = |name: &json::PyStr| {
        expected.insert(json::PyStr::from("vendor/nisi/package/") + name);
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
            for c in json::text::characters(chars) {
                add(&c);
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
    replaced: Vec<File>,
}

impl Retained {
    // freeze_build_inputs.py: def open_input(name)
    fn open_input(&mut self, root: &File, name: &OsStr) -> Outcome<()> {
        let path = Path::new(name);
        let mut parts = Vec::new();
        for part in path.components() {
            match part {
                Component::ParentDir | Component::RootDir => {
                    return Err(refusal("VALUEERROR", "Unsafe build input path"));
                }
                Component::Normal(part) => parts.push(part),
                _ => {}
            }
        }
        let last = parts
            .pop()
            .ok_or_else(|| refusal("VALUEERROR", "Unsafe build input path"))?;
        let mut parent = root;
        let mut prefix = PathBuf::new();
        for part in parts {
            prefix.push(part);
            if !self.directories.contains_key(prefix.as_os_str()) {
                let dir = open(parent, part, true)?;
                self.directories.insert(prefix.as_os_str().to_owned(), dir);
            }
            parent = &self.directories[prefix.as_os_str()];
        }
        let file = open(parent, last, false)?;
        let before = file.metadata().map_err(|e| file_error(e, None))?;
        if before.is_dir() {
            let mut children = listdir(&file).map_err(|e| file_error(e, None))?;
            children.sort();
            if let Some(previous) = self.directories.insert(name.to_owned(), file) {
                self.replaced.push(previous);
            }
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
                self.replaced
                    .push(std::mem::replace(&mut self.files[i], input).file);
            } else {
                self.indices.insert(name.to_owned(), self.files.len());
                self.files.push(input);
            }
        } else {
            return Err(refusal(
                "VALUEERROR",
                format!(
                    "Nonregular build input: {}",
                    crate::python_str::fs_text(&fsdecode(name), None)
                ),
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
        let mut parents = HashSet::new();
        for name in &expected {
            let mut parts = name.split('/').collect::<Vec<_>>();
            while parts.len() > 2 {
                parts.pop();
                parents.insert(json::PyStr::join(&parts, "/"));
            }
        }
        let files: HashSet<_> = self
            .indices
            .keys()
            .filter(|name| name.as_bytes().starts_with(b"vendor/nisi/"))
            .map(|name| fsdecode(name))
            .collect();
        let dirs: HashSet<_> = self
            .directories
            .keys()
            .filter(|name| name.as_bytes().starts_with(b"vendor/nisi"))
            .map(|name| fsdecode(name))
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
        self.copy_with(destination, agiw_posix_sys::peer_feed::finish_write)
    }

    // freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
    fn copy_with(self, destination: &Path, close: impl Fn(File) -> io::Result<()>) -> Outcome<()> {
        let destination = crate::bundle_nisi::pure_path(destination);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&destination)
            .map_err(|e| file_error(e, Some(&destination)))?;
        let mut buffer = vec![0; 1024 * 1024];
        for Input { name, file, before } in &self.files {
            let mut file = file;
            let mut target = destination.to_path_buf();
            for part in Path::new(name).components() {
                if let Component::Normal(part) = part {
                    target.push(part);
                }
            }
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
            close(output).map_err(|e| file_error(e, None))?;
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
            if version(before) != version(&after) {
                return Err(refusal(
                    "VALUEERROR",
                    format!(
                        "Build input changed while freezing: {}",
                        crate::python_str::fs_text(&fsdecode(name), None)
                    ),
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
pub fn main(argv: &[impl AsRef<OsStr>]) -> Outcome<()> {
    if argv.is_empty() {
        return Err(refusal("INDEXERROR", "list index out of range"));
    }
    let root = Path::new(argv[0].as_ref());
    let source = File::options()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(root)
        .map_err(|e| file_error(e, Some(root)))?;
    let destination = argv
        .get(1)
        .ok_or_else(|| refusal("INDEXERROR", "list index out of range"))?;
    freeze_inputs(&source, Path::new(destination.as_ref()), &argv[2..])
}

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn output_close_precedes_chmod() {
    let home = crate::urandom::mkdtemp("freeze-close-").unwrap();
    fs::write(home.join("run"), "x").unwrap();
    fs::set_permissions(home.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
    let oracle = std::process::Command::new("python3")
        .args([
            "-IB",
            "-c",
            include_str!("../tests/freeze_close.pyfragment"),
        ])
        .arg(crate::checkout::fixture::root())
        .current_dir(&home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .output()
        .unwrap();
    assert!(oracle.status.success(), "{oracle:?}");
    let inputs = Retained::retain(&File::open(&home).unwrap(), &["run"]).unwrap();
    let result = inputs.copy_with(&home.join("dest"), |file| {
        drop(file);
        Err(io::Error::from_raw_os_error(5))
    });
    let path = home.join("dest/run");
    let mode = path.metadata().unwrap().mode() & 0o777;
    let data = fs::read_to_string(path).unwrap();
    fs::remove_dir_all(home).unwrap();
    let error = result.unwrap_err();
    assert_eq!(
        format!("{} {} {mode} {data}\n", error.code, error.message),
        String::from_utf8(oracle.stdout).unwrap()
    );
}
