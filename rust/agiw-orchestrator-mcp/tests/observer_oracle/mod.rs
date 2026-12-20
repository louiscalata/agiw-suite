mod runner;
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::fs;
use std::path::PathBuf;
struct Home(PathBuf);

impl Drop for Home {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove oracle home");
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn compare(oracle: &str, cases: &[(Value, Value)]) {
    let home = Home(mkdtemp("agiw-oracle-").expect("mkdtemp"));
    let output = runner::run(oracle, &home.0, cases.iter().map(|(case, _)| case));
    let mut lines = output.split_inclusive('\n');
    for (index, (case, answer)) in cases.iter().enumerate() {
        let expected = json::dumps(answer, json::DUMPS_COMPACT);
        assert_eq!(
            lines.next().unwrap(),
            format!("{expected}\n"),
            "case {index}: {case:?}"
        );
    }
    assert!(lines.next().is_none(), "extra oracle output");
}
