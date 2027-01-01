use crate::fuzz_support::{soup, XorShift64Star};
use crate::{compare, Temp};
use agiw_orchestrator_mcp::json::{self, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::model_control::{
    capability, clean_output, find_lms, journal::Identity, run_cli, Cli, Operation, Outcome,
};
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const ORACLE: &str = r#"
import json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import model_control as m

def call(fn, *args, **kwargs):
    try:
        return {"ok": fn(*args, **kwargs)}
    except Exception as e:
        return {"raised": type(e).__name__.upper(), "message": str(e), "status": getattr(e, "status", None)}

original = m._find_lms
def lookup():
    path = original()
    if mode == "at_spawn":
        operation.cancel()
    return path

root = Path(sys.argv[2])
os.environ.clear()
os.environ["TMPDIR"] = str(root)
for line in sys.stdin:
    kind, *args = json.loads(line)
    if kind == "find":
        os.environ["HOME"] = str(root / args[0])
        result = [call(m._find_lms), m.capability()]
    elif kind == "clean":
        result = m._clean_output(args[0].encode("latin1"))
    else:
        action, model, mode = args
        os.environ["HOME"] = str(root / (mode if mode in ("absent", "broken") else "mock"))
        operation = None if mode == "standalone" else m._Operation("fixture")
        if mode == "cancelled":
            operation.cancel()
        m._find_lms = lookup
        m.LOAD_TIMEOUT = m.UNLOAD_TIMEOUT = 0.08 if mode == "timeout" else 4
        try:
            result = call(m._run_cli, action, model, operation=operation)
        finally:
            if operation is not None and operation.process is not None:
                operation.process.wait(timeout=3)
        if operation is not None:
            assert operation.process is None and not operation.cleanup_failed
            assert operation.attempted == (mode not in ("cancelled", "at_spawn", "absent", "broken"))
    print(json.dumps(result, separators=(",", ":"), sort_keys=True))
"#;

const MOCK: &str = r#"#!/bin/sh
if read -r line; then exit 81; fi
case "$2" in
    pass) exit 0 ;;
    empty) exit 5 ;;
    limit) printf '%65536s' x; exit 8 ;;
    overflow) printf '%65537s' x; exec /bin/sleep 2 ;;
    open) exec /bin/sleep 2 ;;
    closed) exec 1>&- 2>&-; exec /bin/sleep 2 ;;
    *) printf '\033[31m %s \033[0m\t' "$#"; printf '<%s>' "$@" >&2; exit 7 ;;
esac
"#;

// model_control.py: def _clean_output(data)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0xCE17_5492, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// model_control.py: def _run_cli(action, model_id, *, operation=None)
fn answer(outcome: Outcome<Value>) -> Value {
    match outcome {
        Ok(value) => Value::object(vec![("ok", value)]),
        Err(e) => Value::object(vec![
            ("raised", Value::string(e.code())),
            ("message", Value::string(e.message)),
            (
                "status",
                e.status.map_or(Value::Null, |n| Value::integer(n.into())),
            ),
        ]),
    }
}

// model_control.py: def _run_cli(action, model_id, *, operation=None)
fn verify(root: &Path, cases: Vec<(Value, Value)>) {
    let mut input = String::new();
    let mut expected = String::new();
    for (request, response) in cases {
        writeln!(input, "{}", json::dumps(&request, DUMPS_COMPACT_SORTED)).unwrap();
        writeln!(expected, "{}", json::dumps(&response, DUMPS_COMPACT_SORTED)).unwrap();
    }
    compare(ORACLE, root, &input, &expected);
}

// model_control.py: def _find_lms()
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

// model_control.py: def _find_lms()
pub(super) fn install_mock(home: &Path, script: &str) -> PathBuf {
    let root = home.join(".lmstudio");
    let bin = root.join("bin");
    let exe = bin.join("lms");
    fs::create_dir_all(&bin).unwrap();
    fs::write(&exe, script).unwrap();
    for path in [&root, &bin, &exe] {
        chmod(path, 0o700);
    }
    exe
}

#[test]
// model_control.py: def _find_lms()
fn find_lms_and_capability() {
    let (mut rng, count) = corpus();
    let root = Temp::new();
    let mut cases = Vec::new();
    let fixed = [
        "ok",
        "absent",
        "missing-bin",
        "missing-file",
        "not-executable",
        "file-write",
        "bin-write",
        "root-write",
        "hardlink",
        "file-link",
        "bin-link",
        "root-link",
        "directory",
    ];
    for index in 0..(fixed.len() + count) {
        let name = index.to_string();
        let home = root.0.join(&name);
        let exe = install_mock(&home, MOCK);
        let bin = exe.parent().unwrap();
        let dir = bin.parent().unwrap();
        let other = home.join("other");
        match fixed.get(index).copied() {
            Some("ok") => (),
            Some("absent") => fs::remove_dir_all(dir).unwrap(),
            Some("missing-bin") => fs::remove_dir_all(bin).unwrap(),
            Some("missing-file") => fs::remove_file(&exe).unwrap(),
            Some("not-executable") => chmod(&exe, 0o600),
            Some("file-write") => chmod(&exe, 0o702),
            Some("bin-write") => chmod(bin, 0o720),
            Some("root-write") => chmod(dir, 0o702),
            Some("hardlink") => fs::hard_link(&exe, other).unwrap(),
            Some("directory") => {
                fs::remove_file(&exe).unwrap();
                fs::create_dir(&exe).unwrap();
            }
            Some(kind) => {
                let path = match kind {
                    "file-link" => exe.as_path(),
                    "bin-link" => bin,
                    "root-link" => dir,
                    _ => unreachable!(),
                };
                fs::rename(path, &other).unwrap();
                symlink(other, path).unwrap();
            }
            None => {
                let path = *rng.choice(&[dir, bin, exe.as_path()]);
                let mode = if path == exe {
                    rng.below(512) as u32
                } else {
                    0o700 | rng.below(64) as u32
                };
                chmod(path, mode);
            }
        }
        let found = find_lms(&home).map(|path| Value::string(path.to_str().unwrap()));
        cases.push((
            Value::Array(vec![Value::string("find"), Value::string(name)]),
            Value::Array(vec![answer(found), capability(&home)]),
        ));
    }
    verify(&root.0, cases);
}

