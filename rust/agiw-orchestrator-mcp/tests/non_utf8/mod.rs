use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::Command;

// CPython 3.13, Lib/os.py: def fsdecode(filename)
pub fn names() -> [&'static OsStr; 2] {
    [OsStr::new("hôme"), OsStr::from_bytes(b"home-\xff")]
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, **kwargs)
pub fn oracle(operation: &str) -> Command {
    let mut command = Command::new("python3");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("COLUMNS", "80")
        .args(["-I", "-B", "-c", include_str!("oracle.pyfragment")])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .arg(operation);
    command
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, **kwargs)
pub fn compare_env(
    operation: &str,
    user: &OsStr,
    home: &OsStr,
    path: &str,
    actual: impl Fn() -> OsString,
) {
    if let Some(expected) = std::env::var_os("AGIW_EXPECTED_PATH") {
        assert_eq!(actual(), expected);
        return;
    }
    let env = [
        ("USER", user),
        ("HOME", home),
        ("AGIW_MACHINE_LINKS", OsStr::new(path)),
    ];
    let expected = oracle(operation).envs(env).output().unwrap();
    assert!(expected.status.success(), "{expected:?}");
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env_clear()
        .envs(env)
        .env("AGIW_EXPECTED_PATH", OsString::from_vec(expected.stdout))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
