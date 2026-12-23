mod fixture_dir;
pub mod suite_oracle;

use agiw_orchestrator_mcp::cli::EXIT_FAILED;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::service::ServiceManager;
use agiw_orchestrator_mcp::service_python::resolve;
use fixture_dir::FixtureDir;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use suite_oracle::{corpus, oracle_io};

// agiw/service.py: def _default_python(self)
fn oracle(home: &Path) -> oracle_io::Oracle {
    oracle_io::Oracle::new(
        Command::new(oracle_io::python())
            .args([
                "-I",
                "-B",
                "-c",
                include_str!("service_python.pyfragment"),
                concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
            ])
            .arg(home)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("PATH", home.join("bin"))
            .current_dir(home),
    )
}

// agiw/service.py: def _render_launchd(self)
fn rendered(oracle: &mut oracle_io::Oracle, python: &Path) -> String {
    let input = Value::string(python.to_str().unwrap());
    let response = oracle.ask(&json::dumps(&input, json::DUMPS_COMPACT));
    let Parsed::Value(value) = json::loads(&response, json::LOADS) else {
        panic!("expected plist");
    };
    value.as_str().unwrap().to_owned()
}

// agiw/service.py: def _default_python(self)
fn executable(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

// agiw/service.py: def _default_python(self)
fn package(site: &Path) {
    fs::create_dir_all(site.join("agiw")).unwrap();
    for name in [
        "__init__",
        "__main__",
        "cli",
        "contract",
        "doctor",
        "redact",
        "service",
        "state_lock",
    ] {
        fs::write(site.join(format!("agiw/{name}.py")), "pass\n").unwrap();
    }
    for name in ["peer_link.py", "machine_state.py"] {
        fs::write(site.join(name), "pass\n").unwrap();
    }
}

// agiw/service.py: def _default_python(self)
fn venv(home: &Path, name: &str) -> PathBuf {
    let prefix = home.join(name);
    let python = prefix.join("bin/python3");
    let base = home.join("base/bin/python3.13");
    executable(&base, "fixture");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    symlink(&base, &python).unwrap();
    let cfg = prefix.join("pyvenv.cfg");
    fs::write(&cfg, "version = 3.13.1\n").unwrap();
    fs::set_permissions(cfg, fs::Permissions::from_mode(0o600)).unwrap();
    package(&prefix.join("lib/python3.13/site-packages"));
    python
}

// agiw/service.py: def _render_launchd(self)
fn manager(home: &Path, python: &str) -> ServiceManager {
    ServiceManager::new(
        "mac",
        vec![
            "--state-dir".into(),
            home.join("state").to_str().unwrap().into(),
        ],
        vec!["--name".into(), "A & <B>".into()],
        home,
        python,
        Default::default(),
    )
    .unwrap()
}

#[test]
// agiw/service.py: def _default_python(self)
fn current_venv_precedes_recorded_definition() {
    let dir = FixtureDir::new("agiw-service-python-");
    let home = &dir.0;
    let mut oracle = oracle(home);
    let adjacent = venv(home, "adjacent");
    let native = adjacent.with_file_name("agiw");
    let fallback = venv(home, "fallback");
    let path = fallback.parent().unwrap().to_str();
    let definition = manager(home, "").definition_path();
    fs::create_dir_all(definition.parent().unwrap()).unwrap();
    venv(home, "prior");
    let (mut rng, count) = corpus(16);
    for i in 0..=count {
        let suffix: String = (0..8)
            .map(|_| *rng.choice(&['a', '&', '>', '<', 'é', ' ', '\'', '"']))
            .collect();
        let prefix = home.join(format!("prior & <env> {i}{suffix}"));
        fs::rename(home.join("prior"), &prefix).unwrap();
        let old = prefix.join("bin/python3");
        let xml = rendered(&mut oracle, &old);
        fs::write(&definition, &xml).unwrap();
        fs::set_permissions(&definition, fs::Permissions::from_mode(0o644)).unwrap();
        let selected = resolve(home, Some(&native), path).unwrap();
        assert_eq!(
            manager(home, &selected).render().unwrap(),
            rendered(&mut oracle, &adjacent).as_bytes()
        );
        assert_eq!(Path::new(&resolve(home, None, Some("")).unwrap()), old);
        fs::rename(prefix, home.join("prior")).unwrap();
        assert_eq!(
            Path::new(&resolve(home, Some(&native), path).unwrap()),
            adjacent
        );
        assert_eq!(fs::read(&definition).unwrap(), xml.as_bytes());
    }
    let xml = rendered(&mut oracle, &fallback);
    for bad in [
        xml.replace("<string>agiw</string>", "<string>other</string>"),
        xml.replace("</plist>", ""),
    ] {
        fs::write(&definition, bad).unwrap();
        assert_eq!(
            Path::new(&resolve(home, Some(&native), path).unwrap()),
            adjacent
        );
    }
    oracle.finish();
}

#[test]
// agiw/service.py: def _default_python(self)
fn console_script_and_path_fallback_require_the_cli() {
    let dir = FixtureDir::new("agiw-python-script-");
    let home = &dir.0;
    let mut oracle = oracle(home);
    let tool = venv(home, "tool env");
    let fallback = venv(home, "fallback");
    let script = tool.with_file_name("agiw");
    let link = home.join("bin/agiw");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&script, &link).unwrap();
    let path = format!(
        "{}:{}",
        fallback.parent().unwrap().display(),
        link.parent().unwrap().display()
    );
    let select = || resolve(home, None, Some(&path));
    for header in [
        format!("#!{}", tool.display()),
        format!(
            "#!/bin/sh\n'''exec' \"{}\" \"$0\" \"$@\"\n' '''",
            tool.display()
        ),
    ] {
        executable(&script, &format!("{header}\nfrom agiw.cli import main\n"));
        let selected = select().unwrap();
        assert_eq!(
            manager(home, &selected).render().unwrap(),
            rendered(&mut oracle, &tool).as_bytes()
        );
    }
    fs::remove_file(home.join("tool env/lib/python3.13/site-packages/agiw/__main__.py")).unwrap();
    assert_eq!(Path::new(&select().unwrap()), fallback);
    fs::write(home.join("fallback/pyvenv.cfg"), "version_info = 3.12.2\n").unwrap();
    let error = select().unwrap_err();
    assert_eq!(error.exit, EXIT_FAILED);
    assert!(error.message.contains("import agiw"));
    fs::write(home.join("fallback/pyvenv.cfg"), "version_info = 3.13.1\n").unwrap();
    let obsolete = home.join("base/bin/python3.8");
    executable(&obsolete, "fixture");
    fs::remove_file(&fallback).unwrap();
    symlink(obsolete, &fallback).unwrap();
    assert!(select().is_err());
    assert!(!home.join("Library/LaunchAgents").exists());
    oracle.finish();
}

