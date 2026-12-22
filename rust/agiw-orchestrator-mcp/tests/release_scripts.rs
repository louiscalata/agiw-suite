pub mod cli_fixture;
pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    check_wrapper_archive as wrapper, export_build_inputs as export, json::Value as V,
    make_sha256sums as sums,
};
use cli_fixture::strings;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;
use suite_oracle::{corpus, soup, Oracle};

const FRAGMENT: &str = include_str!("release_scripts.pyfragment");

// make_sha256sums.py: def main(argv=None)
fn response((code, out, err): (u8, String, String)) -> V {
    V::Array(vec![
        V::integer(code.into()),
        V::string(out),
        V::string(err),
    ])
}

// export-build-inputs.py: def main()
fn compare_tree(actual: &Path, expected: &Path) {
    let left = actual.symlink_metadata().unwrap();
    let right = expected.symlink_metadata().unwrap();
    assert_eq!(
        left.permissions().mode(),
        right.permissions().mode(),
        "{actual:?}"
    );
    if left.is_symlink() {
        assert_eq!(
            fs::read_link(actual).unwrap(),
            fs::read_link(expected).unwrap()
        );
    } else if left.is_dir() {
        let names = |dir| {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let children = names(actual);
        assert_eq!(children, names(expected), "{actual:?}");
        for name in children {
            compare_tree(&actual.join(&name), &expected.join(name));
        }
    } else {
        let bytes = fs::read(actual).unwrap();
        let reference = fs::read(expected).unwrap();
        assert_eq!(bytes.len(), reference.len(), "{actual:?}");
        assert_eq!(
            bytes.iter().zip(reference).position(|(a, b)| *a != b),
            None,
            "{actual:?}"
        );
    }
}

// make_sha256sums.py: def main(argv=None)
fn compare_sums(oracle: &mut Oracle, args: &[&str]) {
    let mut request = vec![V::string("sums")];
    request.extend(args.iter().map(V::string));
    let expected = oracle.ask(&V::Array(request));
    let argv: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        response(sums::main(&argv, Some("80"))),
        expected,
        "{args:?}"
    );
    compare_tree(&oracle.home.join("release"), &oracle.home.join("reference"));
}

#[test]
// make_sha256sums.py: def main(argv=None)
fn sums_options_write_check_and_changes() {
    let mut oracle = Oracle::new(FRAGMENT);
    let folder = oracle.home.join("release");
    fs::create_dir(&folder).unwrap();
    let name = folder.to_str().unwrap();
    let missing = folder.join("not-found");
    let missing = missing.to_str().unwrap();
    for argv in [
        vec![],
        vec!["--help"],
        vec!["--check"],
        vec!["--bad", missing],
        vec![missing, "extra"],
        vec![missing, "--check=no"],
        vec![missing],
        vec![name, "--check"],
        vec!["--", name],
        vec!["--ch", name],
    ] {
        compare_sums(&mut oracle, &argv);
    }
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/ignored"), b"ignored").unwrap();
    for file in [
        "a", "  space ", "x\t'y", ".hidden", "-file", "a\\b", "雪.zip",
    ] {
        fs::write(folder.join(file), [0, 1, 255]).unwrap();
    }
    symlink("a", folder.join("link")).unwrap();
    symlink("absent", folder.join("dangling")).unwrap();
    compare_sums(&mut oracle, &[name]);
    compare_sums(&mut oracle, &[name, "--check", "--check"]);
    fs::write(folder.join("a"), b"changed").unwrap();
    fs::remove_file(folder.join("a\\b")).unwrap();
    fs::write(folder.join("another"), b"new").unwrap();
    compare_sums(&mut oracle, &["--check", name]);
    let temp = folder.join(".SHA256SUMS.txt.tmp");
    fs::write(&temp, b"stale").unwrap();
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(folder.join("two\nlines"), []).unwrap();
    compare_sums(&mut oracle, &[name]);
    compare_sums(&mut oracle, &[name, "--check"]);
    compare_sums(&mut oracle, &[folder.join("a").to_str().unwrap()]);
}

