pub mod cli_support;
#[path = "cli_support/isolated.rs"]
mod isolated;
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::process::ChildGuard;
use agiw_orchestrator_mcp::redact::{home_variants, redact, show_path};
use cli_support::{fuzz, fuzz_support::soup, Oracle};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[test]
// agiw/redact.py: def redact(text, home=None)
fn unset_home_matches_python() {
    if std::env::var_os("HOME").is_some() {
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    std::thread::current().name().expect("test name"),
                    "--nocapture",
                ])
                .env_remove("HOME")
                .stdout(Stdio::null())
                .spawn()
                .expect("run without HOME"),
        );
        assert!(child.0.wait().expect("fixture status").success());
        return;
    }
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    let home = PathBuf::from(agiw_posix_sys::passwd_home(None).expect("password database home"));
    for suffix in ["", "/fixture", "/../neighbor"] {
        let path = format!("{}{suffix}", home.display());
        let expected = oracle.ask(&Value::string(suffix));
        let actual = Value::Array(vec![
            Value::string(redact(&path, None).unwrap()),
            Value::string(show_path(Path::new(&path), None).unwrap()),
        ]);
        assert!(actual == expected, "default home mismatch for {suffix:?}");
    }
    oracle.finish();
}

#[test]
// CPython 3.13, Lib/pathlib/_local.py: def expanduser(self)
fn process_home_matches_python() {
    if let Some(Value::Array(case)) = &isolated::input() {
        let [Value::String(op), Value::String(input), expected] = case.as_slice() else {
            panic!("expected home case")
        };
        let input = input.as_str().unwrap();
        let actual = match op.as_str().unwrap() {
            "redact" => redact(input, None).map(Into::into),
            "show_path" => show_path(Path::new(input), None),
            _ => panic!("unexpected operation"),
        };
        let result = match actual {
            Ok(text) => Value::string(text),
            Err((code, message)) => {
                assert_eq!(code, "RUNTIMEERROR");
                Value::Array(vec![Value::string("RuntimeError"), Value::string(message)])
            }
        };
        assert_eq!(&result, expected);
        return;
    }
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    let (mut rng, count) = fuzz(1704, 12);
    let base = oracle.home.display().to_string();
    let mut homes = vec![
        format!("{base}/"),
        format!("{base}///"),
        format!("{base}/./folder//"),
        format!("{base}/folder/../"),
        String::new(),
        "~".into(),
        "~fixture/path".into(),
    ];
    for _ in 0..count {
        let mut home = base.clone();
        for _ in 0..1 + rng.below(5) {
            home.push_str(rng.choice(&["/", "///", "/.", "/folder", "/Ω/"]));
        }
        homes.push(home);
    }
    for home in homes {
        let text = format!("{base}/ {base}/folder/ {home} {home}/file");
        let path = format!("{base}/folder/file");
        for (op, input) in [("redact", &text), ("show_path", &path)] {
            let expected = oracle.ask(&Value::object(vec![
                ("home", Value::string(&home)),
                ("op", Value::string(op)),
                ("input", Value::string(input)),
            ]));
            let case = Value::Array(vec![
                Value::string(op),
                Value::string(input),
                expected.clone(),
            ]);
            isolated::run(&oracle.home, &home, &case, None);
        }
    }
    oracle.finish();
}

#[test]
// agiw/redact.py: def redact(text, home=None)
fn path_and_text() {
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    let (mut rng, count) = fuzz(1703, 256);
    let base = oracle.home.display().to_string();
    std::os::unix::fs::symlink(&oracle.home, oracle.home.join("link")).expect("temporary alias");
    let patterns = [
        "dpapi1:abc+/==!",
        r"\\server.example\folder",
        r"\\server.example\",
        r"\\server.example\a\b'c",
        "/Volumes/Data/x",
        "/media/Z",
        "/mnt/y",
        "/run/user/١٢/gvfs/any",
        "/run/user//gvfs/",
        "sMb://example.test/x",
        "AFp://example.test/'x",
        "cıFS://example.test/x",
        "NFS://example.test/x",
        "xsmb://example.test",
        "abc",
        "\u{1c}",
        "z",
        ":",
        "\\",
        "",
        ")",
        ";",
        "'",
        " ",
        "\"",
    ];
    for i in 0..patterns.len() + count {
        let home = format!(
            "{base}{}",
            rng.choice(&["", "/link", "/link/", "/Area\\Home", "/new/../area"])
        );
        let pattern = if i < patterns.len() {
            patterns[i]
        } else {
            *rng.choice(&patterns)
        };
        let path = format!(
            "{home}{}",
            rng.choice(&["/a", "/../a", "/", "/a/./../c", "x", ""])
        );
        let hex = "e".repeat(rng.below(6) + 29);
        let text = format!(
            " {pattern} {base} {home} {path} {hex} {}{}{} {} ",
            soup(&mut rng, 4),
            rng.choice(&patterns),
            rng.choice(&patterns),
            home.to_uppercase()
        );
        let variants = home_variants(&home.replace('\\', "/"));
        let expected = oracle.ask(&Value::Array(vec![
            Value::string(&text),
            Value::string(&home),
            Value::string(&path),
        ]));
        let actual = Value::Array(vec![
            Value::Array(variants.into_iter().map(Value::string).collect()),
            Value::string(redact(&text, Some(&home)).unwrap()),
            Value::string(show_path(Path::new(&path), Some(&home)).unwrap()),
        ]);
        assert_eq!(actual, expected, "case {i}, {text:?}");
    }
    oracle.finish();
}

