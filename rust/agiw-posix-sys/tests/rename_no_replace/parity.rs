use super::rename_no_replace;
use crate::gap_getpass::tests::{oracle_io, ChildGuard};
use crate::gap_owner_names::suite_oracle;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Directory(PathBuf);

impl Directory {
    // CPython 3.13, Lib/tempfile.py: def mkdtemp(suffix=None, prefix=None, dir=None)
    fn new(label: &str) -> Self {
        let name = format!("agiw-rename-{label}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Missing,
    File,
    Empty,
    Full,
    Dangling,
}

impl Entry {
    // scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
    fn create(self, path: &Path, data: &[u8]) {
        match self {
            Self::Missing => {}
            Self::File => fs::write(path, data).unwrap(),
            Self::Empty => fs::create_dir(path).unwrap(),
            Self::Full => {
                fs::create_dir(path).unwrap();
                fs::write(path.join("item"), data).unwrap();
            }
            Self::Dangling => symlink("absent", path).unwrap(),
        }
    }

    // scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
    fn check(self, path: &Path, data: &[u8]) {
        match self {
            Self::Missing => assert_eq!(
                fs::symlink_metadata(path).unwrap_err().kind(),
                ErrorKind::NotFound
            ),
            Self::File => assert_eq!(fs::read(path).unwrap(), data),
            Self::Empty => assert!(fs::read_dir(path).unwrap().next().is_none()),
            Self::Full => {
                assert_eq!(fs::read_dir(path).unwrap().count(), 1);
                assert_eq!(fs::read(path.join("item")).unwrap(), data);
            }
            Self::Dangling => {
                assert_eq!(fs::read_link(path).unwrap(), Path::new("absent"));
                assert!(!path.try_exists().unwrap());
            }
        }
    }
}

// scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
fn python_renames(home: &Path) {
    let mut child = ChildGuard(
        Command::new(oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("../rename_no_replace.pyfragment"),
            ])
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/vendor-sync.py"
            ))
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("XDG_CONFIG_HOME", home)
            .env("XDG_STATE_HOME", home)
            .current_dir(home)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(child
        .wait_bounded()
        .expect("rename oracle timeout")
        .success());
}

#[test]
// scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
fn renames_and_refusals_match_python() {
    use Entry::*;
    const EEXIST: i32 = 17;
    const ENOENT: i32 = 2;
    let fixtures = [
        (File, Missing, 0),
        (Full, Missing, 0),
        (File, File, EEXIST),
        (Full, Empty, EEXIST),
        (Full, Full, EEXIST),
        (File, Dangling, EEXIST),
        (Missing, Missing, ENOENT),
    ];
    let home = Directory::new("cases");
    let (mut rng, count) = suite_oracle::corpus(8);
    let mut cases = Vec::new();
    for index in 0..fixtures.len() + count {
        let &(source, target, expected) =
            fixtures.get(index).unwrap_or_else(|| rng.choice(&fixtures));
        let suffix: String = (0..rng.below(20))
            .map(|_| *rng.choice(&['a', ' ', '-', '.', '雪', '\n']))
            .collect();
        let case = home.0.join(format!("{index}-{suffix}"));
        for dir in [case.join("rust"), case.join("python")] {
            fs::create_dir_all(&dir).unwrap();
            source.create(&dir.join("source"), b"source");
            target.create(&dir.join("target"), b"target");
        }
        cases.push((case, source, target, expected));
    }
    python_renames(&home.0);
    for (case, source, target, expected) in cases {
        let dir = case.join("rust");
        let old = dir.join("source");
        let new = dir.join("target");
        let inode = |path: &Path| match fs::symlink_metadata(path) {
            Ok(metadata) => Some(metadata.ino()),
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::NotFound);
                None
            }
        };
        let before = (inode(&old), inode(&new));
        let result = rename_no_replace(&old, &new);
        let errno = result.map_or_else(|error| error.raw_os_error().unwrap(), |()| 0);
        assert_eq!(errno, expected, "{source:?} to {target:?}");
        assert_eq!(
            fs::read_to_string(case.join("errno")).unwrap(),
            errno.to_string()
        );
        if expected == 0 {
            assert_eq!((inode(&old), inode(&new)), (None, before.0));
        } else {
            assert_eq!((inode(&old), inode(&new)), before);
        }
        for dir in [dir, case.join("python")] {
            if expected == 0 {
                Missing.check(&dir.join("source"), b"");
                source.check(&dir.join("target"), b"source");
            } else {
                source.check(&dir.join("source"), b"source");
                target.check(&dir.join("target"), b"target");
            }
        }
    }
}

#[test]
// scripts/vendor-sync.py: def rename_no_replace(source: pathlib.Path, target: pathlib.Path)
fn nul_in_either_path_is_invalid() {
    let home = Directory::new("nul");
    let source = home.0.join("source");
    let target = home.0.join("target");
    fs::write(&source, b"source").unwrap();
    for (old, new) in [
        (home.0.join("source\0suffix"), target.clone()),
        (source.clone(), home.0.join("target\0suffix")),
    ] {
        let error = rename_no_replace(&old, &new).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        Entry::File.check(&source, b"source");
        Entry::Missing.check(&target, b"");
    }
}
