#[path = "cli_fixture/program.rs"]
mod program;
mod sigint;
pub mod suite_oracle;
mod tool_checkout;

use agiw_orchestrator_mcp::peer_link::storage::{IDENTITY_BACKUP, IDENTITY_FILE};
use agiw_orchestrator_mcp::process::ChildGuard;
use program::{isolate, python};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, Permissions};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io};
use tool_checkout::FixtureDir;

const BINARY: &str = env!("CARGO_BIN_EXE_agiw");
type Files = BTreeMap<PathBuf, (u32, Option<Vec<u8>>)>;

#[derive(Debug, PartialEq)]
struct Outcome {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    files: Files,
}

// agiw/cli.py: def cmd_restore_identity(args, out)
fn snapshot(home: &Path, dir: &Path, files: &mut Files) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.is_dir() || meta.is_file());
        let data = meta.is_file().then(|| fs::read(&path).unwrap());
        files.insert(
            path.strip_prefix(home).unwrap().to_owned(),
            (meta.permissions().mode(), data),
        );
        if meta.is_dir() {
            snapshot(home, &path, files);
        }
    }
}

// peer_link.py: def control_request(state_dir, port, method, path, body=None, limit=..., deadline=20.0)
fn poll(deadline: Instant, side: &str, pid: u32, mode: &str) {
    assert!(
        Instant::now() < deadline,
        "{side} PID {pid} timed out in {mode}"
    );
    std::thread::sleep(Duration::from_millis(5));
}

// agiw/cli.py: def cmd_restore_identity(args, out)
fn setup(home: &Path, mode: &str) {
    fs::create_dir_all(home.join("bin")).unwrap();
    let state = home.join("state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, Permissions::from_mode(0o700)).unwrap();
    let write = |name: &str, data: &str| {
        let path = state.join(name);
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    };
    match mode {
        "restore" => {
            write(IDENTITY_FILE, "{");
            write(
                IDENTITY_BACKUP,
                r#"{"nodeUuid":"00000000-0000-4000-8000-000000000000"}"#,
            );
        }
        "wrong" => write("control-token", &"b".repeat(64)),
        "args" | "damaged" => {}
        _ => write("control-token", &"a".repeat(64)),
    }
}

struct Case<'a> {
    args: Vec<OsString>,
    columns: &'a str,
    mode: &'a str,
    closed: bool,
}

impl<'a> Case<'a> {
    // agiw/cli.py: def build_parser()
    fn new(mode: &'a str, args: &[&str]) -> Self {
        Self {
            args: args.iter().map(OsString::from).collect(),
            columns: "80",
            mode,
            closed: false,
        }
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn run(&self, dir: &Path, side: &str, mut command: Command, address: Option<&str>) -> Outcome {
        let home = dir.join(side);
        setup(&home, self.mode);
        if matches!(self.mode, "interrupt" | "cancel") {
            command = sigint::command(command);
        }
        isolate(&mut command, &home);
        command.env("COLUMNS", self.columns).stdin(Stdio::null());
        if self.mode != "args" {
            command.args(["--state-dir", "state"]);
        }
        if let Some(address) = address {
            let (port, tty) = address.split_once('\n').unwrap();
            assert!(port.parse::<u16>().unwrap() > 40000);
            command.args(["--status-port", port]);
            if tty != "-" {
                assert!(tty.starts_with("/dev/tty") || tty.starts_with("/dev/pts/"));
                command.stdin(File::open(tty).unwrap());
            }
        }
        let out = dir.join(format!("{side}.out"));
        let err = dir.join(format!("{side}.err"));
        if self.closed {
            let (read, write) = std::io::pipe().unwrap();
            drop(read);
            command.stdout(write);
        } else {
            command.stdout(File::create(&out).unwrap());
        }
        command.args(&self.args).stderr(File::create(&err).unwrap());
        agiw_posix_sys::start_new_session(&mut command).unwrap();
        let mut child = ChildGuard(command.spawn().unwrap());
        let pid = child.0.id();
        let timeout = Duration::from_secs(8);
        let mut deadline = Instant::now() + timeout;
        let mut sent = false;
        let code = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status.code().expect("normal exit");
            }
            if !sent
                && match self.mode {
                    "interrupt" => fs::read(&err)
                        .unwrap()
                        .ends_with(b"PIN shown on the other machine: "),
                    "cancel" => dir.join(format!("{side}.waiting")).exists(),
                    _ => false,
                }
            {
                agiw_posix_sys::kill(pid.try_into().unwrap(), agiw_posix_sys::SIGINT).unwrap();
                deadline = Instant::now() + timeout;
                sent = true;
            }
            poll(deadline, side, pid, self.mode);
        };
        File::create(dir.join(format!("{side}.done"))).unwrap();
        let mut files = Files::new();
        snapshot(&home, &home, &mut files);
        Outcome {
            code,
            stdout: if self.closed {
                Vec::new()
            } else {
                fs::read(out).unwrap()
            },
            stderr: fs::read(err).unwrap(),
            files,
        }
    }

    // agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
    fn compare(&self) -> Outcome {
        let dir = FixtureDir::new("agiw-program-");
        let root = &dir.0;
        let program = tool_checkout::program(BINARY, &[]);
        let mut fixture = None;
        let mut address = None;
        if !matches!(self.mode, "args" | "restore" | "damaged") {
            let mut command = python(self.mode);
            isolate(&mut command, root);
            let mut server = oracle_io::child::Process::spawn(&mut command);
            let deadline = Instant::now() + Duration::from_secs(6);
            let path = root.join("address");
            while !path.exists() {
                if server.child.0.try_wait().unwrap().is_some() {
                    server.fail("fixture exited before setup");
                }
                poll(deadline, "python fixture", server.child.0.id(), self.mode);
            }
            address = Some(fs::read_to_string(path).unwrap());
            fixture = Some(server);
        }
        let expected = self.run(root, "python", python("command"), address.as_deref());
        let actual = self.run(root, "rust", Command::new(program.path), address.as_deref());
        if let Some(mut server) = fixture {
            let deadline = Instant::now() + Duration::from_secs(6);
            while server.child.0.try_wait().unwrap().is_none() {
                poll(deadline, "python fixture", server.child.0.id(), self.mode);
            }
            server.check();
        }
        assert_eq!(actual, expected, "{:?} {:?}", self.mode, self.args);
        actual
    }
}

