use crate::json::{self, Value as V};
use crate::mem_guard_events::{self as events, JOURNAL_MAX};
use crate::mem_guard_registry::{registration_tree, Registry};
use crate::python_str::fsdecode;
use crate::telemetry_live::CommandOutcome;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

const CHILD: &str = "import os;print(repr(os.environb.get(b'LC_ALL')))";

struct Temp(PathBuf);

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, **kwargs)
fn check(name: &str, results: Vec<V>) {
    let tmp = Temp(crate::urandom::mkdtemp("monitor-oracle-").unwrap());
    let output = Command::new("python3")
        .args(["-IB", "-c", include_str!("oracle.pyfragment")])
        .arg(crate::checkout::fixture::root())
        .args([name, CHILD])
        .current_dir(&tmp.0)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &tmp.0)
        .env("TMPDIR", &tmp.0)
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert_eq!(
        V::Array(results),
        json::loads_with_message(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    );
}

#[test]
// mem_guard_events.py: def write(self, event)
fn journal_vanishing_rotation() {
    let tmp = Temp(crate::urandom::mkdtemp("rotate-").unwrap());
    let path = tmp.0.join("events.jsonl");
    let rotated = tmp.0.join("events.jsonl.1");
    let mut results = vec![];
    for removed in [false, true] {
        fs::write(&path, vec![b'x'; JOURNAL_MAX]).unwrap();
        let ok = events::journal_write_with(
            &path,
            &V::object(vec![("k", V::integer(1))]),
            || 1.5,
            JOURNAL_MAX,
            |src, dst| {
                if removed {
                    fs::remove_file(src)?;
                }
                fs::rename(src, dst)
            },
        )
        .unwrap();
        results.push(V::Array(vec![
            V::Bool(ok),
            V::string(fs::read_to_string(&path).unwrap_or_default()),
            V::Bool(rotated.exists()),
        ]));
        if rotated.exists() {
            fs::remove_file(&rotated).unwrap();
        }
    }
    check("rotation", results);
}

#[test]
// mem_guard.py: def journal(self)
fn journal_clock_after_parent() {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let tmp = Temp(crate::urandom::mkdtemp("clock-").unwrap());
    let parent = ROOT.get_or_init(|| tmp.0.join("state"));
    let clock = || {
        if ROOT.get().unwrap().is_dir() {
            1.5
        } else {
            0.0
        }
    };
    let mut results = vec![];
    for existing in [true, false] {
        if existing {
            fs::create_dir(parent).unwrap();
        }
        let ctx = crate::mem_guard_cli::Context {
            state_root: parent.clone(),
            clock,
            registry: Registry::new(parent.clone(), agiw_posix_sys::getuid(), 100, clock),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let ok = ctx.journal(&V::Object(vec![])).unwrap();
        results.push(V::Array(vec![
            V::Bool(ok),
            V::string(fs::read_to_string(parent.join("events.jsonl")).unwrap()),
        ]));
        fs::remove_dir_all(parent).unwrap();
    }
    check("clock", results);
}

#[test]
// mem_guard.py: def register(self, pid, label)
fn registry_without_libproc() {
    let tmp = Temp(crate::urandom::mkdtemp("ps-only-").unwrap());
    let registry = Registry::new(tmp.0.clone(), agiw_posix_sys::getuid(), 100, || 1.5)
        .with_processes(|| None, |_| None, |_, _| unreachable!());
    let errors = [
        registration_tree(2, 100, None, &Default::default(), true).unwrap_err(),
        registry
            .register(&V::integer(2), &V::string("x"))
            .unwrap_err(),
    ];
    check(
        "registry",
        errors
            .iter()
            .map(|e| V::Array(vec![V::string(e.code()), V::string(e.text())]))
            .collect(),
    );
}

#[test]
// gpu_probe.py: def mac_gpu(runner=subprocess.run, environ=None)
fn gpu_child_environment_bytes() {
    let mut results = vec![];
    for locale in [b"C".as_slice(), b"\xff"] {
        let env = [
            (OsString::from("PATH"), std::env::var_os("PATH").unwrap()),
            ("LC_ALL".into(), OsStr::from_bytes(locale).to_owned()),
        ];
        let argv = ["python3", "-IB", "-c", CHILD].map(String::from);
        let _ = crate::gpu_probe::mac_gpu_with(
            |_, timeout| {
                assert_eq!(timeout, Duration::from_millis(1500));
                let result =
                    crate::gpu_probe::run_ioreg(&argv, Duration::from_secs(30), env.into_iter());
                let crate::process::Outcome::Exited {
                    code: Some(code),
                    stdout,
                    stderr,
                } = &result
                else {
                    panic!("{result:?}")
                };
                results.push(V::Array(vec![
                    V::integer((*code).into()),
                    V::string(stdout),
                    V::string(stderr),
                ]));
                result
            },
            None,
        );
    }
    check("gpu", results);
}

#[test]
// telemetry.py: def _scan_jev_judgment(archive)
fn jev_tied_filename_bytes() {
    let mut results = vec![];
    for name in [b"a.json".as_slice(), b"\xc3.json"] {
        let mut candidates =
            [name, b"\xc3\xa9.json"].map(|n| (1700000000., PathBuf::from(OsStr::from_bytes(n))));
        crate::telemetry_jev::sort_candidates(&mut candidates);
        results.push(V::string(fsdecode(candidates[0].1.as_os_str())));
    }
    check("jev", results);
}

#[test]
// telemetry.py: def _windows_worker_probe_locked()
fn windows_dispatch_path_bytes() {
    let mut results = vec![];
    for name in [b"chami-dispatch".as_slice(), b"chami-\xff-dispatch"] {
        let mut argv = vec![];
        let observed = crate::telemetry_windows_probe::probe_command(
            &mut |spec| {
                argv = spec.arguments.iter().map(|arg| V::string(fsdecode(arg.as_ref()))).collect();
                CommandOutcome::Exited {
                    code: Some(0),
                    stdout: br#"{"ok":true,"evidence_scope":"heartbeat_inventory_only_not_inference_or_native_parity","age":1,"models":["gemma"]}"#.to_vec(),
                }
            },
            Path::new(OsStr::from_bytes(name)),
            None,
            &mut || 1700000000.,
        ).ok().flatten();
        results.push(V::Array(vec![
            V::Array(argv),
            observed.map_or(V::Null, |obs| {
                V::Array(vec![
                    V::Float(obs.heartbeat_unix),
                    V::Array(obs.models_advertised.into_iter().map(V::string).collect()),
                    V::integer(obs.model_count as i128),
                    obs.lanes.unwrap_or(V::Null),
                    obs.hardware,
                ])
            }),
        ]));
    }
    check("windows", results);
}
