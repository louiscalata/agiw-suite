use std::path::{Path, PathBuf};

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub fn resolve(program: &Path) -> PathBuf {
    if program.components().count() > 1 {
        return std::path::absolute(program).expect("absolute interpreter path");
    }
    let path = std::env::var_os("PATH")
        .or_else(agiw_posix_sys::default_search_path)
        .filter(|path| !path.is_empty())
        .expect("nonempty interpreter search path");
    let executable = std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|file| file.is_file() && agiw_posix_sys::access_executable(file))
        .expect("interpreter on PATH");
    std::path::absolute(executable).expect("absolute interpreter path")
}

// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
pub fn python() -> PathBuf {
    resolve(Path::new("python3"))
}
