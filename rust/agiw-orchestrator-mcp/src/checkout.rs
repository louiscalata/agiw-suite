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
            && std::fs::read_to_string(manifest).is_ok_and(|text| {
                let name = project_field(&universal_newlines(&text), "name");
                matches!(&name, Ok(Value::String(name)) if name == "agiw")
            })
    })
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
