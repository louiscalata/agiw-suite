mod fixture_dir;
mod program_file;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{checkout::find_checkout, process::ChildGuard};
use fixture_dir::FixtureDir;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use suite_oracle::{corpus, oracle_io::python};

const SOURCE: &str = include_str!("build_icons_program.pyfragment");
const SCRIPT: &str = include_str!("../../../brand/build-icons.py");
const BINARY: &str = env!("CARGO_BIN_EXE_build-icons");
const PROGRAMS: [&str; 3] = ["rsvg-convert", "iconutil", "swift"];
type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;

struct Outcome {
    code: i32,
    stdout: Vec<u8>,
    last: String,
    calls: String,
    sources: Vec<u8>,
    tree: Tree,
}

// brand/build-icons.py: def main()
fn checkout(root: &Path, mode: &str, seed: u64) {
    let set = "wrapper-patch/app-icon/AppIcon.appiconset";
    for dir in ["brand/tools", "windows", "jaryo/marks"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("pyproject.toml"), "[project]\nname = 'agiw'\n").unwrap();
    fs::write(root.join("bundle_nisi.py"), []).unwrap();
    fs::write(root.join("brand/build-icons.py"), SCRIPT).unwrap();
    fs::write(root.join("brand/tools/outline-text.swift"), []).unwrap();
    if mode != "font" {
        fs::create_dir_all(root.join(set)).unwrap();
        fs::write(root.join(set).join("stale"), "remove me").unwrap();
    }
    if mode == "interrupted" {
        fs::rename(root.join(set), root.join(format!("{set}.previous"))).unwrap();
    }
    fs::write(root.join("brand/agiw-mark.svg"), "old mark".repeat(128)).unwrap();
    fs::write(root.join("windows/other"), "unchanged").unwrap();
    if mode != "no-glyphs" {
        let width = 1 + seed % 2048;
        let height = 1 + (seed >> 16) % 1024;
        let glyphs = format!(
            r#"{{"AG":{{"width":{width},"height":{height}.25,"d":"M{seed} 2Z"}},"AGIW":{{"width":103.5,"height":40,"d":"M0 1L3 4Z"}}}}"#
        );
        let glyphs = match mode {
            "null-path" => r#"{"AG":{"width":10,"height":5,"d":null},"AGIW":{}}"#,
            "list-path" => r#"{"AG":{"width":10,"height":5,"d":[false,2,"x"]},"AGIW":{}}"#,
            "list-glyphs" => "[]",
            "string-glyphs" => r#""invalid""#,
            "null-ag" => r#"{"AG":null,"AGIW":{}}"#,
            _ => &glyphs,
        };
        fs::write(root.join("brand/glyphs.json"), glyphs).unwrap();
    }
    let block = if mode == "no-markers" {
        fs::create_dir(root.join("brand/windows")).unwrap();
        fs::write(root.join("brand/windows/agiw.ico"), "previous icon").unwrap();
        "untouched"
    } else {
        "# BEGIN generated tray icons (stale)\r\nold\r\n# END generated tray icons"
    };
    fs::write(
        root.join("windows/agiw-monitor.ps1"),
        format!("\u{feff}before\ná\r\n{block}\r\nafter\n"),
    )
    .unwrap();
}

// brand/build-icons.py: def main()
fn snapshot(root: &Path, dir: &Path, tree: &mut Tree) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().to_owned();
        if path.is_dir() {
            tree.insert(name, None);
            snapshot(root, &path, tree);
        } else {
            tree.insert(name, Some(fs::read(path).unwrap()));
        }
    }
}

