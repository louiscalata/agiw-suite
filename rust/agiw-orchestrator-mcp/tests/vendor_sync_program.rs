#[path = "vendor_sync_program/download.rs"]
mod download;
#[cfg(target_os = "macos")]
#[path = "vendor_sync_program/no_archive.rs"]
mod no_archive;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    json::{self, Value},
    process::{run_os, Output},
    urandom::mkdtemp,
    vendor_sync::Error,
    vendor_sync_program::{rename_no_replace, sync, unavailable, unpack},
};
use agiw_posix_sys::at::rename_no_replace as native_rename;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use suite_oracle::{corpus, oracle_io, Cleanup};

struct Oracle {
    pipe: oracle_io::Oracle,
    home: Cleanup,
}

impl Oracle {
    // vendor-sync.py: def main()
    fn new() -> Self {
        let home = Cleanup(mkdtemp("vendor-sync-").unwrap().canonicalize().unwrap());
        let pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    concat!(
                        include_str!("vendor_download.pyfragment"),
                        "\n",
                        include_str!("vendor_sync_program.pyfragment")
                    ),
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ])
                .env_clear()
                .env("HOME", &home.0)
                .env("TMPDIR", &home.0)
                .env("COLUMNS", "80")
                .current_dir(&home.0),
        );
        Self { pipe, home }
    }

    // vendor-sync.py: def sync(tag, dest, archive)
    fn prepare(&mut self, op: &str, case: &str, args: Vec<Value>) -> (PathBuf, Value) {
        let request = Value::Array(vec![
            Value::string(op),
            Value::string(case),
            Value::Array(args),
        ]);
        let line = self.pipe.ask(&json::dumps(&request, json::DUMPS_COMPACT));
        (
            self.home.0.join("rust"),
            json::loads_with_message(&line).unwrap(),
        )
    }

    // vendor-sync.py: def sync(tag, dest, archive)
    fn compare(&mut self, op: &str, case: &str, mutation: &[usize]) {
        let args = mutation
            .iter()
            .map(|&n| Value::integer(n as i128))
            .collect();
        let (root, expected) = self.prepare(op, case, args);
        let dest = root.join("sub/bundle");
        let archive = root.join("release.tgz");
        let mut stderr = String::new();
        let result = if op == "unpack" {
            let text = fs::read_to_string(root.join("manifest.json")).unwrap();
            let manifest = json::loads_with_message(&text).unwrap();
            unpack(&fs::read(archive).unwrap(), &dest, &manifest).map(|()| Value::Null)
        } else {
            let tag = match case {
                "invalid" => "bad",
                "mismatch" => "v2.0.0",
                _ => "v1.2.3",
            };
            sync(
                tag,
                &dest,
                (case != "download").then_some(archive.as_path()),
                &unavailable,
                &|source, target| rename(case, &dest, source, target),
                &mut stderr,
            )
        };
        let (class, value) = match result {
            Ok(value) => ("ok", value),
            Err(Error { class, message }) => (class, Value::string(message)),
        };
        let actual = Value::Array(vec![Value::string(class), value, Value::string(stderr)]);
        assert_eq!(actual, expected, "{op} {case} {mutation:?}");
        compare_tree(&root, &self.home.0.join("python"));
    }

    // vendor-sync.py: def main()
    fn program(&mut self, case: &str, args: &[&str]) {
        let (root, expected) = self.prepare(
            "main",
            case,
            args.iter().copied().map(Value::string).collect(),
        );
        let actual = self.invoke(&root, vec![env!("CARGO_BIN_EXE_vendor-sync").into()], args);
        assert_eq!(actual, expected, "{case} {args:?}");
        compare_tree(&root, &self.home.0.join("python"));
    }

    // vendor-sync.py: def main()
    fn invoke(&self, root: &Path, mut argv: Vec<OsString>, args: &[&str]) -> Value {
        argv.extend(args.iter().map(OsString::from));
        let env = [
            ("HOME".into(), self.home.0.as_os_str().to_owned()),
            ("TMPDIR".into(), self.home.0.as_os_str().to_owned()),
            ("COLUMNS".into(), "80".into()),
        ];
        let output = run_os(&argv, Some(root), &env, Duration::from_secs(15));
        let Output::Exited {
            code: Some(code),
            stdout,
            stderr,
        } = output
        else {
            panic!("program did not exit normally: {output:?}")
        };
        Value::Array(vec![
            Value::integer(code.into()),
            Value::string(stdout),
            Value::string(stderr.replace(
                root.to_str().unwrap(),
                self.home.0.join("rust").to_str().unwrap(),
            )),
        ])
    }
}

