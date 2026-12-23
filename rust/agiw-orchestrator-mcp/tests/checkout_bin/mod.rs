use agiw_orchestrator_mcp::urandom::token_hex;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

pub struct Binary {
    directory: PathBuf,
    path: PathBuf,
}

impl Binary {
    // Rust std, path.rs: pub fn as_path(&self) -> &Path
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }
}

impl Drop for Binary {
    // Rust std, fs.rs: pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> io::Result<()>
    fn drop(&mut self) {
        fs::remove_dir_all(&self.directory).expect("remove private binary directory");
    }
}

// Rust std, fs.rs: pub fn create_dir<P: AsRef<Path>>(path: P) -> io::Result<()>
fn private_directory() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for component in ["target", "checkout-bin"] {
        dir.push(component);
        if let Err(error) = fs::create_dir(&dir) {
            assert!(
                error.kind() == std::io::ErrorKind::AlreadyExists
                    && dir.symlink_metadata().expect("check directory").is_dir(),
                "create {}: {error}",
                dir.display()
            );
        }
    }
    dir.push(format!("{}-{}", std::process::id(), token_hex(8).unwrap()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("private binary directory");
    dir
}

// Rust std, fs.rs: pub fn hard_link<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> io::Result<()>
pub fn binary(name: &str) -> Binary {
    let source = match name {
        "agiw-orchestrator" => env!("CARGO_BIN_EXE_agiw-orchestrator"),
        "agiw-monitor" => env!("CARGO_BIN_EXE_agiw-monitor"),
        "bundle-nisi" => env!("CARGO_BIN_EXE_bundle-nisi"),
        "check-wrapper-archive" => env!("CARGO_BIN_EXE_check-wrapper-archive"),
        "eci-fast-check" => env!("CARGO_BIN_EXE_eci-fast-check"),
        "eci-fast-check-adapter" => env!("CARGO_BIN_EXE_eci-fast-check-adapter"),
        "eci-tuning" => env!("CARGO_BIN_EXE_eci-tuning"),
        "export-build-inputs" => env!("CARGO_BIN_EXE_export-build-inputs"),
        "fleet-local-pilot" => env!("CARGO_BIN_EXE_fleet-local-pilot"),
        "fleet-router-client" => env!("CARGO_BIN_EXE_fleet-router-client"),
        "free-pool-call" => env!("CARGO_BIN_EXE_free-pool-call"),
        "free-pool-lane" => env!("CARGO_BIN_EXE_free-pool-lane"),
        "freeze-build-inputs" => env!("CARGO_BIN_EXE_freeze-build-inputs"),
        "make-sha256sums" => env!("CARGO_BIN_EXE_make-sha256sums"),
        "mem-guard" => env!("CARGO_BIN_EXE_mem-guard"),
        "pc-tunnel" => env!("CARGO_BIN_EXE_pc-tunnel"),
        "suite-monitor" => env!("CARGO_BIN_EXE_suite-monitor"),
        "worker-receipt-check" => env!("CARGO_BIN_EXE_worker-receipt-check"),
        "worker-service" => env!("CARGO_BIN_EXE_worker-service"),
        _ => panic!("unknown test binary"),
    };
    let directory = private_directory();
    let guard = Binary {
        path: directory.join(name),
        directory,
    };
    if fs::hard_link(source, guard.path()).is_err() {
        fs::copy(source, guard.path()).expect("copy executable into checkout");
    }
    guard
}

#[test]
// Rust std, fs.rs: pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> io::Result<()>
fn drop_removes_only_its_own_directory() {
    let other = binary("agiw-orchestrator");
    let directory = {
        let guard = binary("agiw-orchestrator");
        assert_ne!(guard.directory, other.directory);
        assert!(guard.directory.is_dir());
        assert!(guard.path().is_file());
        guard.directory.clone()
    };
    assert!(!directory.try_exists().expect("check dropped directory"));
    assert!(other.path().is_file());
}

#[test]
// Rust std, thread/scoped.rs: pub fn join(self) -> Result<T>
fn panic_removes_binary_directory() {
    let guard = binary("mem-guard");
    let directory = guard.directory.clone();
    assert!(directory.is_dir());
    let panic = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                assert!(guard.path().is_file());
                panic!("binary holder panicked");
            })
            .join()
    })
    .expect_err("holder must panic");
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"binary holder panicked")
    );
    assert!(!directory.try_exists().expect("check unwound directory"));
}