#[test]
// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn tilde_home_diagnostic() {
    suite_oracle::python_version::require_python();
    let home = FixtureDir::new("agiw-diagnostic-");
    for state in [&["--state-dir", "/fictional"][..], &[]] {
        let run = |mut command: Command| {
            isolate(&mut command, &home.0);
            command
                .env("HOME", "~example")
                .args(state)
                .args(["uninstall", "--yes"])
                .output()
                .unwrap()
        };
        let expected = run(python("command"));
        assert_eq!(expected.status.code(), Some(1));
        let actual = run(Command::new(BINARY));
        assert_eq!(actual.status.code(), expected.status.code(), "{actual:?}");
        assert_eq!(actual.stdout, expected.stdout);
        assert_eq!(actual.stderr, expected.stderr, "{actual:?} vs {expected:?}");
    }
}

#[test]
// agiw/cli.py: def build_parser()
fn help_and_usage() {
    for name in [
        "",
        "serve",
        "pair",
        "accept",
        "unpair",
        "peers",
        "status",
        "doctor",
        "service",
        "restore-identity",
        "uninstall",
    ] {
        let mut case = Case::new("args", &["--help"]);
        if !name.is_empty() {
            case.args.insert(0, name.into());
        }
        for width in ["80", "46"] {
            case.columns = width;
            assert_eq!(case.compare().code, 0);
        }
    }
    assert_eq!(Case::new("args", &["--version"]).compare().code, 0);
    for args in [
        &[][..],
        &["--state-dir"],
        &["--status-port", "bad"],
        &["other"],
        &["unpair"],
        &["pair"],
        &["service", "unknown"],
        &["serve", "--host", "unknown"],
        &["status", "--unknown"],
        &["uninstall", "--yes"],
    ] {
        assert_eq!(Case::new("args", args).compare().code, 2);
    }
    let mut raw = Case::new("args", &[]);
    raw.args.push(OsString::from_vec(vec![b'x', 0xfe]));
    assert_eq!(raw.compare().code, 2);
    let mut pipe = Case::new("args", &["--version"]);
    pipe.closed = true;
    assert_eq!(pipe.compare().code, 120);
}

#[test]
// agiw/cli.py: def build_parser()
fn fuzz_arguments() {
    let (mut rng, count) = corpus(32);
    let choices = [
        "-h",
        "--help",
        "--version",
        "--sta",
        "--state-dir",
        "--status-port",
        "--status-port=bad",
        "12",
        "--",
        "",
        "-3",
        "α",
        "bad command",
        "-x",
        "--v",
    ];
    for _ in 0..count {
        let mut case = Case::new("args", &[]);
        case.columns = rng.choice(&["0", "38", "80", "100", "invalid"]);
        for _ in 0..rng.below(9) {
            case.args.push((*rng.choice(&choices)).into());
        }
        case.compare();
    }
}

#[cfg(target_os = "macos")]
#[test]
// agiw/cli.py: def control(state_dir, port, method, path, body=None)
fn control_commands() {
    for (mode, args, code) in [
        ("status", &["status"][..], 0),
        ("peers", &["peers"], 0),
        ("peers", &["peers", "--json"], 0),
        ("unpair", &["unpair", "sample"], 0),
        ("pair", &["pair", "sample"], 0),
        ("accept", &["accept", "sample"], 0),
        ("wrong", &["unpair", "sample"], 1),
        ("missing", &["pair", "sample"], 1),
        ("eof", &["accept"], 1),
        ("interrupt", &["accept"], 130),
        ("cancel", &["status", "--json"], 130),
    ] {
        assert_eq!(Case::new(mode, args).compare().code, code);
    }
    let mut raw = Case::new("bytes", &["unpair"]);
    raw.args.push(OsString::from_vec(b"sample\xfe".to_vec()));
    assert_eq!(raw.compare().code, 0);
    let mut pipe = Case::new("peers", &["peers"]);
    pipe.closed = true;
    assert_eq!(pipe.compare().code, 120);
}

#[cfg(target_os = "macos")]
#[test]
// agiw/cli.py: def cmd_restore_identity(args, out)
fn restore_identity() {
    for (mode, code) in [("restore", 0), ("damaged", 1)] {
        assert_eq!(Case::new(mode, &["restore-identity"]).compare().code, code);
    }
}

#[cfg(target_os = "linux")]
#[test]
// agiw/cli.py: def main(argv=None, *, out=None, read_pin=None, runner=None, kind=None, home=None, env=None, probe=None)
fn unsupported_host() {
    assert_eq!(Case::new("args", &["restore-identity"]).compare().code, 2);
}
