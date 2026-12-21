mod fixture_dir;
pub mod fuzz_support;
mod oracle_batch;

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::orchestrator::{tool_error, Config, Orchestrator};
use agiw_orchestrator_mcp::urandom;
use agiw_orchestrator_mcp::{fleet_jev_task, fleet_repo_patch};
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

// CPython 3.13, Modules/posixmodule.c: os_open_impl
fn exhaust_descriptors() -> Vec<File> {
    let mut files = Vec::new();
    loop {
        match File::open("/dev/null") {
            Ok(file) => files.push(file),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(24));
                break;
            }
        }
        assert!(files.len() < 64);
    }
    files
}

// CPython 3.13, Modules/posixmodule.c: os_urandom_impl
fn check_exhausted() {
    let _files = exhaust_descriptors();
    for line in std::io::stdin().lines() {
        let expected = line.expect("Python result");
        let count = expected.split_once(' ').unwrap().0.parse().unwrap();
        let data = urandom::bytes(count);
        let text = urandom::token_hex(count);
        assert!(text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(format!("{count} {} {}", data.len(), text.len()), expected);
    }
}

#[test]
// CPython 3.13, Python/bootstrap_hash.c: _PyOS_URandom
fn random_bytes_at_descriptor_limit() {
    const CHILD: &str = "AGIW_URANDOM_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return check_exhausted();
    }
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x1294, |v| v.parse().expect("seed"));
    let cases = std::env::var("AGIW_FUZZ_CASES").map_or(32_usize, |v| v.parse().expect("cases"));
    let mut rng = fuzz_support::XorShift64Star::new(seed);
    let sizes: String = [1, 0, 32, 255, 256, 257, 512, 65537]
        .into_iter()
        .chain((0..cases).map(|_| rng.below(4097)))
        .map(|size| format!("{size}\n"))
        .collect();
    let python = oracle_batch::python();
    let args = ["-I", "-B", "-c", include_str!("urandom.pyfragment")];
    let expected = oracle_batch::run(Command::new(&python).env_clear().args(args), &sizes);
    assert_eq!(expected.lines().count(), sizes.lines().count());
    let output = oracle_batch::run(
        Command::new(python)
            .env_clear()
            .args(args)
            .env(CHILD, "1")
            .arg(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ]),
        &expected,
    );
    assert!(output.contains("test result: ok. 1 passed;"), "{output}");
}

const TEMP_CHILD: &str = "AGIW_TEMPFILE_CHILD";

// CPython 3.13, Lib/tempfile.py: def _gettempdir()
fn compare_tempdir(root: &Path, candidates: [&str; 3], exhaust: bool) {
    let command = |script: &str| {
        let mut cmd = Command::new(oracle_batch::python());
        cmd.env_clear()
            .current_dir(root)
            .envs(["TMPDIR", "TEMP", "TMP"].into_iter().zip(candidates))
            .args(["-I", "-B", "-c", script]);
        cmd
    };
    let mut oracle = command(include_str!("tempfile.pyfragment"));
    if exhaust {
        oracle.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    }
    let expected = oracle_batch::run(&mut oracle, "");
    let output = oracle_batch::run(
        command(include_str!("urandom.pyfragment"))
            .env(TEMP_CHILD, "1")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ]),
        &expected,
    );
    assert!(output.contains("test result: ok. 1 passed;"), "{output}");
}

#[test]
// CPython 3.13, Lib/tempfile.py: def _get_default_tempdir(dirlist=None)
fn tempdir_candidates_match_python() {
    if std::env::var_os(TEMP_CHILD).is_some() {
        let expected = std::io::stdin().lines().next().unwrap().unwrap();
        let chosen = urandom::gettempdir().unwrap();
        assert_eq!(chosen.as_os_str(), expected.as_str());
        return;
    }
    let root = &fixture_dir::FixtureDir::new("agiw-tempdirs-").0;
    for dir in ["blocked", "first", "second", "third"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::set_permissions(root.join("blocked"), fs::Permissions::from_mode(0o500)).unwrap();
    fs::write(root.join("file"), []).unwrap();
    for candidates in [
        ["missing", "second", "third"],
        ["file", "second", "third"],
        ["blocked", "second", "third"],
        ["first", "second", "third"],
        ["", "blocked", "third"],
        ["missing", "file", "first/../third"],
        [".", "second", "third"],
    ] {
        compare_tempdir(root, candidates, false);
    }
    for dir in ["blocked", "first", "second", "third"] {
        assert_eq!(fs::read_dir(root.join(dir)).unwrap().count(), 0);
    }
}

#[test]
// agiw/orchestrator_mcp.py: def call_tool(self, name, arguments)
fn no_usable_tempdir_and_cached_mkdir_errors_match_python() {
    if std::env::var_os(TEMP_CHILD).is_none() {
        let root = &fixture_dir::FixtureDir::new("agiw-temp-errors-").0;
        fs::create_dir(root.join("chosen")).unwrap();
        fs::write(root.join("fixture.py"), []).unwrap();
        compare_tempdir(
            root,
            [root.join("chosen").to_str().unwrap(), "/can't", ""],
            true,
        );
        return;
    }
    let root = std::env::current_dir().unwrap();
    let server = Orchestrator::new(
        &root,
        Config {
            root: root.clone(),
            free_pool_call: Some(root.join("fixture.py").to_str().unwrap().into()),
            fleet_configs: vec![],
            gh: "absent".into(),
            repos: vec![],
        },
    );
    let oracle = std::io::read_to_string(std::io::stdin()).unwrap();
    let mut expected = oracle.lines();
    let check = |lines: &mut std::str::Lines<'_>, code: &str| {
        for (name, args) in [
            (
                "status",
                Value::object(vec![("include_github", Value::Bool(false))]),
            ),
            (
                "plan",
                Value::object(vec![
                    ("request", Value::string("test")),
                    ("project", Value::string("nisi")),
                ]),
            ),
        ] {
            assert_eq!(lines.next(), Some(code), "{name}");
            assert_eq!(server.call_tool(name, &args), tool_error(code), "{name}");
        }
    };
    let files = exhaust_descriptors();
    let error = urandom::gettempdir().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(error.to_string(), expected.next().unwrap());
    check(&mut expected, "FILENOTFOUNDERROR");
    drop(files);
    let chosen = urandom::gettempdir().unwrap();
    assert_eq!(chosen.as_os_str(), expected.next().unwrap());
    fs::set_permissions(root.join("chosen"), fs::Permissions::from_mode(0o500)).unwrap();
    check(&mut expected, "PERMISSIONERROR");
    assert!(!server.receipt_path().exists());
    let mut fail = |_: fleet_jev_task::Invocation<'_>| panic!("analyzer should not run");
    let mut pair = fleet_jev_task::make_analyzers(
        Some(&"fixture.py".into()),
        &Value::Null,
        "python3",
        const { &Value::Null },
        false,
        &mut fail,
    );
    assert_eq!(pair.pre("sample").unwrap_err(), expected.next().unwrap());
    let analysis = fleet_repo_patch::analyze(
        Some(&mut |text| pair.post(text)),
        &"sample".into(),
        "post",
        "verdict",
    );
    assert_eq!(
        analysis.get("errorCode").and_then(Value::as_str),
        expected.next()
    );
}
