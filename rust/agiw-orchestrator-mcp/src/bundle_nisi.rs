use crate::argparse::{self, ArgumentParser, Kind, Parsed};
use crate::json::{self, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::{json_bytes, sha256, urandom};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub const MANIFEST_SHA256: &str =
    "c8ba60a712c86a08003226d3bb8da07f3ae46fb4838fa58573b7826c55eb470b";

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    // bundle_nisi.py: def verify(source=SOURCE)
    fn value(message: impl Into<String>) -> Self {
        Self {
            code: "VALUEERROR",
            message: message.into(),
        }
    }

    // bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
    fn io(error: std::io::Error, path: &Path) -> Self {
        let error = os_error(&error, Some(filename(path)), None);
        Self {
            code: error.code(),
            message: error.text(),
        }
    }
}

// bundle_nisi.py: def verify(source=SOURCE)
pub fn source(root: &Path) -> PathBuf {
    root.join("vendor/nisi")
}

// CPython 3.13, Lib/pathlib/_local.py: def _parse_path(cls, path)
pub(crate) fn pure_path(path: &Path) -> PathBuf {
    let raw = path.as_os_str().as_bytes();
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::RootDir if raw.starts_with(b"//") && !raw.starts_with(b"///") => {
                result.push("//");
            }
            _ => result.push(part),
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

// bundle_nisi.py: def verify(source=SOURCE)
fn absolute(path: &Path) -> Result<PathBuf, Error> {
    std::path::absolute(pure_path(path)).map_err(|error| {
        let error = os_error(&error, None, None);
        Error {
            code: error.code(),
            message: error.text(),
        }
    })
}

// bundle_nisi.py: def _no_symlink_components(path)
pub fn no_symlink_components(path: &Path) -> Result<(), Error> {
    let path: PathBuf = path.components().collect();
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(Error::value("Traversal path refused"));
    }
    if path.ancestors().any(Path::is_symlink) {
        return Err(Error::value("Symlink path refused"));
    }
    Ok(())
}

// bundle_nisi.py: def verify(source=SOURCE)
pub(crate) fn read(path: &Path) -> Result<Vec<u8>, Error> {
    fs::read(path).map_err(|error| Error::io(error, path))
}

// bundle_nisi.py: def verify(source=SOURCE)
fn files(manifest: &Value) -> &[(crate::json::PyStr, Value)] {
    let Some(Value::Object(entries)) = manifest.get("files") else {
        panic!("pinned manifest has no file list")
    };
    entries
}

// bundle_nisi.py: def verify(source=SOURCE)
fn walk(source: &Path, expected: &BTreeSet<PathBuf>) -> Result<BTreeSet<PathBuf>, Error> {
    let dirs: BTreeSet<_> = expected
        .iter()
        .flat_map(|file| file.ancestors().skip(1))
        .collect();
    let mut actual = BTreeSet::new();
    let mut pending = vec![source.to_path_buf()];
    while let Some(base) = pending.pop() {
        let Ok(entries) = base.read_dir() else {
            continue;
        };
        let mut filenames = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else { break };
            let path = entry.path();
            let relative = path.strip_prefix(source).expect("payload path");
            if path.is_dir() {
                if path.is_symlink() || !dirs.contains(relative) {
                    return Err(Error::value("Unexpected or symlink directory"));
                }
                pending.push(path);
            } else {
                filenames.push(path);
            }
        }
        for path in filenames {
            let metadata = path
                .symlink_metadata()
                .map_err(|error| Error::io(error, &path))?;
            if !metadata.is_file() {
                return Err(Error::value("Nonregular payload file"));
            }
            actual.insert(
                path.strip_prefix(source)
                    .expect("payload path")
                    .to_path_buf(),
            );
        }
    }
    Ok(actual)
}

// bundle_nisi.py: def verify(source=SOURCE)
pub fn verify(source: &Path) -> Result<Value, Error> {
    let source = absolute(source)?;
    no_symlink_components(&source)?;
    if !source.is_dir() {
        return Err(Error::value("Nisi source directory missing"));
    }
    let path = source.join("manifest.json");
    if path.is_symlink() || !path.is_file() {
        return Err(Error::value("Nisi provenance missing or unsafe"));
    }
    let bytes = read(&path)?;
    if sha256::hexdigest(&bytes) != MANIFEST_SHA256 {
        return Err(Error::value("Nisi provenance hash mismatch"));
    }
    let json::Parsed::Value(manifest) = json_bytes::loads(&bytes, json::LOADS) else {
        panic!("pinned manifest is not JSON")
    };
    let mut expected = BTreeSet::from([PathBuf::from("manifest.json")]);
    expected.extend(
        files(&manifest)
            .iter()
            .map(|(name, _)| Path::new("package").join(name.as_str().expect("pinned name"))),
    );
    if walk(&source, &expected)? != expected {
        return Err(Error::value("Nisi payload file set mismatch"));
    }
    for (name, digest) in files(&manifest) {
        let name = name.as_str().expect("pinned name");
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| component == Component::ParentDir)
        {
            return Err(Error::value("Unsafe manifest path"));
        }
        let hash = sha256::hexdigest(&read(&source.join("package").join(relative))?);
        if &Value::string(hash) != digest {
            return Err(Error::value(format!("Nisi payload hash mismatch: {name}")));
        }
    }
    Ok(manifest)
}

pub use verify as verify_payload;