#[test]
// make_sha256sums.py: def check_sums(folder)
fn sums_problem_order_and_seeded_lines() {
    let mut oracle = Oracle::new(FRAGMENT);
    let folder = oracle.home.join("release");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("real"), b"abc").unwrap();
    symlink("real", folder.join("link")).unwrap();
    let digest = "a".repeat(64);
    let mut lines = vec![
        "bad 'quote".to_string(),
        format!("{digest} misspace"),
        format!("{}  unicode", "雪".repeat(64)),
        format!("{}  uppercase", "A".repeat(64)),
    ];
    for name in [
        "",
        ".",
        "..",
        "foo/bar",
        "SHA256SUMS.txt",
        "z",
        "real",
        "a",
        "link",
        "real",
    ] {
        lines.push(format!("{digest}  {name}"));
    }
    let path = folder.join(sums::SUM_NAME);
    let check = |oracle: &mut Oracle, data: &[u8]| {
        fs::write(&path, data).unwrap();
        compare_sums(oracle, &["--check", folder.to_str().unwrap()]);
    };
    check(&mut oracle, b"no newline");
    check(&mut oracle, b"\xff\n");
    check(&mut oracle, (lines.join("\r\n") + "\r").as_bytes());
    let (mut rng, count) = corpus(48);
    for index in 0..count {
        let data = soup(&mut rng, 14);
        let name = format!(
            "item-{index}-{}",
            rng.choice(&["alpha", " β", "a'\\b", ".bin"])
        );
        let file = folder.join(&name);
        fs::write(&file, data.as_bytes()).unwrap();
        let sep = rng.choice(&["  ", " ", "\t", "   "]);
        let end = rng.choice(&["\n", "\r\n", "\r", ""]);
        let body = format!("{data}\u{2028}{digest}{sep}{name}{end}");
        check(&mut oracle, body.as_bytes());
        fs::remove_file(file).unwrap();
    }
}

// check-wrapper-archive.py: def main()
fn compare_wrapper(oracle: &mut Oracle, args: &[&str]) {
    let mut request = vec![V::string("check")];
    request.extend(args.iter().map(V::string));
    let argv: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        response(wrapper::main(&argv)),
        oracle.ask(&V::Array(request))
    );
}

// check-wrapper-archive.py: def check(archive)
fn archive(
    oracle: &mut Oracle,
    style: &str,
    prefix: &str,
    missing: &[usize],
    forbidden: &[usize],
    body: &str,
    kind: &str,
) {
    let path = oracle.home.join("archive odd.tar");
    let arg = path.to_str().unwrap();
    let indices =
        |values: &[usize]| V::Array(values.iter().map(|&i| V::integer(i as i128)).collect());
    let expected = oracle.ask(&V::Array(vec![
        V::string("archive"),
        V::string(arg),
        V::string(style),
        V::string(prefix),
        indices(missing),
        indices(forbidden),
        V::string(body),
        V::string(kind),
    ]));
    let mut names: Vec<_> = wrapper::names_of(&path).unwrap().into_iter().collect();
    names.sort();
    assert_eq!(strings(&names), expected);
    compare_wrapper(oracle, &[arg]);
}

#[test]
// check-wrapper-archive.py: def main()
fn wrapper_usage_members_and_distribution_rules() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("archive odd.tar");
    let arg = path.to_str().unwrap();
    compare_wrapper(&mut oracle, &[]);
    compare_wrapper(&mut oracle, &[arg, arg]);
    compare_wrapper(&mut oracle, &[arg]);
    let good = "RELEASE_XCODE_BUILD=27A266a\n";
    for i in 0..wrapper::REQUIRED.len() {
        archive(&mut oracle, "PAX", "./", &[i], &[], good, "file");
    }
    for forbidden in [&[0][..], &[1], &[0, 1]] {
        archive(&mut oracle, "USTAR", "./", &[], forbidden, "", "file");
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(1025)
        .unwrap();
    compare_wrapper(&mut oracle, &[arg]);
    archive(&mut oracle, "PAX", "", &[1, 0, 5], &[1, 0], "SKIP", "file");
    archive(&mut oracle, "PAX", "./", &[0], &[], "", "invalid");
    for body in [
        good,
        "",
        "27A266a SKIP",
        "RELEASE_XCODE_BUILD=27A266a SKIP",
        "RELEASE_XCODE_BUILD=27A266a skip",
    ] {
        archive(&mut oracle, "PAX", "...///", &[], &[], body, "file");
    }
    for kind in ["dir", "duplicate", "hard", "sym", "broken", "invalid"] {
        archive(&mut oracle, "PAX", "./", &[], &[], good, kind);
    }
    for style in ["GNU", "PAX"] {
        archive(&mut oracle, style, &"./".repeat(60), &[], &[], good, "file");
    }
    let missing = oracle.ask(&V::Array(vec![
        V::string("text"),
        V::string(arg),
        V::string("absent"),
    ]));
    assert_eq!(
        V::string(wrapper::text_of(&path, "absent").unwrap_err().to_string()),
        missing
    );
    let (mut rng, count) = corpus(16);
    for _ in 0..count {
        let body = format!(
            "{}{}{}",
            rng.choice(&["", good]),
            soup(&mut rng, 8),
            rng.choice(&["", "SKIP", "skip"])
        );
        archive(
            &mut oracle,
            "PAX",
            rng.choice(&["", "./", "///.", "...."]),
            &[],
            &[],
            &body,
            "file",
        );
    }
}

