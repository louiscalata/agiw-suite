use super::*;
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

thread_local! {
    static MISSING_HOME: Cell<bool> = const { Cell::new(false) };
    static NO_ENTROPY: Cell<bool> = const { Cell::new(false) };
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
pub(super) fn random_hex<const N: usize>() -> FeedResult<String> {
    if !NO_ENTROPY.replace(false) {
        return crate::peer_feed::random_hex::<N>();
    }
    assert_eq!(N, 16);
    Err(FeedError::io(std::io::Error::from_raw_os_error(5), None))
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

#[test]
// peer_feed.py: def _control_get(state_dir, port, path, deadline=CONTROL_DEADLINE)
fn nonce_entropy_failure() {
    let home = crate::urandom::mkdtemp("agiw-feed-").unwrap();
    NO_ENTROPY.set(true);
    let missing = control_get(&home, 0, LISTING, CONTROL_DEADLINE).unwrap_err();
    compare(&home, "entropy", missing);
    assert!(NO_ENTROPY.get());
    let path = home.join(CONTROL_TOKEN);
    fs::write(&path, [b'0'; 64]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let error = control_get(&home, 0, LISTING, CONTROL_DEADLINE).unwrap_err();
    assert_eq!(error.errno, Some(5));
    compare(&home, "entropy", error);
    fs::remove_dir_all(home).unwrap();
}

#[test]
// peer_link.py: def _http(address, port, method, path, headers, body, limit, deadline=FETCH_DEADLINE, *, connection=None, keep_alive=False)
fn control_deadline_overflow() {
    for deadline in [1e19, 9_223_372_036.854_776, 1e10] {
        let result = transport::get(ControlRequest {
            port: 0,
            path: LISTING,
            headers: &[],
            limit: 1024,
            deadline,
        });
        compare(Path::new("."), &deadline.to_string(), result.unwrap_err());
    }
}