// bundle_nisi.py: def resource_inputs()
pub fn resource_inputs(root: &Path) -> Result<Vec<PathBuf>, Error> {
    let source = source(root);
    let manifest = verify(&source)?;
    let mut entries: Vec<_> = files(&manifest)
        .iter()
        .map(|(name, _)| name.as_str().expect("pinned name"))
        .collect();
    entries.sort_unstable();
    let mut paths: Vec<_> = entries
        .into_iter()
        .map(|name| source.join("package").join(name))
        .collect();
    paths.push(source.join("manifest.json"));
    Ok(paths)
}

struct Stage(PathBuf);

impl Drop for Stage {
    // bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove temporary bundle");
    }
}

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn stage(parent: &Path) -> Result<Stage, Error> {
    loop {
        let suffix = urandom::token_hex(8).map_err(|error| {
            let (code, message) = crate::mem_guard_common::io_error_parts(&error, None);
            Error { code, message }
        })?;
        let path = parent.join(format!(".nisi-stage-{suffix}"));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(Stage(path)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::io(error, &path)),
        }
    }
}

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
pub fn copy_bundle(destination: &Path, source: &Path) -> Result<Value, Error> {
    let manifest = verify(source)?;
    let destination = absolute(destination)?;
    no_symlink_components(&destination)?;
    if destination.symlink_metadata().is_ok() {
        return Err(Error::value("Destination must not exist"));
    }
    let Some(parent) = destination.parent().filter(|path| path.is_dir()) else {
        return Err(Error::value("Destination parent must exist"));
    };
    let temporary = stage(parent)?;
    let names = files(&manifest)
        .iter()
        .map(|(name, _)| Path::new("package").join(name.as_str().expect("pinned name")))
        .chain([PathBuf::from("manifest.json")]);
    for name in names {
        let target = temporary.0.join(&name);
        let parent = target.parent().expect("stage parent");
        fs::create_dir_all(parent).map_err(|error| Error::io(error, parent))?;
        fs::write(&target, read(&source.join(name))?).map_err(|error| Error::io(error, &target))?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
            .map_err(|error| Error::io(error, &target))?;
    }
    verify(&temporary.0)?;
    fs::create_dir(&destination).map_err(|error| Error::io(error, &destination))?;
    let install = || -> Result<(), Error> {
        for name in ["package", "manifest.json"] {
            let path = temporary.0.join(name);
            fs::rename(&path, destination.join(name)).map_err(|error| Error::io(error, &path))?;
        }
        verify(&destination)?;
        Ok(())
    };
    if let Err(error) = install() {
        fs::remove_dir_all(&destination).expect("remove failed bundle");
        return Err(error);
    }
    let mut result = report(&manifest);
    result.set(
        "destination",
        Value::string(destination.to_str().expect("UTF-8 destination")),
    );
    Ok(result)
}

// bundle_nisi.py: def main()
fn report(manifest: &Value) -> Value {
    Value::object(vec![
        ("status", Value::string("PASS")),
        (
            "version",
            manifest.get("version").expect("pinned version").clone(),
        ),
        ("files", Value::integer(files(manifest).len() as i128)),
    ])
}

// bundle_nisi.py: def main()
pub fn main(argv: &[impl AsRef<OsStr>], columns: Option<&str>, root: &Path) -> Parsed {
    let mut parser = ArgumentParser::new(
        "bundle_nisi.py",
        Some("Verify and copy the exact public Nisi 0.3.3 release, entirely offline."),
    );
    parser.add_argument(&["--verify"], Kind::StoreTrue);
    parser.add_argument(&["--destination"], Kind::Store);
    parser.add_argument(&["--list-inputs"], Kind::StoreTrue);
    let args: Vec<_> = argv
        .iter()
        .map(|arg| crate::python_str::fsdecode(arg.as_ref()))
        .collect();
    let args = match parser.parse_py_args(&args, columns) {
        Parsed::Namespace(args) => args,
        exit => return exit,
    };
    let result = if args["list_inputs"].as_bool() {
        resource_inputs(root).map(|paths| {
            paths
                .into_iter()
                .map(|path| format!("{}\n", path.strip_prefix(root).expect("resource").display()))
                .collect::<String>()
        })
    } else {
        let source = source(root);
        let report = if let Some(destination) = args["destination"].as_pystr() {
            crate::python_str::fsencode_with_message(destination)
                .map_err(|(code, message)| Error { code, message })
                .and_then(|path| copy_bundle(Path::new(&path), &source))
        } else if args["verify"].as_bool() {
            verify(&source).map(|manifest| report(&manifest))
        } else {
            let usage = parser.format_usage(argparse::terminal_columns(columns));
            return Parsed::Exit {
                code: 2,
                stdout: String::new(),
                stderr: format!(
                    "{usage}{}: error: Specify --verify or --destination\n",
                    parser.prog
                ),
            };
        };
        report.map(|value| json::dumps(&value, json::DUMPS_DEFAULT_SORTED) + "\n")
    };
    let (code, stdout) = match result {
        Ok(text) => (0, text),
        Err(error) => {
            let value = Value::object(vec![
                ("status", Value::string("FAIL")),
                ("error", Value::string(error.message)),
            ]);
            (1, json::dumps(&value, json::DUMPS_DEFAULT_SORTED) + "\n")
        }
    };
    Parsed::Exit {
        code,
        stdout,
        stderr: String::new(),
    }
}