#[test]
// check-wrapper-archive.py: def check(archive)
fn wrapper_tar_headers_and_links() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("wrapper.tar");
    let arg = path.to_str().unwrap();
    let mut differences = Vec::new();
    for case in [
        "raw-link",
        "stacked",
        "uid",
        "empty-key",
        "links",
        "gzip",
        "sparse",
        "sparse-script",
        "tail",
        "size",
        "global",
        "padding",
        "octal",
    ] {
        let expected = oracle.ask(&strings(&["wrapper-headers", arg, case]));
        let actual = response(wrapper::main(&[arg.to_owned()]));
        if actual != expected {
            differences.push((case, actual, expected));
        }
    }
    assert!(differences.is_empty(), "{differences:?}");
}

const RESOURCES: &str =
    "resources=(\n web/app.js 'jaryo/icons/mark.svg' web/app.js usage-format.mjs misc )";
const INSTALL: &str = "foreach ($file in 'tool cmd', 'tool cmd')\r\nforeach ($file in 'page.html')\r\nforeach ($file in 'icons\\mark.svg')\r\nforeach ($file in 'usage-format.mjs', 'LICENSE')";

// export-build-inputs.py: def main()
fn fixture(root: &Path) {
    for file in [
        "web/app.js",
        "web/page.html",
        "jaryo/icons/mark.svg",
        "windows/tool cmd",
        "usage-format.mjs",
        "windows/agiw_win/.hidden.py",
        "windows/agiw_win/main.py",
        "windows/agiw_win/ignored.txt",
        "windows/tests/nested/file '雪'\n.txt",
        "windows/tests/__pycache__/skip.pyc",
        "windows/tests/.example",
        "brand/windows/agiw.ico",
        "LICENSE",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [0, 255, 12]).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        root.join("windows/tests").join("long".repeat(30)),
        vec![1; 513],
    )
    .unwrap();
    symlink(".example", root.join("windows/tests/link")).unwrap();
    symlink("nested", root.join("windows/tests/link-dir")).unwrap();
    fs::write(root.join("build.sh"), RESOURCES).unwrap();
    fs::write(root.join("package-release.sh"), RESOURCES).unwrap();
    fs::write(root.join("windows/install.ps1"), INSTALL).unwrap();
}

// export-build-inputs.py: def git_text(*args)
fn isolated_git(oracle: &mut Oracle) -> Box<dyn Fn() -> Command> {
    let home = oracle.home.to_str().unwrap();
    let ceiling = oracle.home.canonicalize().unwrap();
    let config = oracle.home.join("gitconfig");
    fs::write(&config, []).unwrap();
    let vars = [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", config.to_str().unwrap()),
        ("GIT_ATTR_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CEILING_DIRECTORIES", ceiling.to_str().unwrap()),
        ("GIT_ALLOW_PROTOCOL", ""),
        ("HOME", home),
        ("TMPDIR", home),
        ("XDG_CONFIG_HOME", home),
        ("XDG_STATE_HOME", home),
        ("XDG_CACHE_HOME", home),
        ("COLUMNS", "80"),
    ];
    let settings = V::object(vars.iter().map(|&(k, v)| (k, V::string(v))).collect());
    let environment: Vec<_> = vars.into_iter().map(|(k, v)| (k, v.to_owned())).collect();
    assert_eq!(
        oracle.ask(&V::Array(vec![V::string("environment"), settings])),
        V::Null
    );
    Box::new(move || {
        let mut git = Command::new("git");
        git.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .envs(environment.iter().map(|(k, v)| (*k, v)));
        git
    })
}

