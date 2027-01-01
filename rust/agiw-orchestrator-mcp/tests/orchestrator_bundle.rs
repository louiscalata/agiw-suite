mod fixture_dir;
mod program_file;
pub mod suite_oracle;

use agiw_orchestrator_mcp::fleet::{ROUTER_CONFIG, TOKEN_MINIMUM, WORKERS};
use agiw_orchestrator_mcp::json::{loads_with_message, Value};
use fixture_dir::FixtureDir;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use suite_oracle::oracle_io::{child::Process, python};

const WORKER: &str = WORKERS[2];
const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

// agiw/orchestrator_mcp.py: def run_stdio(orchestrator, input_stream, output_stream)
fn machine(command: &mut Command, home: &Path) -> Value {
    let mut process = Process::spawn(
        command
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", home)
            .current_dir(home)
            .args(["--stdio", "--no-auth", "--fleet-config", "fixture.json"])
            .args(["--free-pool-call", "absent", "--gh", "absent"]),
    );
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status","arguments":{"include_github":false}}}"#;
    writeln!(process.child.0.stdin.take().unwrap(), "{request}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while process.child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "status timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    process.check();
    let reply = std::io::read_to_string(process.child.0.stdout.take().unwrap()).unwrap();
    let response = loads_with_message(&reply).unwrap();
    let Some(Value::Array(content)) = response.get("result").and_then(|v| v.get("content")) else {
        panic!("missing tool result: {response:?}");
    };
    let status = loads_with_message(content[0].get("text").unwrap().as_str().unwrap()).unwrap();
    let Some(Value::Array(rows)) = status.get("machines") else {
        panic!("missing machines: {status:?}");
    };
    assert_eq!(rows.len(), 1);
    rows[0].clone()
}

// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn lanes(timeout: usize) -> String {
    format!(r#"{{"lanes":{{"{WORKER}":{{"job_timeout_s":{timeout}}}}}}}"#)
}

struct App {
    home: FixtureDir,
    program: PathBuf,
    router: PathBuf,
}

impl App {
    // agiw/orchestrator_mcp.py: def main(argv=None)
    fn new(enclosed: bool) -> Self {
        let home = FixtureDir::new("agiw-app-");
        let root = &home.0;
        if enclosed {
            for marker in ["bundle_nisi.py", "pyproject.toml"] {
                fs::copy(Path::new(REPO).join(marker), root.join(marker)).unwrap();
            }
            fs::create_dir(root.join("preview-pilot")).unwrap();
            fs::write(root.join(ROUTER_CONFIG), lanes(1201)).unwrap();
        }
        let contents = root.join("build/Name.app/Contents");
        let program = contents.join("MacOS/agiw-orchestrator");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        program_file::copy_program(env!("CARGO_BIN_EXE_agiw-orchestrator"), &program).unwrap();
        let router = contents.join("Resources").join(ROUTER_CONFIG);
        fs::create_dir_all(router.parent().unwrap()).unwrap();
        let invalid = root.join("invalid-utf8");
        fs::write(&invalid, [0xff; TOKEN_MINIMUM]).unwrap();
        fs::set_permissions(invalid, fs::Permissions::from_mode(0o600)).unwrap();
        let worker = r#"{"url":"http://127.0.0.1:49152","token_file":"invalid-utf8"}"#;
        fs::write(
            root.join("fixture.json"),
            format!(r#"{{"workers":{{"{WORKER}":{worker}}}}}"#),
        )
        .unwrap();
        Self {
            home,
            program,
            router,
        }
    }

    // agiw/orchestrator_mcp.py: def _machines(self)
    fn check(&self, expected_router: &Path, error: Option<&str>) {
        let mut oracle = Command::new(python());
        oracle
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("orchestrator_bundle.pyfragment"),
                REPO,
            ])
            .arg(expected_router);
        let expected = machine(&mut oracle, &self.home.0);
        assert_eq!(expected.get("error").and_then(Value::as_str), error);
        if error.is_none() {
            assert_eq!(expected.get("worker").and_then(Value::as_str), Some(WORKER));
            assert_eq!(expected.get("reachable"), Some(&Value::Bool(false)));
        }
        assert_eq!(
            machine(&mut Command::new(&self.program), &self.home.0),
            expected
        );
    }

    // agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
    fn check_compiled(&self) {
        let copy = self.home.0.join("compiled.json");
        fs::write(
            &copy,
            include_bytes!("../../../preview-pilot/fleet-workers.json"),
        )
        .unwrap();
        self.check(&copy, None);
    }
}

#[test]
// agiw/orchestrator_mcp.py: def _machines(self)
fn enclosing_checkout_cannot_change_defaults() {
    let app = App::new(true);
    app.check_compiled();
    fs::remove_dir_all(app.program.parent().unwrap().join("../Resources")).unwrap();
    app.check_compiled();
}

#[test]
// agiw/orchestrator_mcp.py: def _machines(self)
fn detached_app_uses_compiled_defaults() {
    App::new(false).check_compiled();
}

#[test]
// agiw/orchestrator_mcp.py: def _machines(self)
fn launch_symlink_uses_resolved_app() {
    let mut app = App::new(true);
    let link = app.home.0.join("launcher");
    symlink(&app.program, &link).unwrap();
    app.program = link;
    app.check_compiled();
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn own_lane_file_wins_without_markers() {
    let app = App::new(true);
    fs::write(&app.router, lanes(45)).unwrap();
    app.check(&app.router, None);
    let (mut rng, cases) = suite_oracle::corpus(4);
    for _ in 0..cases {
        let timeout = rng.below(2401);
        fs::write(&app.router, lanes(timeout)).unwrap();
        app.check(
            &app.router,
            (!(1..=1200).contains(&timeout)).then_some("REFUSEDERROR"),
        );
    }
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn damaged_resource_reports_configuration_error() {
    let app = App::new(false);
    fs::write(&app.router, "{").unwrap();
    app.check(&app.router, Some("JSONDECODEERROR"));
    fs::write(&app.router, lanes(0)).unwrap();
    app.check(&app.router, Some("REFUSEDERROR"));
    fs::write(&app.router, r#"{"lanes":[]}"#).unwrap();
    app.check(&app.router, Some("REFUSEDERROR"));
    fs::write(&app.router, [0xff]).unwrap();
    app.check(&app.router, Some("UNICODEDECODEERROR"));
    fs::remove_file(&app.router).unwrap();
    fs::create_dir(&app.router).unwrap();
    app.check(&app.router, Some("ISADIRECTORYERROR"));
    fs::remove_dir(&app.router).unwrap();
    symlink("missing", &app.router).unwrap();
    app.check(&app.router, Some("FILENOTFOUNDERROR"));
}

#[test]
// agiw/fleet_local_pilot.py: def lane_defaults(worker_id, path=None)
fn resource_link_cannot_import_enclosing_defaults() {
    let app = App::new(true);
    let outer = app.home.0.join(ROUTER_CONFIG);
    fs::write(&outer, lanes(45)).unwrap();
    symlink(&outer, &app.router).unwrap();
    let row = machine(&mut Command::new(&app.program), &app.home.0);
    assert_eq!(row.get("error").and_then(Value::as_str), Some("VALUEERROR"));
}
