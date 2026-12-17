use std::path::{Path, PathBuf};

const MARKER: &str = "pyproject.toml";

// Rust std, env.rs: pub fn current_exe() -> io::Result<PathBuf>
pub fn checkout_root(executable: std::io::Result<PathBuf>) -> PathBuf {
    let executable = executable
        .expect("cannot locate the running executable")
        .canonicalize()
        .expect("cannot resolve the running executable");
    let start = executable.parent().expect("executable has no directory");
    walk(start).to_path_buf()
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn walk(start: &Path) -> &Path {
    start
        .ancestors()
        .find(|dir| dir.join(MARKER).is_file())
        .unwrap_or_else(|| {
            panic!(
                "AGIW checkout not found: no {MARKER} in {} or its ancestors",
                start.display()
            )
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
    // suite_lanes_frontier.py: def collect_tool_lanes(now, config)
    fn nearest_checkout_wins() {
        let outer = crate::urandom::mkdtemp("agiw-checkout-");
        let inner = outer.join("nested");
        let start = inner.join("target/release");
        fs::create_dir_all(start.join(MARKER)).unwrap();
        fs::write(outer.join("pyproject.toml"), []).unwrap();
        assert_eq!(walk(&start), outer);
        fs::write(inner.join(MARKER), []).unwrap();
        assert_eq!(walk(&start), inner);
        assert_eq!(walk(&inner), inner);
        fs::remove_dir_all(outer).unwrap();
    }
}
