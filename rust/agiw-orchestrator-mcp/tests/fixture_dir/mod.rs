use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::path::PathBuf;

pub struct FixtureDir(pub PathBuf);

impl FixtureDir {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    pub fn new(prefix: &str) -> Self {
        Self(mkdtemp(prefix).expect("mkdtemp"))
    }
}

impl Drop for FixtureDir {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove private fixture directory");
    }
}
