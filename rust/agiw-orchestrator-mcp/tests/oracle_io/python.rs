use agiw_orchestrator_mcp::free_pool_lane::which;
use std::path::{Path, PathBuf};

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub fn resolve(program: &Path) -> PathBuf {
    if program.components().count() > 1 {
        return std::path::absolute(program).expect("absolute interpreter path");
    }
    let path = std::env::var("PATH").expect("PATH");
    let executable = which(program.to_str().expect("interpreter name"), Some(&path))
        .expect("interpreter on PATH");
    std::path::absolute(executable).expect("absolute interpreter path")
}

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub fn python() -> PathBuf {
    resolve(Path::new("python3"))
}
