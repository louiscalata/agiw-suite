use super::{monitor_root, MARKER, MODULE};
use std::fs;

#[test]
// server.py: ROOT = Path(__file__).resolve().parent / 'web'
fn monitor_uses_only_the_enclosed_resources() {
    let outer = crate::urandom::mkdtemp("agiw-enclosing-").unwrap();
    let resources = outer.join("Monitor.app/Contents/Resources");
    let bin = resources.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let project = "[project]\nname = 'agiw'\n";
    for root in [&outer, &resources] {
        fs::write(root.join(MARKER), project).unwrap();
        fs::write(root.join(MODULE), []).unwrap();
    }
    assert_eq!(monitor_root(&bin).unwrap(), resources);
    assert_eq!(monitor_root(&outer.join("target/release")).unwrap(), outer);
    let mut failures = Vec::new();
    for marker in [MODULE, MARKER] {
        let path = resources.join(marker);
        fs::remove_file(&path).unwrap();
        failures.push((marker, monitor_root(&bin)));
        fs::copy(outer.join(marker), path).unwrap();
    }
    fs::write(resources.join(MARKER), "[project]\nname = 'other'\n").unwrap();
    failures.push((MARKER, monitor_root(&bin)));
    fs::copy(outer.join(MARKER), bin.join(MARKER)).unwrap();
    fs::copy(outer.join(MODULE), bin.join(MODULE)).unwrap();
    failures.push((MARKER, monitor_root(&bin)));
    fs::remove_dir_all(&outer).unwrap();
    for (marker, result) in failures {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(resources.to_str().unwrap()), "{error}");
        assert!(error.contains(marker), "{error}");
    }
}
