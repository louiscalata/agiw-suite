mod fixture_dir;
mod leaf_oracle;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn check_environment(command: &mut Command) {
    command.args(["--exact", std::thread::current().name().expect("test name")]);
    let result = leaf_oracle::run(command, "");
    assert!(result.contains("test result: ok. 1 passed;"), "{result}");
}

#[test]
// CPython 3.13, Lib/subprocess.py: def _execute_child(self, args, ...)
fn leaf_oracle_preserves_absent_home() {
    if std::env::var_os("HOME").is_some() {
        check_environment(
            Command::new(std::env::current_exe().expect("test binary")).env_remove("HOME"),
        );
    } else {
        leaf_oracle::compare(
            include_str!("oracle_environment.pyfragment"),
            "HOME\n",
            vec!["False".into()],
        );
    }
}

#[test]
// CPython 3.13, Lib/shutil.py: def which(cmd, mode=os.F_OK | os.X_OK, path=None)
fn non_utf8_path_matches_python() {
    const EXPECTED: &str = "AGIW_EXPECTED_INTERPRETER";
    if let Some(expected) = std::env::var_os(EXPECTED) {
        assert_eq!(leaf_oracle::python().as_os_str(), expected);
        leaf_oracle::compare(
            include_str!("oracle_environment.pyfragment"),
            "PATH\n",
            vec!["True".into()],
        );
        return;
    }
    let dir = fixture_dir::FixtureDir::new("agiw-oracle-path-");
    let invalid = dir.0.join(OsStr::from_bytes(b"\xff"));
    let lossy = dir.0.join("\u{fffd}");
    std::fs::create_dir(&lossy).expect("replacement character directory");
    let interpreter = leaf_oracle::python();
    std::os::unix::fs::symlink(&interpreter, lossy.join("python3")).expect("decoy");
    let path = std::env::join_paths([invalid.as_path(), interpreter.parent().expect("directory")])
        .expect("PATH");
    check_environment(
        Command::new(std::env::current_exe().expect("test binary"))
            .env("PATH", path)
            .env(EXPECTED, interpreter),
    );
}
