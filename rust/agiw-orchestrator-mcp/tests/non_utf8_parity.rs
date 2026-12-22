mod checkout_bin;
mod fixture_dir;
mod non_utf8;

use agiw_orchestrator_mcp::{json, json::Value, machine_links, nisi_v02, python_str::fsdecode};
use non_utf8::{compare_env, names, oracle};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, **kwargs)
fn compare_cli(module: &str, program: impl AsRef<OsStr>, args: &[&OsStr]) {
    let expected = oracle(module)
        .env("HOME", "/fixture")
        .args(args)
        .output()
        .unwrap();
    let actual = Command::new(program)
        .env_clear()
        .env("HOME", "/fixture")
        .env("COLUMNS", "80")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(actual, expected, "{module} {args:?}");
}

#[test]
// bundle_nisi.py: def main()
fn bundle_nisi_argv() {
    let binary = checkout_bin::binary("bundle-nisi");
    for name in names() {
        let path = Path::new(name).join("missing/bundle");
        compare_cli(
            "bundle_nisi",
            binary.path(),
            &["--destination".as_ref(), path.as_os_str()],
        );
        compare_cli("bundle_nisi", binary.path(), &[name]);
    }
}

#[test]
// eci_tuning.py: def main(argv=None)
fn eci_tuning_argv() {
    let binary = checkout_bin::binary("eci-tuning");
    for name in names() {
        compare_cli("eci_tuning", binary.path(), &["validate".as_ref(), name]);
        compare_cli("eci_tuning", binary.path(), &[name]);
    }
}

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn freeze_build_inputs_argv() {
    for name in names() {
        compare_cli(
            "freeze_build_inputs",
            env!("CARGO_BIN_EXE_freeze-build-inputs"),
            &[".".as_ref(), ".".as_ref(), name],
        );
    }
}

#[test]
// agiw/windows_worker_receipt_check.py: def main(argv=None)
fn worker_receipt_argv() {
    let binary = checkout_bin::binary("worker-receipt-check");
    let dir = fixture_dir::FixtureDir::new("receipt-argv-");
    let path = dir.0.canonicalize().unwrap().join("receipt.json");
    let check =
        |args: &[&OsStr]| compare_cli("agiw.windows_worker_receipt_check", binary.path(), args);
    for name in names() {
        check(&[
            "--receipt".as_ref(),
            name,
            "--expected-model".as_ref(),
            name,
        ]);
        let id = json::dumps(&Value::string(fsdecode(name)), json::DUMPS_COMPACT);
        let job = format!(
            r#"{{"kind":"agiw.windows.job-receipt.v1","schema_version":2,"worker_id":{id},"job_id":{id},"model":{id},"outcome":"BLOCKED"}}"#
        );
        std::fs::write(&path, job).unwrap();
        check(&[
            "--mode".as_ref(),
            "job".as_ref(),
            "--receipt".as_ref(),
            path.as_os_str(),
            "--expected-worker".as_ref(),
            name,
            "--expected-model".as_ref(),
            name,
            "--job-id".as_ref(),
            name,
        ]);
        for flag in ["--worker-source", "--expected-sha256"] {
            check(&[
                "--receipt".as_ref(),
                path.as_os_str(),
                "--expected-model".as_ref(),
                name,
                flag.as_ref(),
                name,
            ]);
        }
    }
}

#[test]
// agiw/machine_links.py: def machine_links_path()
fn machine_links_home() {
    for name in names() {
        for path in ["", "~/fleet.json", "other/path"] {
            compare_env("links", "".as_ref(), name, path, || {
                machine_links::machine_links_path()
                    .unwrap()
                    .into_os_string()
            });
        }
    }
}

#[test]
// nisi_v02.py: def _relative_file(root, name)
fn nisi_evidence_root() {
    for name in names() {
        let home = Path::new(name).join("./sub//.");
        let expected = oracle("relative").env("HOME", &home).output().unwrap();
        assert!(expected.status.success(), "{expected:?}");
        let actual = nisi_v02::relative_file(&home, &Value::string("package.json")).unwrap();
        assert_eq!(actual.as_os_str().as_bytes(), expected.stdout);
    }
}

#[test]
// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
fn nisi_process_home() {
    let args = ["/bin/sh", "-c", "printf %s \"$HOME\""].map(str::to_owned);
    for name in names() {
        let home = Path::new(name).join("./sub//.");
        let expected = oracle("process")
            .env("HOME", &home)
            .args(&args)
            .output()
            .unwrap();
        assert!(expected.status.success(), "{expected:?}");
        assert_eq!(
            nisi_v02::bounded_process(&args, &home, 30.0, 4096).unwrap(),
            (0, expected.stdout)
        );
    }
}
