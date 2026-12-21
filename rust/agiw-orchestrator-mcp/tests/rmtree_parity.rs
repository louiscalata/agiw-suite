mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::free_pool_lane::{cleanup, PoolRefused};
use fuzz_support::{soup, XorShift64Star};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const MODES: [u32; 8] = [0o000, 0o100, 0o300, 0o400, 0o500, 0o555, 0o700, 0o755];

// agiw/free_pool_lane.py: def _cleanup(path)
fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

// CPython 3.13, Lib/os.py: def makedirs(name, mode=0o777, exist_ok=False)
fn grow(
    rng: &mut XorShift64Star,
    directory: &Path,
    outside: &Path,
    depth: usize,
    modes: &mut Vec<(PathBuf, u32)>,
) {
    std::fs::create_dir_all(directory).expect("directory");
    for index in 0..rng.below(4) {
        let path = directory.join(format!("e{index}"));
        match rng.below(6) {
            0 | 1 if depth < 3 => grow(rng, &path, outside, depth + 1, modes),
            2 => std::os::unix::fs::symlink(outside.join("dir"), &path).expect("symlink"),
            3 => std::os::unix::fs::symlink(outside.join("file"), &path).expect("symlink"),
            4 => std::os::unix::fs::symlink(outside.join("missing"), &path).expect("symlink"),
            _ => {
                std::fs::write(&path, soup(rng, 3)).expect("file");
                modes.push((path, *rng.choice(&MODES)));
            }
        }
    }
    if depth > 0 {
        modes.push((directory.to_path_buf(), *rng.choice(&MODES)));
    }
}

// CPython 3.13, Lib/os.py: def walk(top, topdown=True, onerror=None, followlinks=False)
fn listing(base: &Path, directory: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        out.push(format!(
            "{} <unreadable>",
            directory.strip_prefix(base).expect("inside").display()
        ));
        return;
    };
    let mut names: Vec<PathBuf> = entries.map(|entry| entry.expect("entry").path()).collect();
    names.sort();
    for path in names {
        let shown = path
            .strip_prefix(base)
            .expect("inside")
            .display()
            .to_string();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            out.push(format!("{shown} <unsearchable>"));
            continue;
        };
        out.push(format!("{shown} {:o}", meta.mode()));
        if meta.is_dir() {
            listing(base, &path, out);
        }
    }
}

// CPython 3.13, Lib/os.py: def chmod(path, mode, *, dir_fd=None, follow_symlinks=True)
fn unlock(directory: &Path) {
    drop(std::fs::set_permissions(
        directory,
        std::fs::Permissions::from_mode(0o700),
    ));
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("entry").path();
        if std::fs::symlink_metadata(&path).expect("lstat").is_dir() {
            unlock(&path);
        }
    }
}

// CPython 3.13, Lib/shutil.py: def rmtree(path, ignore_errors=False, onerror=None, *, onexc=None, dir_fd=None, _onexc_kwargs=False)
fn build(seed: u64, base: &Path) -> PathBuf {
    let mut rng = XorShift64Star::new(seed);
    let outside = base.join("outside");
    std::fs::create_dir_all(outside.join("dir")).expect("outside dir");
    std::fs::write(outside.join("file"), "x").expect("outside file");
    std::fs::set_permissions(outside.join("dir"), std::fs::Permissions::from_mode(0o555))
        .expect("chmod");
    std::fs::set_permissions(outside.join("file"), std::fs::Permissions::from_mode(0o444))
        .expect("chmod");
    let workdir = base.join("work");
    let mut modes = Vec::new();
    match rng.below(10) {
        0 => {}
        1 => std::os::unix::fs::symlink(outside.join("dir"), &workdir).expect("symlink"),
        2 => std::os::unix::fs::symlink(outside.join("missing"), &workdir).expect("symlink"),
        _ => grow(&mut rng, &workdir, &outside, 0, &mut modes),
    }
    for (path, mode) in modes {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    workdir
}

#[test]
// agiw/free_pool_lane.py: def _cleanup(path)
fn rust_cleanup_matches_python_cleanup() {
    python_version::require_python();
    let cases: u64 =
        std::env::var("AGIW_FUZZ_CASES").map_or(300, |text| text.parse().expect("cases"));
    let seed: u64 = std::env::var("AGIW_FUZZ_SEED").map_or(7, |text| text.parse().expect("seed"));
    let scratch = agiw_orchestrator_mcp::urandom::mkdtemp("agiw-rmtree-parity-").expect("mkdtemp");
    let mut python_workdirs = Vec::new();
    for case in 0..cases {
        python_workdirs.push(build(seed + case, &scratch.join(format!("python-{case}"))));
    }
    let script = "import sys\nsys.path.insert(0, sys.argv[1])\nfrom agiw.free_pool_lane import _cleanup\nfor workdir in sys.argv[2:]:\n    try:\n        _cleanup(workdir)\n        print('OK')\n    except Exception as exc:\n        print(type(exc).__name__.upper())\n";
    let output = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            script,
            repository_root().to_str().expect("UTF-8"),
        ])
        .env("HOME", &scratch)
        .env("TMPDIR", &scratch)
        .args(&python_workdirs)
        .output()
        .expect("python cleanup");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python_results: Vec<String> = String::from_utf8(output.stdout)
        .expect("UTF-8")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(python_results.len() as u64, cases);
    let mut raised = 0;
    for case in 0..cases {
        let rust_base = scratch.join(format!("rust-{case}"));
        let rust_result = match cleanup(&build(seed + case, &rust_base)) {
            Ok(()) => "OK".to_string(),
            Err(PoolRefused(code)) => code.to_string(),
        };
        let python_base = scratch.join(format!("python-{case}"));
        let mut python_tree = Vec::new();
        let mut rust_tree = Vec::new();
        listing(&python_base, &python_base, &mut python_tree);
        listing(&rust_base, &rust_base, &mut rust_tree);
        assert_eq!(python_results[case as usize], rust_result, "case {case}");
        assert_eq!(python_tree, rust_tree, "case {case}");
        if rust_result != "OK" {
            raised += 1;
        }
    }
    unlock(&scratch);
    std::fs::remove_dir_all(&scratch).expect("cleanup scratch");
    eprintln!("{cases} trees, {raised} raised TYPEERROR");
}