impl Drop for Oracle {
    // vendor-sync.py: def main()
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.pipe.finish();
        }
    }
}

// vendor-sync.py: def rename_no_replace(source, target)
fn rename(case: &str, dest: &Path, source: &Path, target: &Path) -> io::Result<()> {
    if source == dest && matches!(case, "changed" | "extra") {
        let name = if case == "changed" {
            "nisi.mjs"
        } else {
            "extra"
        };
        fs::write(source.join("package/bin").join(name), b"edit")?;
    }
    match (source.file_name().and_then(|name| name.to_str()), case) {
        (Some("next"), "rollback" | "rollback-collision") => {
            return Err(io::Error::other("interrupted publication"))
        }
        (Some("next"), "collision") | (Some("previous"), "rollback-collision") => {
            fs::create_dir(target)?
        }
        (Some("next"), "cleanup") => fs::write(source.with_file_name("other"), [])?,
        _ => {}
    }
    native_rename(source, target)
}

// vendor-sync.py: def vendor_state(path)
fn compare_tree(actual: &Path, expected: &Path) {
    let meta = actual.symlink_metadata().unwrap();
    assert_eq!(
        meta.mode(),
        expected.symlink_metadata().unwrap().mode(),
        "{actual:?}"
    );
    if meta.is_symlink() {
        assert_eq!(
            fs::read_link(actual).unwrap(),
            fs::read_link(expected).unwrap()
        );
    } else if meta.is_file() {
        assert_eq!(
            meta.len(),
            expected.symlink_metadata().unwrap().len(),
            "{actual:?}"
        );
        let mut left = fs::File::open(actual).unwrap();
        let mut right = fs::File::open(expected).unwrap();
        let mut a = [0; 8192];
        let mut b = [0; 8192];
        loop {
            let n = left.read(&mut a).unwrap();
            if n == 0 {
                break;
            }
            right.read_exact(&mut b[..n]).unwrap();
            assert!(a[..n] == b[..n], "{actual:?}");
        }
    } else {
        assert!(meta.is_dir());
        let names = |path: &Path| {
            let mut entries = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            entries.sort();
            entries
        };
        let entries = names(actual);
        assert_eq!(entries, names(expected), "{actual:?}");
        for name in entries {
            compare_tree(&actual.join(&name), &expected.join(&name));
        }
    }
}

#[test]
// vendor-sync.py: def rename_no_replace(source, target)
fn native_rename_errors() {
    let mut oracle = Oracle::new();
    for (source, target) in [
        ("source", "target"),
        ("missing'雪\n", "absent"),
        ("source", "missing/child"),
        ("missing\0suffix", "absent"),
        ("source\0suffix", "target"),
        ("source", "target\0suffix"),
        ("source", "missing/child\0suffix"),
    ] {
        let (root, expected) = oracle.prepare(
            "rename",
            "",
            vec![Value::string(source), Value::string(target)],
        );
        let error =
            rename_no_replace(&root.join(source), &root.join(target), &native_rename).unwrap_err();
        let actual = Value::Array(vec![
            Value::string(error.class),
            Value::string(error.message),
            Value::string(""),
        ]);
        assert_eq!(actual, expected, "{source:?} -> {target:?}");
        compare_tree(&root, &oracle.home.0.join("python"));
    }
}

#[test]
// vendor-sync.py: def sync(tag, dest, archive)
fn publication_and_recovery() {
    let mut oracle = Oracle::new();
    for case in [
        "first",
        "upgrade",
        "same",
        "changed",
        "extra",
        "rollback",
        "collision",
        "rollback-collision",
        "cleanup",
        "workspace",
        "workspace-link",
        "dest-link",
        "archive-link",
        "pin-link",
        "invalid",
        "mismatch",
        "mode",
        "bad-file-hash",
        "download",
    ] {
        oracle.compare("sync", case, &[]);
    }
}

