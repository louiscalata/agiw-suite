pub mod cli_support;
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
            Value::String(redact(&path, None)),
            Value::String(show_path(Path::new(&path), None)),
        ]);
        assert!(actual == expected, "default home mismatch for {suffix:?}");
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
            Value::Array(variants.into_iter().map(Value::String).collect()),
            Value::String(redact(&text, Some(&home))),
            Value::String(show_path(Path::new(&path), Some(&home))),
        ]);
        assert_eq!(actual, expected, "case {i}, {text:?}");
    }
    oracle.finish();
}
