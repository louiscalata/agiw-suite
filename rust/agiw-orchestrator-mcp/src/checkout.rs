use crate::json::Value;
use crate::python_str::universal_newlines;
use crate::suite_lanes_frontier::project_field;
use std::path::{Path, PathBuf};

const MARKER: &str = "pyproject.toml";
const MODULE: &str = "bundle_nisi.py";

// bundle_nisi.py: def main() -> int
pub fn checkout_root(executable: std::io::Result<PathBuf>) -> PathBuf {
    let executable = executable
        .expect("cannot locate the running executable")
        .canonicalize()
        .expect("cannot resolve the running executable");
    let start = executable.parent().expect("executable has no directory");
    walk(start).to_path_buf()
}

// bundle_nisi.py: def main() -> int, Path(__file__).resolve().parent
fn walk(start: &Path) -> &Path {
    require_root(start).unwrap_or_else(|error| panic!("{error}"))
}

// bundle_nisi.py: def main()
pub(crate) fn require_root(start: &Path) -> std::io::Result<&Path> {
    find_checkout(start).ok_or_else(|| {
        std::io::Error::other(format!(
            "AGIW checkout not found: no matching {MARKER} and {MODULE} in {} or its ancestors",
            start.display()
        ))
    })
}

// export-build-inputs.py: def main()
pub fn find_checkout(start: &Path) -> Option<&Path> {
    start.ancestors().find(|dir| {
        let manifest = dir.join(MARKER);
        dir.join(MODULE).is_file()
            && manifest.is_file()
            && std::fs::read_to_string(manifest).is_ok_and(|text| agiw_project(&text))
    })
}

// export-build-inputs.py: def main()
fn agiw_project(text: &str) -> bool {
    let name = project_field(&universal_newlines(text), "name");
    matches!(&name, Ok(Value::String(name)) if name == "agiw")
}

// agiw/orchestrator_mcp.py: def _machines(self)
pub(crate) fn mcp_checkout() -> Result<Option<PathBuf>, &'static str> {
    let io_code =
        |error: std::io::Error| crate::fleet::io_error_code(error.kind()).unwrap_or("OSERROR");
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(io_code)?;
    let start = executable.parent().ok_or("OSERROR")?;
    if let Some(root) = find_checkout(start) {
        return Ok(Some(root.to_path_buf()));
    }
    for dir in start.ancestors() {
        let module = dir.join(MODULE);
        let manifest = dir.join(MARKER);
        match module.symlink_metadata() {
            Ok(_) => {
                module.metadata().map_err(io_code)?;
                manifest.metadata().map_err(io_code)?;
                return Err("VALUEERROR");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_code(error)),
        }
        if manifest.is_file() && agiw_project(&std::fs::read_to_string(manifest).map_err(io_code)?)
        {
            return Err("FILENOTFOUNDERROR");
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "../tests/checkout/mod.rs"]
pub(crate) mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    // bundle_nisi.py: def main() -> int
    fn nearest_checkout_wins() {
        let outer = crate::urandom::mkdtemp("agiw-checkout-").expect("mkdtemp");
        let inner = outer.join("nested");
        let start = inner.join("target/release");
        fs::create_dir_all(start.join(MARKER)).unwrap();
        fs::write(outer.join(MARKER), "[project]\nname = 'agiw'\n").unwrap();
        fs::write(outer.join(MODULE), []).unwrap();
        assert_eq!(walk(&start), outer);
        fs::write(inner.join(MARKER), "[project]\r\nname=\"agiw\" # suite\r\n").unwrap();
        assert_eq!(walk(&start), outer);
        fs::write(inner.join(MODULE), []).unwrap();
        assert_eq!(walk(&start), inner);
        assert_eq!(walk(&inner), inner);
        fs::remove_dir_all(outer).unwrap();
    }

    #[test]
    #[should_panic(expected = "AGIW checkout not found")]
    // bundle_nisi.py: def main() -> int
    fn absent_checkout_panics() {
        walk(Path::new("/"));
    }
}
