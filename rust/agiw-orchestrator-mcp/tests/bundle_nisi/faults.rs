use std::cell::Cell;
pub(super) use std::fs::*;
use std::io;
use std::path::Path;

thread_local! {
    static FAULT: Cell<&'static str> = const { Cell::new("") };
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

// bundle_nisi.py: def verify(source=SOURCE)
pub(super) fn before_verify(path: &Path) -> Result<(), super::Error> {
    CALLS.set(CALLS.get() + 1);
    if FAULT.get() == "verify" && CALLS.get() == 2 {
        let error = super::os_error(&io::Error::from_raw_os_error(5), None, None);
        return Err(super::Error {
            code: error.code(),
            message: error.text(),
        });
    }
    if FAULT.get() == "rollback" && path.ends_with("dest") {
        return Err(super::Error::value("Nisi payload file set mismatch"));
    }
    Ok(())
}

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
pub(super) fn remove_dir_all(path: &Path) -> io::Result<()> {
    if (FAULT.get() == "cleanup"
        && path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".nisi-stage-"))
        || (FAULT.get() == "rollback" && path.ends_with("dest"))
    {
        return Err(io::Error::from_raw_os_error(5));
    }
    std::fs::remove_dir_all(path)
}

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
pub(super) fn rename(path: &Path, target: impl AsRef<Path>) -> io::Result<()> {
    if FAULT.get() == "move" {
        return Err(io::Error::from_raw_os_error(5));
    }
    std::fs::rename(path, target)
}

// bundle_nisi.py: def main()
fn compare(mode: &'static str) {
    let root = crate::checkout::fixture::root();
    let home = crate::urandom::mkdtemp("bundle-fault-")
        .unwrap()
        .canonicalize()
        .unwrap();
    let dest = home.join("dest");
    let expected = std::process::Command::new("python3")
        .args(["-IB", "-c", include_str!("faults.pyfragment")])
        .arg(root)
        .arg(mode)
        .current_dir(&home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .output()
        .unwrap();
    assert!(expected.status.success(), "{expected:?}");
    let args = if mode == "verify" {
        vec!["--verify"]
    } else {
        vec!["--destination", dest.to_str().unwrap()]
    };
    FAULT.set(mode);
    CALLS.set(0);
    let super::Parsed::Exit {
        code,
        stdout,
        stderr,
    } = super::main(&args, None, root)
    else {
        panic!()
    };
    FAULT.set("");
    let mut message = stdout;
    let mut stages = 0;
    for entry in home.read_dir().unwrap() {
        let name = entry.unwrap().file_name();
        let name = name.to_str().unwrap();
        if name.starts_with(".nisi-stage-") {
            message = message.replace(name, "<stage>");
            stages += 1;
        }
    }
    let actual = format!(
        "{code} {} {} {stages} {message}",
        u8::from(dest.exists()),
        CALLS.get()
    );
    std::fs::remove_dir_all(home).unwrap();
    assert_eq!(stderr, "");
    assert_eq!(actual, String::from_utf8(expected.stdout).unwrap());
}

#[test]
// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn stage_cleanup_failure() {
    compare("cleanup")
}

#[test]
// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn rollback_failure() {
    compare("rollback")
}

#[test]
// bundle_nisi.py: def main()
fn second_verification_failure() {
    compare("verify")
}

#[test]
// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn move_after_rename_error() {
    compare("move")
}
