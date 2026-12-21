use crate::build_glue::at;
use crate::bundle_nisi::pure_path;
use crate::export_build_inputs::sha256;
use crate::json::Value;
use crate::peer_feed::errno_name;
use crate::python_str::fsdecode;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

// CPython 3.13, Lib/pathlib/_abc.py: def is_file(self, *, follow_symlinks=True)
fn is_file(path: &Path) -> Result<bool, String> {
    match path.metadata() {
        Ok(info) => Ok(info.is_file()),
        Err(error)
            if matches!(
                error.raw_os_error().map(errno_name),
                Some("ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP")
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(at(path)(error)),
    }
}

// package-release.sh: PY, (frozen / 'rust').rglob('*')
fn rust_inputs(frozen: &Path) -> Result<Vec<OsString>, String> {
    let mut names = Vec::new();
    let mut pending = vec![vec![PathBuf::from("rust")]];
    while let Some(directories) = pending.pop() {
        for directory in directories {
            let path = pure_path(&frozen.join(&directory));
            let Ok(entries) =
                fs::read_dir(path).and_then(|entries| entries.collect::<io::Result<Vec<_>>>())
            else {
                continue;
            };
            let mut children = Vec::new();
            for entry in entries {
                let name = directory.join(entry.file_name());
                if is_file(&entry.path())? {
                    names.push(name.into_os_string());
                } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    children.push(name);
                }
            }
            if !children.is_empty() {
                pending.push(children);
            }
        }
    }
    Ok(names)
}

// package-release.sh: PY, hashlib.sha256((frozen / name).read_bytes()).hexdigest()
fn hashes<'a>(root: &Path, names: impl Iterator<Item = &'a OsString>) -> Result<Value, String> {
    let mut hashes = Value::Object(Vec::new());
    for name in names {
        let path = pure_path(&root.join(name));
        let digest = sha256(&path).map_err(at(&path))?;
        hashes.set(fsdecode(name), Value::string(digest));
    }
    Ok(hashes)
}

// package-release.sh: PY, inputs.extend(str(path.relative_to(frozen)) for path in (frozen / 'rust').rglob('*') if path.is_file())
pub(crate) fn input_hashes(
    frozen: &Path,
    inputs: &[OsString],
    rust: bool,
) -> Result<Value, String> {
    let extra = if rust {
        rust_inputs(frozen)?
    } else {
        Vec::new()
    };
    hashes(frozen, inputs.iter().chain(&extra))
}

// package-release.sh: PY, (Path(app) / 'Contents/Resources/bin').iterdir()
pub(crate) fn binary_hashes(app: &Path) -> Result<Value, String> {
    let bin = Path::new("Contents/Resources/bin");
    let path = pure_path(&app.join(bin));
    let names = fs::read_dir(&path)
        .map_err(at(&path))?
        .map(|entry| entry.map(|file| bin.join(file.file_name()).into_os_string()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(at(&path))?;
    hashes(app, names.iter())
}
