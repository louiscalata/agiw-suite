use agiw_orchestrator_mcp::urandom::token_hex;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

// Rust std, fs.rs: pub fn create_dir<P: AsRef<Path>>(path: P) -> io::Result<()>
fn process_directory() -> PathBuf {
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
    dir.push(format!("{}-{}", std::process::id(), token_hex(8)));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("private binary directory");
    dir
}

// Rust std, fs.rs: pub fn hard_link<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> io::Result<()>
pub fn binary(name: &str) -> &'static Path {
    static DIRECTORY: LazyLock<PathBuf> = LazyLock::new(process_directory);
    static ORCHESTRATOR: OnceLock<PathBuf> = OnceLock::new();
    static MEM_GUARD: OnceLock<PathBuf> = OnceLock::new();
    let (path, source) = match name {
        "agiw-orchestrator" => (&ORCHESTRATOR, env!("CARGO_BIN_EXE_agiw-orchestrator")),
        "mem-guard" => (&MEM_GUARD, env!("CARGO_BIN_EXE_mem-guard")),
        _ => panic!("unknown test binary"),
    };
    path.get_or_init(|| {
        let destination = DIRECTORY.join(name);
        if fs::hard_link(source, &destination).is_err() {
            fs::copy(source, &destination).expect("copy executable into checkout");
        }
        destination
    })
}