// export-build-inputs.py: def main()
fn compare_export(oracle: &mut Oracle, exporter: &export::Exporter, swap: bool, success: bool) {
    let root = if oracle.home.join("__pycache__").exists() {
        oracle.home.join("__pycache__/repo")
    } else {
        oracle.home.join("repo")
    };
    let dest = oracle.home.join("bundles/output with spaces");
    let actual = oracle.home.join("actual");
    let args = vec![dest.to_str().unwrap().to_owned(), "ignored".to_owned()];
    let existing = dest.exists();
    let result = if swap {
        let path = root.join("web/app.js");
        let bytes = fs::read(&path).unwrap();
        let error = exporter
            .export(&root, &dest, |source| {
                let data = fs::read(source)?;
                if source == path {
                    fs::remove_file(source)?;
                    symlink("page.html", source)?;
                }
                Ok(data)
            })
            .unwrap_err();
        fs::remove_file(&path).unwrap();
        fs::write(path, bytes).unwrap();
        (1, String::new(), format!("{error}\n"))
    } else {
        exporter.main(&args, &root)
    };
    assert_eq!(result.0 == 0, success, "{result:?}");
    if dest.exists() && !existing {
        fs::rename(&dest, &actual).unwrap();
    }
    let expected = oracle.ask(&V::Array(vec![
        V::string("export"),
        strings(&args),
        V::Bool(swap),
    ]));
    if existing {
        assert_eq!(fs::read(dest.join("sentinel")).unwrap(), b"preserved");
    } else {
        assert_eq!(actual.exists(), dest.exists());
        if dest.exists() {
            compare_tree(&actual, &dest);
            fs::remove_dir_all(&actual).unwrap();
            fs::remove_dir_all(&dest).unwrap();
        }
    }
    assert_eq!(response(result), expected);
}

#[test]
// export-build-inputs.py: def main()
fn export_plain_clean_dirty_and_seeded_payloads() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(isolated_git(&mut oracle));
    compare_export(&mut oracle, &exporter, false, true);
    assert!(exporter
        .git_text(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .is_empty());
    assert_eq!(oracle.ask(&V::Array(vec![V::string("init")])), V::Null);
    assert!(!exporter
        .git_text(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .is_empty());
    let status = ["status", "--porcelain", "--untracked-files=normal"];
    assert!(exporter.git_text(&root, &status).unwrap().is_empty());
    compare_export(&mut oracle, &exporter, false, true);
    fs::write(root.join("web/app.js"), b"changed").unwrap();
    fs::write(root.join("untracked"), b"new").unwrap();
    assert!(!exporter.git_text(&root, &status).unwrap().is_empty());
    compare_export(&mut oracle, &exporter, false, true);
    let (mut rng, count) = corpus(4);
    for i in 0..count {
        let path = root.join(format!("windows/tests/case {i}-{}", rng.next_u64()));
        fs::write(&path, soup(&mut rng, 40)).unwrap();
        compare_export(&mut oracle, &exporter, false, true);
        fs::remove_file(path).unwrap();
    }
}

#[test]
// tarfile.py: def create_pax_header(self, info, encoding)
fn export_owner_name_encoding() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    let dest = oracle.home.join("actual");
    fixture(&root);
    let (mut rng, count) = corpus(4);
    let mut cases = vec![
        (vec![], vec![b'g'; 32]),
        (vec![b'u'; 33], vec![]),
        ("é".as_bytes().to_vec(), "雪".as_bytes().to_vec()),
        ("雪".as_bytes().to_vec(), b"g\xff\xe2\x82".to_vec()),
        (b"u\x80".to_vec(), "é".as_bytes().to_vec()),
    ];
    for _ in 0..count {
        let mut bytes = || {
            (0..rng.below(80))
                .map(|_| (rng.below(255) + 1) as u8)
                .collect()
        };
        cases.push((bytes(), bytes()));
    }
    for (user, group) in cases {
        let raw = |bytes: &[u8]| V::Array(bytes.iter().map(|&b| V::integer(b.into())).collect());
        let request = V::Array(vec![V::string("owner_header"), raw(&user), raw(&group)]);
        let names = (OsString::from_vec(user), OsString::from_vec(group));
        let exporter = export::Exporter::new(
            Box::new(move |_, _| Ok(names.clone())),
            isolated_git(&mut oracle),
        );
        exporter
            .export(&root, &dest, |path| fs::read(path))
            .unwrap();
        assert_eq!(oracle.ask(&request), V::Bool(true), "{request:?}");
        fs::remove_dir_all(&dest).unwrap();
    }
}

