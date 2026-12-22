use super::{check, corpus, manifest_args, odd};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

pub(super) struct Restore(PathBuf, fs::Permissions);

impl Restore {
    // package-release.sh: PY, with os.scandir(pending.pop()) as entries
    pub(super) fn deny(path: PathBuf) -> Self {
        let original = fs::metadata(&path).unwrap().permissions();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        Self(path, original)
    }
}

impl Drop for Restore {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::set_permissions(&self.0, self.1.clone()).unwrap();
    }
}

// package-release.sh: PY, with os.scandir(pending.pop()) as entries
fn unreadable(directory: &str) {
    assert_ne!(
        agiw_posix_sys::server::effective_uid(),
        0,
        "NOT_RUN: root can read permission-denied folders"
    );
    let args = manifest_args("0", "1.2.3", "rust");
    check("release-manifest", directory, &args, &[]);
}

#[test]
// package-release.sh: PY, with os.scandir(pending.pop()) as entries
fn unreadable_rust_root() {
    unreadable("source/rust");
}

#[test]
// package-release.sh: PY, with os.scandir(pending.pop()) as entries
fn unreadable_nested_source() {
    unreadable("source/rust/crate/src");
}

#[test]
// package-release.sh: PY, Path(out).write_text
fn manifest_write_failure() {
    let args = manifest_args("0", "1.2.3", "rust");
    check("release-manifest", "short-write", &args, &[]);
}

#[test]
// package-release.sh: PY, monitor_server, app, *inputs) = sys.argv[1:]
fn leading_arguments() {
    let args = manifest_args("0", "1.2.3", "rust");
    for count in 14..=19 {
        check("release-manifest", "arity", &args[..count], &[]);
    }
}

#[test]
// package-release.sh: PY, inputs.extend(str(path.relative_to(frozen)) for path in candidates if path.is_file())
fn sources_and_binaries() {
    for server in ["python", "rust", "other"] {
        let mut args = manifest_args("1", "1.2.3", server);
        args.extend(["plain", "rust/z", "rust/z", "./rust/z", "sub/run", "plain"]);
        check("release-manifest", "files", &args, &[]);
        check("release-manifest", "linked-roots", &args, &[]);
        let mut args = manifest_args("0", "1.2.3", server);
        args.push("plain");
        for case in [
            "missing-rust",
            "file-rust",
            "missing-bin",
            "empty-bin",
            "file-bin",
            "bin-folder",
            "bin-dir-link",
            "bin-dangling",
        ] {
            check("release-manifest", case, &args, &[]);
        }
        args.push("absent");
        check("release-manifest", "missing-bin", &args, &[]);
    }
}

#[test]
// package-release.sh: PY, hashlib.sha256(path.read_bytes()).hexdigest()
fn seeded_rust_files() {
    let (mut rng, count) = corpus(16);
    for _ in 0..count {
        let name = odd(&mut rng);
        let version = odd(&mut rng);
        let source = format!("rust/crate/src/{name}");
        let mut args = manifest_args("1", &version, "rust");
        args.extend([source.as_str(), "plain", &name]);
        check("release-manifest", "odd", &args, &[]);
    }
}
