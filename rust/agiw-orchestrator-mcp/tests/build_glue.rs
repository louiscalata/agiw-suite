#[path = "build_glue/manifest.rs"]
mod manifest_cases;
pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::urandom::mkdtemp;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io, python_version, Cleanup, XorShift64Star};

const WAIT: Duration = Duration::from_secs(10);
const HOSTS: &str = "AGIW_SHARE_HOSTS";
const USER: &str = "AGIW_SHARE_USERNAME";
const DATA: &str = "AGIW_ECI_TUNING_DATASET_DIR";

#[derive(Debug, PartialEq)]
struct Entry {
    mode: u32,
    links: u64,
    bytes: Vec<u8>,
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn tree(root: &Path) -> BTreeMap<PathBuf, Entry> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for child in fs::read_dir(directory).unwrap() {
            let path = child.unwrap().path();
            let info = path.symlink_metadata().unwrap();
            let bytes = if info.is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec()
            } else if info.is_file() {
                fs::read(&path).unwrap()
            } else {
                if info.is_dir() {
                    pending.push(path.clone());
                }
                Vec::new()
            };
            let entry = Entry {
                mode: info.mode(),
                links: if info.is_file() { info.nlink() } else { 0 },
                bytes,
            };
            entries.insert(path.strip_prefix(root).unwrap().to_owned(), entry);
        }
    }
    entries
}

// CPython 3.13, Lib/subprocess.py: def wait(self, timeout=None)
fn wait(child: &mut ChildGuard) -> ExitStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "build glue comparison timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// CPython 3.13, Lib/subprocess.py: def communicate(self, input=None, timeout=None)
fn oracle(command: &mut Command) -> Value {
    let mut process = oracle_io::child::Process::spawn(command);
    drop(process.child.0.stdin.take());
    wait(&mut process.child);
    process.check();
    let mut text = String::new();
    process
        .child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    let Parsed::Value(value) = json::loads(&text, json::LOADS) else {
        panic!("bad oracle reply {text:?}");
    };
    value
}

// login-agent.sh: PY, tempfile.mkstemp(prefix, dir)
fn normalize_temp_error(reply: &mut Value, home: &Path) {
    let Value::Array(fields) = reply else {
        panic!("expected an exit record");
    };
    let message = fields[2].as_str().unwrap();
    let directory = home.canonicalize().unwrap();
    let (start, relative) = message.split_once(directory.to_str().unwrap()).unwrap();
    let (parent, tail) = relative.split_once(".inference-monitor-login.").unwrap();
    let (suffix, end) = tail.split_once('\'').unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
    fields[2] = Value::string(format!(
        "{start}<home>{parent}.inference-monitor-login.<suffix>'{end}"
    ));
}

