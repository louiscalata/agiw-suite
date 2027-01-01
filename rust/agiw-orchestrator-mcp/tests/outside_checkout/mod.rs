use crate::fuzz_support::XorShift64Star;
use crate::program_file;
use agiw_orchestrator_mcp::{process::ChildGuard, urandom::mkdtemp};
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

struct Temp(PathBuf);

pub enum Location {
    Original,
    Detached,
}

impl Drop for Temp {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
pub fn compare(
    location: Location,
    binary: &str,
    python: impl Fn() -> Command,
    cases: &[&[&str]],
    input: &[u8],
) {
    crate::python_version::require_python();
    let home = Temp(mkdtemp("agiw-detached-").expect("mkdtemp"));
    let exe = match location {
        Location::Original => PathBuf::from(binary),
        Location::Detached => {
            let path = home.0.join("detached");
            program_file::copy_program(binary, &path).expect("copy executable outside checkout");
            path
        }
    };
    let stdin = home.0.join("input");
    let stdout = home.0.join("out");
    let stderr = home.0.join("err");
    fs::write(&stdin, input).expect("fixture");
    let check = |args: &[&str], columns: usize| {
        let run = |mut command: Command| {
            let mut child = ChildGuard(
                command
                    .args(args)
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").expect("path"))
                    .env("HOME", &home.0)
                    .env("TMPDIR", &home.0)
                    .env("COLUMNS", columns.to_string())
                    .current_dir(&home.0)
                    .process_group(0)
                    .stdin(File::open(&stdin).unwrap())
                    .stdout(File::create(&stdout).unwrap())
                    .stderr(File::create(&stderr).unwrap())
                    .spawn()
                    .expect("start command"),
            );
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                if let Some(exit) = child.0.try_wait().expect("poll command") {
                    break exit;
                }
                assert!(Instant::now() < deadline, "command timed out {args:?}");
                std::thread::sleep(Duration::from_millis(5));
            };
            (
                status,
                fs::read_to_string(&stdout).unwrap(),
                fs::read_to_string(&stderr).unwrap(),
            )
        };
        let expected = run(python());
        assert!(expected.0.code().is_some_and(|code| matches!(code, 0 | 2)));
        assert_eq!(
            run(Command::new(&exe)),
            expected,
            "{args:?} columns={columns}"
        );
    };
    for args in cases {
        check(args, 80);
    }
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xa61c, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(4, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        check(rng.choice(cases), 32 + rng.below(100));
    }
}