#[test]
// export-build-inputs.py: def main()
fn export_preflight_partial_writes_and_symlink_refusals() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    let exporter = export::Exporter::with_system_owners(isolated_git(&mut oracle));
    let dest = oracle.home.join("bundles/output with spaces");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("sentinel"), b"preserved").unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::remove_dir_all(dest).unwrap();
    fixture(&root);
    let build = root.join("build.sh");
    let release = root.join("package-release.sh");
    let install = root.join("windows/install.ps1");
    fs::remove_file(&build).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    for text in [
        "resources=(absent",
        "resources=( #! )",
        "resources=(web/other)",
    ] {
        fs::write(&build, text).unwrap();
        compare_export(&mut oracle, &exporter, false, false);
    }
    let long = format!("resources=(web/{})", "z".repeat(300));
    fs::write(&build, &long).unwrap();
    fs::write(&release, &long).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::write(&build, "resources=(misc)").unwrap();
    fs::write(&release, "resources=(misc)").unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::write(&build, RESOURCES).unwrap();
    fs::write(&release, RESOURCES).unwrap();
    for n in [0, 2, 3] {
        fs::write(
            &install,
            INSTALL.lines().take(n).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        compare_export(&mut oracle, &exporter, false, false);
    }
    fs::write(&install, INSTALL).unwrap();
    let icon = root.join("brand/windows/agiw.ico");
    fs::remove_file(&icon).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::create_dir(&icon).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::remove_dir(&icon).unwrap();
    symlink("../../LICENSE", &icon).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    compare_export(&mut oracle, &exporter, true, false);
}

#[test]
// export-build-inputs.py: def ps_quoted_lists(path)
fn seeded_installer_lists_and_resource_arrays() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("input");
    let (mut rng, count) = corpus(48);
    for _ in 0..count {
        let text = soup(&mut rng, 16);
        for op in ["bash_resources", "ps_quoted_lists"] {
            let actual = if op == "bash_resources" {
                fs::write(&path, format!("resources=({text})")).unwrap();
                export::bash_resources(&path).map(|names| strings(&names))
            } else {
                fs::write(
                    &path,
                    format!("foreach ($file in '{text}', '', 'a')\n{INSTALL}"),
                )
                .unwrap();
                export::ps_quoted_lists(&path)
                    .map(|lists| V::Array(lists.iter().map(|l| strings(l)).collect()))
            };
            let expected = oracle.ask(&V::Array(vec![
                V::string("parse"),
                V::string(op),
                V::string(path.to_str().unwrap()),
            ]));
            assert_eq!(
                actual.unwrap_or_else(|err| V::string(err.to_string())),
                expected,
                "{text:?}"
            );
        }
    }
}

#[test]
// export-build-inputs.py: def main()
fn export_under_pycache() {
    let mut oracle = Oracle::new(FRAGMENT);
    fixture(&oracle.home.join("__pycache__/repo"));
    let exporter = export::Exporter::with_system_owners(isolated_git(&mut oracle));
    compare_export(&mut oracle, &exporter, false, true);
}

#[test]
// export-build-inputs.py: def git_text(*args)
fn git_status_waits_for_completion() {
    let mut oracle = Oracle::new(FRAGMENT);
    let expected = oracle.ask(&V::Array(vec![V::string("slow_git")]));
    let home = oracle.home.clone();
    let exporter = export::Exporter::with_system_owners(Box::new(move || {
        let mut cmd = Command::new(suite_oracle::oracle_io::python());
        cmd.env_clear().env("HOME", &home).args([
            "-IB",
            "-c",
            "import time; time.sleep(31); print(' M web/example.js')",
        ]);
        cmd
    }));
    assert_eq!(
        V::string(exporter.git_text(&oracle.home, &["status"]).unwrap()),
        expected
    );
}