// CPython 3.13, Lib/subprocess.py: def run(*popenargs, input=None, capture_output=False, timeout=None, check=False, **kwargs)
fn check(block: &str, case: &str, args: &[&str], environment: &[(&str, &str)]) {
    let temp = Cleanup(mkdtemp("agiw-build-glue-").expect("mkdtemp"));
    let python = temp.0.join("python");
    let rust = temp.0.join("rust");
    fs::create_dir(&python).unwrap();
    fs::create_dir(&rust).unwrap();
    let variables = |home: &Path| {
        let mut env = vec![
            (OsString::from("HOME"), home.as_os_str().to_owned()),
            (OsString::from("TMPDIR"), home.as_os_str().to_owned()),
            (
                OsString::from("XDG_CONFIG_HOME"),
                home.join("config").into_os_string(),
            ),
        ];
        env.extend(
            environment
                .iter()
                .map(|&(k, v)| (OsString::from(k), OsString::from(v))),
        );
        env
    };
    let mut expected = oracle(
        Command::new(oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                concat!(
                    include_str!("build_glue/limit.pyfragment"),
                    "\n",
                    include_str!("build_glue/manifest.pyfragment"),
                    "\n",
                    include_str!("build_glue.pyfragment")
                ),
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                python_version::REQUIRED,
            ])
            .arg(&rust)
            .args([block, case])
            .args(args)
            .env_clear()
            .envs(variables(&python))
            .current_dir(&python),
    );
    let _held = (case == "busy").then(|| {
        let lock = File::options()
            .read(true)
            .append(true)
            .open(rust.join(".local/state/inference-monitor/app.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        lock
    });
    let previous = (case == "identical").then(|| rust.join(args[1]).metadata().unwrap().ino());
    let stdout = temp.0.join("stdout");
    let stderr = temp.0.join("stderr");
    let denied = case
        .starts_with("source/rust")
        .then(|| manifest_cases::Restore::deny(rust.join(case)));
    let binary = env!("CARGO_BIN_EXE_agiw-build-glue");
    let mut command = if case == "short-write" {
        let mut python = Command::new(oracle_io::python());
        python.args([
            "-I",
            "-B",
            "-c",
            include_str!("build_glue/limit.pyfragment"),
            case,
            binary,
        ]);
        python
    } else {
        Command::new(binary)
    };
    let mut child = ChildGuard(
        command
            .arg(block)
            .args(args)
            .env_clear()
            .envs(variables(&rust))
            .current_dir(&rust)
            .stdin(Stdio::null())
            .stdout(File::create_new(&stdout).unwrap())
            .stderr(File::create_new(&stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let code = wait(&mut child).code().expect("normal exit");
    if denied.is_some() {
        drop(denied);
        assert_eq!(code, 1, "unreadable {case} must prevent a manifest");
        assert!(!rust.join(args[0]).try_exists().unwrap());
        assert!(!python.join(args[0]).try_exists().unwrap());
        let error = fs::read_to_string(&stderr).unwrap();
        assert!(error.contains(&format!("'{case}'")), "{error}");
    }
    if case == "short-write" {
        assert_eq!(code, 1);
        assert_eq!(fs::metadata(rust.join(args[0])).unwrap().len(), 512);
    }
    let mut got = Value::Array(vec![
        Value::integer(code.into()),
        Value::string(fs::read_to_string(stdout).unwrap()),
        Value::string(fs::read_to_string(stderr).unwrap()),
    ]);
    if case == "temp-error" {
        normalize_temp_error(&mut expected, &python);
        normalize_temp_error(&mut got, &rust);
    }
    assert_eq!(got, expected, "{block} {case} {args:?} {environment:?}");
    if case == "arity" {
        assert_eq!(code, i32::from(args.len() < 19));
    }
    assert_eq!(tree(&rust), tree(&python), "{block} {case} {args:?}");
    if let Some(ino) = previous {
        assert_eq!(rust.join(args[1]).metadata().unwrap().ino(), ino);
    }
}

// CPython 3.13, Lib/random.py: def choice(self, seq)
fn odd(rng: &mut XorShift64Star) -> String {
    let mut text = String::from("item-");
    for _ in 0..rng.below(20) {
        text.push_str(rng.choice(&[
            "π", "🎨", "\"", "'", " ", "&", "<", ">", "Z", "\r\n", "\t", "-", ".", "\\",
        ]));
    }
    text
}

#[test]
// build.sh and package-release.sh: PYFREEZE, freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn freeze_blocks() {
    for block in ["build-freeze", "release-freeze"] {
        let freeze = |case, names: &[&str]| {
            let mut args = vec!["source", "frozen"];
            args.extend_from_slice(names);
            check(block, case, &args, &[]);
        };
        freeze(
            "good",
            &[
                "sub",
                "plain",
                "a & 'q'\nπ",
                "--help",
                "plain",
                "vendor/nisi",
            ],
        );
        freeze("good", &["freeze_build_inputs.py", "empty", "./sub//run"]);
        freeze("good", &[]);
        freeze("helper-empty", &[]);
        freeze("helper-comments", &["absent"]);
        for name in [
            "",
            ".",
            "..",
            "sub/../plain",
            "/absolute",
            "absent",
            "link",
            "alias/run",
            "plain/run",
        ] {
            freeze("bad-input", &["plain", name]);
        }
        for case in [
            "helper-missing",
            "helper-link",
            "helper-pipe",
            "helper-dir",
            "existing",
        ] {
            freeze(case, &["plain"]);
        }
        freeze("pipe", &["pipe"]);
        for case in ["extra", "no-manifest", "bad-json", "bad-type", "no-files"] {
            freeze(case, &["vendor/nisi"]);
        }
        for args in [
            &[][..],
            &["source"],
            &["linked", "frozen"],
            &["absent", "frozen"],
            &["source/plain", "frozen"],
        ] {
            check(block, "root", args, &[]);
        }
    }
}

#[test]
// build.sh: PY, fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
fn locked_app_replacement() {
    for case in [
        "new", "replace", "file", "link", "dangling", "busy", "missing",
    ] {
        check("build-install", case, &["stage", "./App & π.app"], &[]);
    }
    for args in [
        &["stage"][..],
        &["stage", "missing/app"],
        &["stage", "dest", "extra"],
    ] {
        check("build-install", "new", args, &[]);
    }
}

// package-release.sh: PY, json.dumps(record, indent=2, sort_keys=True)
fn manifest_args<'a>(dirty: &'a str, version: &'a str, server: &'a str) -> Vec<&'a str> {
    vec![
        "result",
        "source",
        "revision",
        dirty,
        "script",
        version,
        "15",
        "bundle",
        "arm64",
        "Xcode\nBuild version \"test\"",
        "sdk",
        "swiftc",
        "cargo \"test\"",
        "rustc\nversion π",
        "mcp-sha256",
        "dmg",
        "install",
        server,
        "./App & π.app//",
    ]
}

// package-release.sh: PY, json.dumps(record, indent=2, sort_keys=True)
fn manifest(case: &str, dirty: &str, version: &str, names: &[&str]) {
    let mut args = manifest_args(dirty, version, "python");
    args.extend_from_slice(names);
    check("release-manifest", case, &args, &[]);
}

#[test]
// package-release.sh: PY, hashlib.sha256((frozen / name).read_bytes()).hexdigest()
fn release_manifest() {
    manifest("new", "0", "1.2.3", &[]);
    manifest(
        "output-link",
        "1",
        "🎨",
        &[
            "sub/run",
            "plain",
            "empty",
            "a & 'q'\nπ",
            "link",
            "./plain",
            "plain",
            "--help",
        ],
    );
    manifest("output-dir", "true", "", &["plain"]);
    for name in ["absent", "sub", "plain/run", "sub/missing", ""] {
        manifest("output-file", "1", "test", &["plain", name]);
    }
    check("release-manifest", "short", &["result", "source"], &[]);
    check("release-manifest", "short", &["arg"; 16], &[]);
}

#[test]
// login-agent.sh: PY, plistlib.dumps(config, sort_keys=True)
fn login_plist() {
    let args = ["./A//B & <π>\r\n'🎨'", "agent.plist", "./log//a<&>\rdir/"];
    for case in [
        "new",
        "identical",
        "different",
        "link",
        "dangling",
        "directory",
        "pipe",
        "hardlink",
    ] {
        check("login-agent", case, &args, &[]);
    }
    for env in [
        &[(HOSTS, ""), (USER, "")][..],
        &[(HOSTS, "a&b"), (USER, "x<y>\r\n\"")],
        &[(HOSTS, " "), (USER, "\t"), (DATA, "/sample//folder/./")],
        &[(DATA, "//folder <π> & \"")],
        &[(HOSTS, "x")],
        &[(USER, "x")],
        &[(USER, "x"), (HOSTS, ""), (DATA, ".")],
        &[(DATA, "")],
        &[(DATA, "~/relative")],
        &[(DATA, "./relative")],
        &[(DATA, "/invalid\u{7}")],
    ] {
        check("login-agent", "new", &args, env);
    }
    for args in [
        &[][..],
        &["binary", "agent.plist", "state", "extra"],
        &["bad\u{1}", "agent.plist", "state"],
        &["", "agent.plist", ""],
    ] {
        check("login-agent", "new", args, &[]);
    }
    for destination in ["missing/agent.plist", "missing/../agent.plist"] {
        check(
            "login-agent",
            "temp-error",
            &["binary", destination, "state"],
            &[],
        );
    }
}

#[test]
// build.sh and package-release.sh: PYFREEZE, freeze_build_inputs.py: def open_input(name)
fn seeded_arguments() {
    let (mut rng, count) = corpus(40);
    for _ in 0..count {
        let name = odd(&mut rng);
        match rng.below(5) {
            0 | 1 => check(
                rng.choice(&["build-freeze", "release-freeze"]),
                "odd",
                &["source", "frozen", "plain", &name],
                &[],
            ),
            2 => manifest(
                "odd",
                rng.choice(&["0", "1", "yes"]),
                &odd(&mut rng),
                &["empty", &name],
            ),
            3 => check("build-install", "new", &["stage", &name], &[]),
            _ => check(
                "login-agent",
                "new",
                &[&name, "agent.plist", &odd(&mut rng)],
                &[(USER, &name), (HOSTS, &odd(&mut rng))],
            ),
        }
    }
}
