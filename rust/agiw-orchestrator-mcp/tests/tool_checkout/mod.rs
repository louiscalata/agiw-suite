#[path = "../checkout/mod.rs"]
mod checkout;
#[path = "../fixture_dir/mod.rs"]
mod fixture_dir;

use fixture_dir::FixtureDir;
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
        fs::copy(root.join(file), checkout.0.join(file)).expect("copy checkout input");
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