#[test]
// agiw/redact.py: def redact(text, home=None)
fn ignorecase_extra_pairs_match_python() {
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    let pairs = [
        ("\u{03b0}", "\u{1fe3}"),
        ("\u{0069}", "\u{0131}"),
        ("\u{0073}", "\u{017f}"),
        ("\u{00b5}", "\u{03bc}"),
        ("\u{0345}", "\u{03b9}"),
        ("\u{0345}", "\u{1fbe}"),
        ("\u{0390}", "\u{1fd3}"),
        ("\u{03b2}", "\u{03d0}"),
        ("\u{03b5}", "\u{03f5}"),
        ("\u{03b8}", "\u{03d1}"),
        ("\u{03ba}", "\u{03f0}"),
        ("\u{03c0}", "\u{03d6}"),
        ("\u{03c1}", "\u{03f1}"),
        ("\u{03c2}", "\u{03c3}"),
        ("\u{03c6}", "\u{03d5}"),
        ("\u{0432}", "\u{1c80}"),
        ("\u{0434}", "\u{1c81}"),
        ("\u{043e}", "\u{1c82}"),
        ("\u{0441}", "\u{1c83}"),
        ("\u{0442}", "\u{1c84}"),
        ("\u{0442}", "\u{1c85}"),
        ("\u{044a}", "\u{1c86}"),
        ("\u{0463}", "\u{1c87}"),
        ("\u{1c88}", "\u{a64b}"),
        ("\u{1e61}", "\u{1e9b}"),
        ("\u{fb05}", "\u{fb06}"),
    ];
    for (left, right) in pairs {
        let home = format!("c:/Users/{left}");
        let text = format!("c:/users/{right}/Volumes/ /");
        let path = format!("{home}/file");
        let Value::Array(expected) = &oracle.ask(&Value::Array(vec![
            Value::string(&text),
            Value::string(&home),
            Value::string(&path),
        ])) else {
            panic!("expected home variants, redacted text and displayed path")
        };
        let actual = [
            Value::string(redact(&text, Some(&home)).unwrap()),
            Value::string(show_path(Path::new(&path), Some(&home)).unwrap()),
        ];
        assert_eq!(actual, expected[1..], "{left:?} vs {right:?}");
    }
    oracle.finish();
}

#[test]
// agiw/redact.py: def show_path(path, home=None)
fn empty_path_or_home_matches_python() {
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    for (path, home) in [
        ("", "/Users/x"),
        ("x", ""),
        ("", ""),
        ("", "."),
        ("a/../x", ""),
    ] {
        let expected = oracle.ask(&Value::object(vec![
            ("op", Value::string("explicit")),
            ("input", Value::string(path)),
            ("home", Value::string(home)),
        ]));
        assert_eq!(
            Value::string(show_path(Path::new(path), Some(home)).unwrap()),
            expected
        );
    }
    oracle.finish();
}

#[test]
// agiw/redact.py: def show_path(path, home=None)
fn show_path_keeps_bytes() {
    use agiw_orchestrator_mcp::python_str::fsdecode;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let mut oracle = Oracle::new(include_str!("redact.pyfragment"));
    for fragment in [
        b"folder-\xff".as_slice(),
        b"path-\xff/../name-\x80",
        b"../neighbor-\x81",
    ] {
        let path = oracle.home.join(OsStr::from_bytes(fragment));
        let expected = oracle.ask(&Value::object(vec![
            ("home", Value::string(fsdecode(oracle.home.as_os_str()))),
            ("op", Value::string("show_path")),
            ("input", Value::string(fsdecode(path.as_os_str()))),
        ]));
        assert_eq!(
            Value::string(show_path(&path, oracle.home.to_str()).unwrap()),
            expected
        );
    }
    oracle.finish();
}