// brand/build-icons.py: def main()
fn install(home: &Path, mode: &str) {
    let interpreter = home.join("python");
    symlink(python(), &interpreter).unwrap();
    let script = format!("#!{} -IBS\n{SOURCE}", interpreter.display());
    assert!(interpreter.is_file() && interpreter.as_os_str().len() < 120);
    assert!(!interpreter.to_str().unwrap().contains(char::is_whitespace));
    let source = home.join("tool-source");
    fs::write(&source, &script).unwrap();
    for tool in PROGRAMS {
        if mode == tool {
            for system in ["/usr/bin", "/bin"] {
                assert!(!Path::new(system).join(tool).try_exists().unwrap());
            }
            continue;
        }
        let file = home.join("bin").join(tool);
        program_file::copy_program(&source, &file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(agiw_posix_sys::access_executable(&file));
    }
}

// brand/build-icons.py: def main()
fn execute(home: &Path, command: &mut Command, args: &[&str], mode: &str) -> i32 {
    let mut child = ChildGuard(
        command
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home.join("scratch"))
            .env("COLUMNS", "80")
            .env("LC_ALL", "C")
            .env("ICON_CASE", mode)
            .env("PATH", format!("{}/bin:/usr/bin:/bin", home.display()))
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(File::create(home.join("stdout")).unwrap())
            .stderr(File::create(home.join("stderr")).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            return status.code().expect("normal exit");
        }
        assert!(Instant::now() < deadline, "build-icons timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// brand/build-icons.py: def main()
fn run(reference: bool, mode: &str, args: &[&str], seed: u64) -> Outcome {
    let temp = FixtureDir::new("icons-");
    let home = temp.0.canonicalize().unwrap();
    let root = home.join("checkout");
    checkout(&root, mode, seed);
    assert_eq!(find_checkout(&root), Some(root.as_path()));
    for dir in ["scratch", "bin"] {
        fs::create_dir(home.join(dir)).unwrap();
    }
    for name in ["calls", "sources"] {
        fs::write(home.join(name), []).unwrap();
    }
    install(&home, mode);
    let mode = if mode == "interrupted" {
        "fail-render"
    } else {
        mode
    };
    let exe = root.join("build-icons");
    let code = if reference {
        execute(
            &home,
            Command::new(python()).args(["-I", "-B", "-S", "-c", SOURCE]),
            args,
            mode,
        )
    } else {
        program_file::copy_program(BINARY, &exe).unwrap();
        let code = execute(&home, &mut Command::new(&exe), args, mode);
        fs::remove_file(exe).unwrap();
        code
    };
    assert!(fs::read_dir(home.join("scratch")).unwrap().next().is_none());
    let normalize = |text: &str| {
        let mut text = text.replace(home.to_str().unwrap(), "$HOME");
        if let Ok(name) = fs::read_to_string(home.join("temp-name")) {
            text = text.replace(&format!("$HOME/scratch/{name}"), "$TMP");
        }
        text
    };
    let stderr = fs::read_to_string(home.join("stderr")).unwrap();
    let mut tree = Tree::new();
    snapshot(&root, &root, &mut tree);
    Outcome {
        code,
        stdout: fs::read(home.join("stdout")).unwrap(),
        last: normalize(stderr.lines().last().unwrap_or_default()),
        calls: normalize(&fs::read_to_string(home.join("calls")).unwrap()),
        sources: fs::read(home.join("sources")).unwrap(),
        tree,
    }
}

// brand/build-icons.py: def main()
fn compare(mode: &str, args: &[&str], seed: u64, code: i32) {
    let expected = run(true, mode, args, seed);
    assert_eq!(expected.code, code, "{mode} {args:?}: {}", expected.last);
    if mode.starts_with("fail-") {
        assert!(
            expected.last.starts_with("subprocess.CalledProcessError:"),
            "{}",
            expected.last
        );
    } else if mode == "no-glyphs" || PROGRAMS.contains(&mode) {
        assert!(
            expected.last.starts_with("FileNotFoundError:"),
            "{}",
            expected.last
        );
    } else if mode == "stored" || mode == "font" {
        assert_eq!(
            expected.calls.lines().count(),
            if mode == "font" { 43 } else { 41 }
        );
    }
    let actual = run(false, mode, args, seed);
    assert_eq!(
        actual.code, expected.code,
        "{mode} {args:?}: {}",
        actual.last
    );
    assert_eq!(actual.stdout, expected.stdout, "{mode} {args:?}");
    assert_eq!(actual.last, expected.last, "{mode} {args:?}");
    assert_eq!(actual.calls, expected.calls, "{mode} {args:?}");
    assert_eq!(actual.sources, expected.sources, "{mode} {args:?}");
    assert_eq!(
        actual.tree.keys().collect::<Vec<_>>(),
        expected.tree.keys().collect::<Vec<_>>(),
        "{mode} {args:?}"
    );
    for (path, bytes) in expected.tree {
        assert!(
            actual.tree.get(&path) == Some(&bytes),
            "{mode} {args:?} bytes differ at {}",
            path.display()
        );
    }
}

#[test]
// brand/build-icons.py: def main()
fn complete_builds() {
    compare("stored", &[], 42, 0);
    compare("font", &["--font", "./fonts//a b's.ttf"], 1, 0);
    let (mut rng, count) = corpus(1);
    for _ in 0..count {
        compare("stored", &[], rng.next_u64(), 0);
    }
}

#[test]
// brand/build-icons.py: def main()
fn partial_builds() {
    compare("fail-swift", &["--fo=one", "--font=two's.ttf"], 0, 1);
    for mode in [
        "no-glyphs",
        "fail-render",
        "fail-iconutil",
        "no-markers",
        "depth",
    ] {
        compare(mode, &[], 0, 1);
    }
    let failed = run(true, "fail-render", &[], 0);
    assert_eq!(failed.code, 1, "{}", failed.last);
    assert!(
        failed
            .tree
            .contains_key(Path::new("wrapper-patch/app-icon/AppIcon.appiconset/stale")),
        "a failed render must keep the previous catalog"
    );
    let missing = PROGRAMS
        .into_iter()
        .find(|tool| {
            ["/usr/bin", "/bin"]
                .iter()
                .all(|dir| !Path::new(dir).join(tool).try_exists().unwrap())
        })
        .expect("a missing system tool for the PATH fixture");
    compare(missing, &["--font", "test.ttf"], 0, 1);
}

#[test]
// brand/build-icons.py: def main()
fn arguments() {
    compare("help", &["--help"], 0, 0);
    for args in [
        &["--font"][..],
        &["--unknown"],
        &["extra"],
        &["--font", "--help"],
    ] {
        compare("bad-arguments", args, 0, 2);
    }
}

#[test]
// brand/build-icons.py: def rgba(png)
fn rejects_extra_inflated_byte() {
    let reference = run(true, "extra", &[], 1);
    assert_eq!(reference.code, 0, "{}", reference.last);
    let actual = run(false, "extra", &[], 1);
    assert_eq!(actual.code, 1);
    assert_eq!(actual.last, "output limit exceeded");
    assert!(reference.calls.starts_with(&actual.calls));
    assert!(actual.calls.ends_with("tray-ok-32.svg\"]\n"));
    assert!(!actual
        .tree
        .contains_key(Path::new("brand/windows/tray-ok.ico")));
}

#[test]
// brand/build-icons.py: def letters(glyph, cx, cy, width, fill)
fn path_format_before_wordmark_failure() {
    for mode in ["null-path", "list-path"] {
        compare(mode, &[], 0, 1);
    }
}

#[test]
// brand/build-icons.py: def main()
fn glyph_subscript_errors() {
    for mode in ["list-glyphs", "string-glyphs", "null-ag"] {
        compare(mode, &[], 0, 1);
    }
}

#[test]
fn interrupted_catalog_swap_recovers_before_rendering() {
    for reference in [false, true] {
        let result = run(reference, "interrupted", &[], 0);
        assert_eq!(result.code, 1, "{}", result.last);
        assert!(result
            .tree
            .contains_key(Path::new("wrapper-patch/app-icon/AppIcon.appiconset/stale")));
    }
}