#[test]
// agiw/service.py: def _default_python(self)
fn native_cli_can_share_the_second_console_scripts_interpreter() {
    let dir = FixtureDir::new("agiw-python-companion-");
    let home = &dir.0;
    let mut oracle = oracle(home);
    let python = venv(home, "pipx").with_file_name("python");
    symlink("python3", &python).unwrap();
    let native = home.join("bin/agiw");
    executable(&native, "fixture");
    executable(
        &native.with_file_name("agiw-orchestrator"),
        &format!(
            "#!{}\nfrom agiw.orchestrator_mcp import main\n",
            python.display()
        ),
    );
    let selected = resolve(home, Some(&native), Some("")).unwrap();
    assert_eq!(
        manager(home, &selected).render().unwrap(),
        rendered(&mut oracle, &python).as_bytes()
    );
    oracle.finish();
}

#[test]
// agiw/service.py: def _default_python(self)
fn framework_user_install_does_not_leak_into_a_virtual_environment() {
    let dir = FixtureDir::new("agiw-python-user-");
    let home = &dir.0;
    let mut oracle = oracle(home);
    let bin = home.join("Python.framework/Versions/3.13/bin");
    let python = bin.join("python3");
    executable(&bin.join("python3.13"), "fixture");
    symlink("python3.13", &python).unwrap();
    let select = || resolve(home, None, bin.to_str());
    assert!(select().is_err());
    package(&home.join("Library/Python/3.13/lib/python/site-packages"));
    let selected = select().unwrap();
    assert_eq!(
        manager(home, &selected).render().unwrap(),
        rendered(&mut oracle, &python).as_bytes()
    );
    fs::write(
        bin.parent().unwrap().join("pyvenv.cfg"),
        "version = 3.13.1\n",
    )
    .unwrap();
    assert!(select().is_err());
    oracle.finish();
}

#[test]
// agiw/service.py: def _default_python(self)
fn editable_service_install() {
    let dir = FixtureDir::new("agiw-service-editable-");
    let home = &dir.0;
    let mut oracle = oracle(home);
    let python = venv(home, "current");
    let site = home.join("current/lib/python3.13/site-packages");
    let source = home.join("source");
    fs::rename(&site, &source).unwrap();
    fs::create_dir(&site).unwrap();
    let native = python.with_file_name("agiw");
    let select = || resolve(home, Some(&native), Some(""));
    let expected = rendered(&mut oracle, &python);
    for entry in [
        source.display().to_string(),
        "../../../../source".to_owned(),
    ] {
        fs::write(
            site.join("editable.pth"),
            format!("# fixture\nimport os\n{entry}\n"),
        )
        .unwrap();
        assert_eq!(
            manager(home, &select().unwrap()).render().unwrap(),
            expected.as_bytes()
        );
    }
    fs::remove_file(source.join("agiw/cli.py")).unwrap();
    assert!(select().is_err());
    oracle.finish();
}
