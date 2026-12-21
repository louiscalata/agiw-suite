use super::*;
use std::cell::Cell;
use std::process::Command;

thread_local! {
    static MISSING_HOME: Cell<bool> = const { Cell::new(false) };
}

// peer_link.py: def default_state_dir()
pub(super) fn try_default_state_dir() -> Result<PathBuf, crate::peer_link::Error> {
    if !MISSING_HOME.replace(false) {
        return crate::peer_link::storage::try_default_state_dir();
    }
    Err(crate::peer_link::Error::new(
        "RUNTIMEERROR",
        "Could not determine home directory.",
    ))
}

// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
fn compare(home: &Path, case: &str, error: FeedError) {
    let output = Command::new("python3")
        .current_dir(home)
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../../../tests/peer_feed/control_errors.pyfragment"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            case,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{} {}\n", error.class, error.message.as_str().unwrap()),
        "{case}"
    );
}

#[test]
// peer_link.py: def default_state_dir()
fn missing_home_directory() {
    MISSING_HOME.set(true);
    compare(
        Path::new("."),
        "from_peer_link",
        from_peer_link(0.0, None, None).unwrap_err(),
    );
    MISSING_HOME.set(true);
    compare(
        Path::new("."),
        "from_peer_link_hosts",
        from_peer_link_hosts(0.0, None, None).unwrap_err(),
    );
}