#[test]
// vendor-sync.py: def unpack(data, stage, manifest)
fn archive_order_contents_and_modes() {
    let mut oracle = Oracle::new();
    for case in [
        "wrong-size",
        "wrong-hash",
        "base256",
        "negative",
        "over",
        "cumulative",
        "ustar",
        "gnu",
        "pax",
        "pax-size",
        "global",
        "sparse-gnu",
        "sparse-00",
        "sparse-01",
        "bad-map",
        "overlap",
        "partial-overlap",
        "size-after-real",
        "real-after-size",
        "repeated-size",
        "sparse-10",
        "bad-checksum",
        "late-checksum",
        "bad-first",
        "raw-empty",
        "empty",
        "zero",
        "short-header",
        "short-file",
        "short-padding",
        "no-zero",
        "short-next",
        "short-gzip",
        "short-stored",
        "short-trailer",
        "not-gzip",
        "concatenated",
        "gzip-trailing",
        "gzip-needed",
        "gzip-broken-block",
        "absolute",
        "parent",
        "device",
        "unlisted",
        "outside",
        "symlink",
        "hardlink",
        "fifo",
        "duplicate",
        "unsafe-pax",
        "directory",
    ] {
        for op in ["sync", "unpack"] {
            oracle.compare(op, case, &[]);
        }
    }
}

#[test]
// vendor-sync.py: def unpack(data, stage, manifest)
fn extracted_byte_boundary() {
    let mut oracle = Oracle::new();
    oracle.compare("unpack", "at-limit", &[]);
    oracle.compare("unpack", "expanded-over", &[]);
}

#[test]
// vendor-sync.py: def unpack(data, stage, manifest)
fn seeded_archive_mutations() {
    let mut oracle = Oracle::new();
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        let mutation = [rng.below(2048), rng.below(8), rng.below(4)];
        for op in ["sync", "unpack"] {
            oracle.compare(op, "mutate", &mutation);
        }
    }
}

// vendor-sync.py: def main()
fn local_archive_run(oracle: &Oracle, root: &Path, case: &str, run: usize) -> Value {
    let args = [
        "sync",
        "--archive",
        "release.tgz",
        "--tag",
        "v1.2.3",
        "--dest",
        "sub/bundle",
    ];
    let python = vec![
        oracle_io::python().into_os_string(),
        "-I".into(),
        "-B".into(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/vendor-sync.py").into(),
    ];
    let py = oracle.home.0.join("python");
    let expected = oracle.invoke(&py, python, &args);
    let actual = oracle.invoke(root, vec![env!("CARGO_BIN_EXE_vendor-sync").into()], &args);
    assert_eq!(actual, expected, "{case} run {run}");
    compare_tree(root, &py);
    actual
}

#[test]
// vendor-sync.py: def main()
fn local_archive_programs() {
    let mut oracle = Oracle::new();
    for case in [
        "first",
        "empty-dir",
        "same",
        "upgrade",
        "edited",
        "workspace",
    ] {
        let (root, _) = oracle.prepare("local", case, vec![]);
        let runs = if case == "first" { 2 } else { 1 };
        for run in 1..=runs {
            local_archive_run(&oracle, &root, case, run);
        }
    }
}

#[test]
// vendor-sync.py: def main()
fn command_line_results() {
    let mut oracle = Oracle::new();
    for args in [
        &[][..],
        &["unknown"],
        &["check"],
        &["sync", "--dest", "sub/bundle"],
        &["sync", "--tag"],
        &["check", "--unknown", "--dest", "sub/bundle"],
        &["check", "--dest", "missing"],
        &["sync", "--tag", "invalid", "--dest", "sub/bundle"],
    ] {
        oracle.program("first", args);
    }
    oracle.program("installed", &["check", "--dest", "sub/bundle"]);
    for case in ["first", "installed"] {
        let (root, _) = oracle.prepare("local", case, vec![]);
        let actual = local_archive_run(&oracle, &root, case, 1);
        let stderr = if case == "installed" {
            let dest = root.join("sub/bundle");
            let previous = root.join("sub/bundle.sync/previous");
            format!(
                "Published {}. Previous bundle retained at {} for manual cleanup.\n",
                dest.display(),
                previous.display()
            )
        } else {
            String::new()
        };
        assert_eq!(
            actual,
            Value::Array(vec![
                Value::integer(0),
                Value::string("Nisi 1.2.3 sync passed (2 files)\n"),
                Value::string(stderr),
            ]),
            "{case}"
        );
    }
}
