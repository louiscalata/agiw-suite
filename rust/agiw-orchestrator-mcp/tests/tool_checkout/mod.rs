#[path = "../checkout/mod.rs"]
mod checkout;
#[path = "../fixture_dir/mod.rs"]
mod fixture_dir;

pub use fixture_dir::FixtureDir;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Program {
    pub path: PathBuf,
    _checkout: Option<FixtureDir>,
}

// bundle_nisi.py: def main() -> int:
pub fn program(binary: &str, inputs: &[&str]) -> Program {
    let root = checkout::root().canonicalize().expect("resolve checkout");
    let source = Path::new(binary).canonicalize().expect("resolve program");
    if source.starts_with(&root) {
        return Program {
            path: source,
            _checkout: None,
        };
    }

    let checkout = FixtureDir::new("agiw-tool-checkout-");
    for file in ["pyproject.toml", "bundle_nisi.py"].iter().chain(inputs) {
        let target = checkout.0.join(file);
        fs::create_dir_all(target.parent().expect("input directory"))
            .expect("create input directory");
        fs::copy(root.join(file), target).expect("copy checkout input");
    }
    let path = checkout
        .0
        .join(Path::new(binary).file_name().expect("program name"));
    fs::copy(source, &path).expect("copy program into temporary checkout");
    Program {
        path,
        _checkout: Some(checkout),
    }
}