#[test]
// model_control.py: def _clean_output(data)
fn clean_output_parity() {
    let (mut rng, count) = corpus();
    let root = Temp::new();
    let mut cases = Vec::new();
    let mut add = |bytes: &[u8]| {
        cases.push((
            Value::Array(vec![
                Value::string("clean"),
                Value::String(bytes.iter().copied().map(char::from).collect()),
            ]),
            Value::string(clean_output(bytes)),
        ));
    };
    for bytes in [
        b"".as_slice(),
        b"\x1b[;33mabc\x1b[m",
        b"\x1b[45\x1b[12Kxy",
        b"\xf0\x80\xff\xfe",
        b"\x00\t\r\n  x\x1c y \x0b",
        b"abc\x1b[?25l",
        &vec![b'a'; 501],
        "😀".repeat(501).as_bytes(),
    ] {
        add(bytes);
    }
    for _ in 0..count {
        let mut bytes = soup(&mut rng, 28).into_bytes();
        bytes.extend((0..rng.below(60)).map(|_| rng.next_u64() as u8));
        bytes.extend(format!("\x1b[{};{}m  ", rng.below(256), rng.below(256)).as_bytes());
        bytes.extend(soup(&mut rng, 28).as_bytes());
        add(&bytes);
    }
    verify(&root.0, cases);
}

#[test]
fn failed_cli_stops_detached_writer() {
    let root = Temp::new();
    install_mock(
        &root.0,
        "#!/bin/sh\n(/bin/sleep .3; touch done) >/dev/null 2>&1 &\nexit 7\n",
    );
    let home = root.0.clone();
    let cli = Cli::new(home.clone(), move |exe| {
        let mut command = Command::new(exe);
        command.current_dir(&home);
        command
    });
    let error = run_cli(&cli, "unload", "fixture", None).unwrap_err();
    assert_eq!(error.status, Some(502));
    std::thread::sleep(Duration::from_millis(600));
    assert!(!root.0.join("done").exists());
}

#[test]
// model_control.py: def _run_cli(action, model_id, *, operation=None)
fn run_cli_parity() {
    let root = Temp::new();
    install_mock(&root.0.join("mock"), MOCK);
    install_mock(
        &root.0.join("broken"),
        &format!("#!{}/not-an-interpreter\n", root.0.display()),
    );
    let mut cases = Vec::new();
    for (action, model, mode) in [
        ("load", "pass", "normal"),
        ("unload", "pass", "standalone"),
        ("load", "publisher/model", "normal"),
        ("unload", "publisher/model", "normal"),
        ("load", "model with spaces", "standalone"),
        ("load", "bad\0name", "standalone"),
        ("unload", "empty", "normal"),
        ("load", "limit", "normal"),
        ("unload", "overflow", "normal"),
        ("load", "open", "timeout"),
        ("unload", "closed", "timeout"),
        ("unload", "pass", "cancelled"),
        ("load", "pass", "at_spawn"),
        ("load", "pass", "absent"),
        ("unload", "pass", "broken"),
    ] {
        let home = root.0.join(if matches!(mode, "absent" | "broken") {
            mode
        } else {
            "mock"
        });
        let operation = Arc::new(Operation::new(Identity {
            operation_id: "fixture",
            action,
            model_id: model,
            model_key: model,
        }));
        if mode == "cancelled" {
            operation.cancel();
        }
        let cancel = Arc::clone(&operation);
        let mut cli = Cli::new(home.clone(), move |exe| {
            assert_eq!(exe, home.join(".lmstudio/bin/lms"));
            if mode == "at_spawn" {
                cancel.cancel();
            }
            let mut command = Command::new(exe);
            command
                .env_clear()
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .current_dir(&home);
            command
        });
        let timeout = if mode == "timeout" {
            Duration::from_millis(80)
        } else {
            Duration::from_secs(4)
        };
        cli.load_timeout = timeout;
        cli.unload_timeout = timeout;
        let op = (mode != "standalone").then_some(operation.as_ref());
        let outcome = run_cli(&cli, action, model, op);
        cases.push((
            Value::Array(["run", action, model, mode].map(Value::string).into()),
            answer(outcome.map(|()| Value::Null)),
        ));
    }
    verify(&root.0, cases);
}
