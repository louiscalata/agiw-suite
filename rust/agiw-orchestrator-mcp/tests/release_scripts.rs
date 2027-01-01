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
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use suite_oracle::{corpus, soup, Oracle};

const FRAGMENT: &str = include_str!("release_scripts.pyfragment");

// make_sha256sums.py: def main(argv=None)
fn response((code, out, err): (u8, impl Into<agiw_orchestrator_mcp::json::PyStr>, String)) -> V {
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
fn sums_reject_line_breaks_before_replacing_manifest() {
    let mut oracle = Oracle::new(FRAGMENT);
    let folder = oracle.home.join("release");
    fs::create_dir(&folder).unwrap();
    let manifest = folder.join(sums::SUM_NAME);
    fs::write(&manifest, b"original").unwrap();
    for separator in [
        "\n", "\r", "\u{b}", "\u{c}", "\u{1c}", "\u{1d}", "\u{1e}", "\u{85}", "\u{2028}",
        "\u{2029}",
    ] {
        let path = folder.join(format!("part1{separator}part2"));
        fs::write(&path, b"data").unwrap();
        compare_sums(&mut oracle, &[folder.to_str().unwrap()]);
        assert_eq!(fs::read(&manifest).unwrap(), b"original");
        fs::remove_file(path).unwrap();
    }
}

#[test]
// make_sha256sums.py: def _same_sum_file(folder, path)
fn sums_case_variants_and_staging() {
    for kind in ["file", "dangling", "hard", "old-temp-link"] {
        let mut oracle = Oracle::new(FRAGMENT);
        let folder = oracle.home.join("release");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("notes.txt"), b"notes").unwrap();
        let canonical = folder.join(sums::SUM_NAME);
        let variant = folder.join("sha256sums.txt");
        match kind {
            "file" => fs::write(&variant, b"").unwrap(),
            "dangling" => symlink("missing-target", &variant).unwrap(),
            "hard" => {
                fs::write(&canonical, b"old-sums\n").unwrap();
                if !variant.exists() {
                    fs::hard_link(&canonical, &variant).unwrap();
                }
            }
            _ => symlink("notes.txt", folder.join(".SHA256SUMS.txt.tmp")).unwrap(),
        }
        let name = folder.to_str().unwrap();
        compare_sums(&mut oracle, &[name]);
        compare_sums(&mut oracle, &["--check", name]);
        compare_sums(&mut oracle, &[name]);
    }
}

#[test]
// make_sha256sums.py: def write_sums(folder)
fn sums_failed_replace_removes_only_its_temporary_file() {
    let mut oracle = Oracle::new(FRAGMENT);
    let folder = oracle.home.join("release");
    fs::create_dir_all(folder.join(sums::SUM_NAME)).unwrap();
    fs::write(folder.join(".SHA256SUMS.txt.tmp"), b"keep").unwrap();
    let name = folder.to_str().unwrap();
    let expected = oracle.ask(&strings(&["sums", name]));
    let actual = response(sums::main(&[name.to_owned()], Some("80")));
    let normalize = |mut value: V, directory: &Path| {
        let V::Array(fields) = &mut value else {
            panic!("expected a command response")
        };
        let error = fields[2]
            .as_str()
            .unwrap()
            .replace(directory.to_str().unwrap(), "<folder>");
        let (_, tail) = error.split_once("/.SHA256SUMS.txt.").unwrap();
        let (random, _) = tail.split_once(".tmp").unwrap();
        assert_eq!(random.len(), 8);
        assert!(random
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'));
        fields[2] = V::string(error.replace(random, "<random>"));
        value
    };
    let reference = oracle.home.join("reference");
    assert_eq!(normalize(actual, &folder), normalize(expected, &reference));
    compare_tree(&folder, &reference);
}

#[test]
// make_sha256sums.py: def write_sums(folder)
fn sums_write_only_temporary_file() {
    let mut oracle = Oracle::new(FRAGMENT);
    let binary = env!("CARGO_BIN_EXE_make-sha256sums");
    assert_eq!(oracle.ask(&strings(&["sums_umask", binary])), V::Null);
    compare_tree(&oracle.home.join("release"), &oracle.home.join("reference"));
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

// Compare every item and probe in its original order. Only the separators
// in Python's two multiline report formats change for the Rust CLI.
fn wrapper_expected(mut python: V) -> V {
    let V::Array(fields) = &mut python else {
        panic!("expected a command response");
    };
    if fields[0] == V::integer(1) {
        for field in &mut fields[1..] {
            let text = field.as_pystr().unwrap();
            if text.starts_with("wrapper archive ")
                || text.starts_with("ReadError: file could not be opened successfully:")
            {
                *field = V::string(text.map_utf8(|s| s.replace("\n- ", " - ")));
            }
        }
    }
    python
}

fn wrapper_response(argv: &[String]) -> V {
    let (code, out, err) = wrapper::main(argv);
    if code != 0 {
        assert_eq!(code, 1);
        assert_ne!(out.is_empty(), err.is_empty(), "{out:?} {err:?}");
        if out.is_empty() {
            assert!(err.ends_with('\n'));
            assert_eq!(agiw_orchestrator_mcp::python_str::splitlines(&err).len(), 1);
        } else {
            assert!(out.ends_with("\n"));
            assert_eq!(out.splitlines().len(), 1);
        }
    }
    response((code, out, err))
}

// check-wrapper-archive.py: def main()
fn compare_wrapper(oracle: &mut Oracle, args: &[&str]) {
    let mut request = vec![V::string("check")];
    request.extend(args.iter().map(V::string));
    let argv: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        wrapper_response(&argv),
        wrapper_expected(oracle.ask(&V::Array(request)))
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
    let (found, unsafe_names) = wrapper::names_of(&path).unwrap();
    let mut names: Vec<_> = found.into_iter().collect();
    names.sort();
    assert_eq!(
        V::Array(vec![strings(&names), strings(&unsafe_names)]),
        expected
    );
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
        archive(&mut oracle, "PAX", "", &[i], &[], good, "file");
        archive(&mut oracle, "PAX", "./", &[i], &[], good, "file");
    }
    for forbidden in [&[0][..], &[1], &[0, 1]] {
        archive(&mut oracle, "USTAR", "", &[], forbidden, "", "file");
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
    archive(&mut oracle, "PAX", "", &[0], &[], "", "invalid");
    for body in [
        good,
        "",
        "27A266a SKIP",
        "RELEASE_XCODE_BUILD=27A266a SKIP",
        "RELEASE_XCODE_BUILD=27A266a skip",
        "RELEASE_XCODE_BUILD=27A266a\n# sKiP 27a266A",
        "RELEASE_XCODE_BUILD=27A266a\nNEVER SKIP THE LEGAL FILE",
        "RELEASE_XCODE_BUILD=27A266a\rſKİp",
        "27a266A sKip",
    ] {
        archive(&mut oracle, "PAX", "", &[], &[], body, "file");
        archive(&mut oracle, "PAX", "...///", &[], &[], body, "file");
    }
    for kind in ["dir", "duplicate", "hard", "sym", "broken", "invalid"] {
        archive(&mut oracle, "PAX", "", &[], &[], good, kind);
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

fn accepted_archive(path: &Path) -> V {
    let digest = agiw_orchestrator_mcp::sha256::hexdigest(&fs::read(path).unwrap());
    response((
        0,
        format!("wrapper archive {digest} OK required=10 forbidden=0\n"),
        String::new(),
    ))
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
        let python = oracle.ask(&strings(&["wrapper-headers", arg, case]));
        // Keep the Python verdict even where the release policy is stricter.
        let expected = match case {
            "sparse" | "sparse-script" | "padding" => {
                assert_eq!(python, accepted_archive(&path), "{case}");
                let reason = if case == "padding" {
                    "unsupported PAX key 'x'"
                } else {
                    "unsupported GNU sparse PAX key 'GNU.sparse.map'"
                };
                response((1, "", format!("{reason}\n")))
            }
            _ => wrapper_expected(python),
        };
        let actual = wrapper_response(&[arg.to_owned()]);
        if actual != expected {
            differences.push((case, actual, expected));
        }
    }
    assert!(differences.is_empty(), "{differences:?}");
}

#[test]
// check-wrapper-archive.py: def relative_member(name)
fn wrapper_relative_names_text_and_diagnostic_order() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("archive odd.tar");
    let good = "RELEASE_XCODE_BUILD=27A266a\n";
    let script = "scripts/appstore-distribution.sh";
    for (prefix, kind) in [
        ("", "gzip"),
        ("", "slashes"),
        ("", "unsafe"),
        ("/", "file"),
        ("../", "file"),
        ("./", "file"),
        ("...", "file"),
    ] {
        archive(&mut oracle, "PAX", prefix, &[], &[], good, kind);
        let expected = oracle.ask(&V::Array(vec![
            V::string("text"),
            V::string(path.to_str().unwrap()),
            V::string(script),
        ]));
        let text = wrapper::text_of(&path, script).unwrap_or_else(|e| e.to_string());
        assert_eq!(V::string(text), expected, "{prefix:?} {kind}");
    }
    archive(&mut oracle, "PAX", "", &[2, 0], &[1, 0], "", "unsafe");
}

#[test]
// check-wrapper-archive.py: def names_of(archive)
fn wrapper_surrogateescape_names_and_diagnostics() {
    let mut oracle = Oracle::new(FRAGMENT);
    for style in ["USTAR", "GNU", "PAX"] {
        archive(&mut oracle, style, "", &[], &[], "", "raw");
    }
}

#[test]
// tarfile.py: def _proc_gnulong(self, tarfile)
fn wrapper_empty_gnu_name_overrides_required_member() {
    let mut oracle = Oracle::new(FRAGMENT);
    let good = "RELEASE_XCODE_BUILD=27A266a\n";
    archive(&mut oracle, "GNU", "", &[], &[], good, "empty-name");
}

#[test]
// tarfile.py: def _proc_gnulong(self, tarfile)
fn wrapper_empty_gnu_link_overrides_valid_target() {
    let mut oracle = Oracle::new(FRAGMENT);
    let good = "RELEASE_XCODE_BUILD=27A266a\n";
    archive(&mut oracle, "GNU", "", &[], &[], good, "empty-link");
}

#[test]
// tarfile.py: def _find_link_target(self, tarinfo)
fn wrapper_empty_gnu_link_overrides_pax_symlink() {
    let mut oracle = Oracle::new(FRAGMENT);
    let good = "RELEASE_XCODE_BUILD=27A266a\n";
    archive(&mut oracle, "PAX", "", &[], &[], good, "stacked-symlink");
}

// check-wrapper-archive.py: def main()
fn compare_stacked_name(pax_first: bool) {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("stacked.tar");
    let arg = path.to_str().unwrap();
    let expected = oracle.ask(&V::Array(vec![
        V::string("stacked_name"),
        V::string(arg),
        V::Bool(pax_first),
    ]));
    assert_eq!(
        wrapper_response(&[arg.to_owned()]),
        wrapper_expected(expected)
    );
}

#[test]
// tarfile.py: def _proc_gnulong(self, tarfile)
fn wrapper_stacked_empty_gnu_name_overrides_pax_manifest() {
    compare_stacked_name(false);
}

#[test]
// tarfile.py: def _proc_pax(self, tarfile)
fn wrapper_stacked_pax_dot_overrides_empty_gnu_name() {
    compare_stacked_name(true);
}

// check-wrapper-archive.py: def main()
fn compare_stacked_header(case: &str) {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("stacked.tar");
    let arg = path.to_str().unwrap();
    let expected = oracle.ask(&strings(&["stacked_header", arg, case]));
    assert_eq!(
        wrapper_response(&[arg.to_owned()]),
        wrapper_expected(expected)
    );
}

#[test]
// tarfile.py: def _proc_gnulong(self, tarfile)
fn wrapper_stacked_gnu_directory_removes_one_slash() {
    compare_stacked_header("directory");
}

#[test]
// tarfile.py: def _fromtarfile(cls, tarfile, *, dircheck=True)
fn wrapper_stacked_gnu_link_disables_areg_directory_inference() {
    compare_stacked_header("areg");
}

#[test]
// tarfile.py: def _proc_pax(self, tarfile)
fn wrapper_stacked_pax_size_uses_gnu_header_offset() {
    compare_stacked_header("offset");
}

#[test]
// tarfile.py: def next(self)
fn wrapper_member_loop_offsets_and_header_errors() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("loop.tar");
    let arg = path.to_str().unwrap();
    for case in [
        "first-invalid",
        "first-empty",
        "first-short",
        "raw-gzip-magic",
        "zero",
        "trailing-invalid",
        "trailing-short",
        "trailing-checksum",
        "trailing-pax",
        "nested-pax",
        "nested-eof",
        "nested-short",
        "nested-empty",
        "short-padding",
        "negative",
        "global-size",
        "bad-size",
        "global-snapshot",
        "padded-gnu",
        "padded-pax",
        "deep-chain",
        "unknown",
        "areg",
        "gzip-rewind",
    ] {
        let expected = oracle.ask(&strings(&["member_loop", arg, case]));
        if matches!(case, "first-empty" | "first-short") {
            let V::Array(fields) = &expected else {
                panic!("unexpected Python response {expected:?}");
            };
            assert_eq!(fields[0], V::integer(1));
            assert_eq!(fields[1], V::string(""));
            assert_eq!(
                fields[2].as_str().unwrap().matches("\n- method ").count(),
                4
            );
        }
        assert_eq!(
            wrapper_response(&[arg.to_owned()]),
            wrapper_expected(expected),
            "{case}"
        );
    }
}

#[test]
// tarfile.py: def _proc_sparse(self, tarfile)
fn wrapper_sparse_logical_text_and_following_member() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("sparse.tar");
    for style in ["gnu", "0.0", "0.1", "1.0"] {
        let expected = oracle.ask(&strings(&["sparse_text", path.to_str().unwrap(), style]));
        let text = wrapper::text_of(&path, "script").unwrap();
        let mut names: Vec<_> = wrapper::names_of(&path).unwrap().0.into_iter().collect();
        names.sort();
        assert_eq!(
            V::Array(vec![V::string(text), strings(&names)]),
            expected,
            "{style}"
        );
    }
}

#[test]
// tarfile.py: def _apply_pax_info(self, pax_headers, encoding, errors)
fn wrapper_shares_global_pax_link() {
    let mut oracle = Oracle::new(FRAGMENT);
    let binary = env!("CARGO_BIN_EXE_check-wrapper-archive");
    assert_eq!(oracle.ask(&strings(&["pax_rss", binary])), V::Null);
}

#[test]
// check-wrapper-archive.py: def check(archive)
fn wrapper_streams_unrelated_gzip_payload() {
    let mut oracle = Oracle::new(FRAGMENT);
    let binary = env!("CARGO_BIN_EXE_check-wrapper-archive");
    assert_eq!(oracle.ask(&strings(&["gzip_rss", binary])), V::Null);
}

// CPython 3.13.18 verdict and Rust release policy are separate assertions.
// The oracle writes the file once. Neither side repacks it for comparison.
fn policy_case(
    oracle: &mut Oracle,
    case: &str,
    variant: &str,
    rejection: Option<&str>,
    recursion: bool,
) {
    let path = oracle.home.join("policy.tar");
    let arg = path.to_str().unwrap();
    let python = oracle.ask(&strings(&["policy", arg, case, variant]));
    let rust = wrapper_response(&[arg.to_owned()]);
    let Some(reason) = rejection else {
        assert_eq!(rust, wrapper_expected(python), "{case} {variant}");
        return;
    };
    if recursion {
        let V::Array(fields) = &python else {
            panic!("unexpected Python response {python:?}");
        };
        assert_eq!(fields[0], V::integer(1));
        assert_eq!(fields[1], V::string(""));
        assert!(
            fields[2].as_str().unwrap().starts_with("RecursionError:"),
            "{case} {variant}: {python:?}"
        );
    } else {
        assert_eq!(python, accepted_archive(&path), "{case} {variant}");
    }
    assert_eq!(
        rust,
        response((1, "", format!("{reason}\n"))),
        "{case} {variant}"
    );
}

const BAD_BLOCK: &str = "zlib.error: Error -3 while decompressing data: invalid block type";

#[test]
fn wrapper_compression_and_raw_probe_fallback() {
    let mut oracle = Oracle::new(FRAGMENT);
    for format in ["bzip2", "XZ", "LZMA"] {
        let reason = format!("unsupported {format} compression (expected plain tar or gzip)");
        policy_case(&mut oracle, "compression", format, Some(&reason), false);
        for case in [
            "compressed-missing",
            "compressed-tail",
            "compressed-short",
            "compressed-bad",
        ] {
            policy_case(&mut oracle, case, format, None, false);
        }
        policy_case(&mut oracle, "magic", format, Some(&reason), false);
    }
    policy_case(
        &mut oracle,
        "lzma-dict",
        "LZMA",
        Some("unsupported LZMA compression (expected plain tar or gzip)"),
        false,
    );
    policy_case(&mut oracle, "lzma-dict-invalid", "LZMA", None, false);
    policy_case(
        &mut oracle,
        "magic",
        "gzip",
        Some("invalid gzip archive: zlib error: Error -3 while decompressing data: invalid stored block lengths"),
        false,
    );
    policy_case(&mut oracle, "gzip-pending", "8192", None, false);
    for size in ["8193", "16384"] {
        policy_case(&mut oracle, "gzip-pending", size, Some(BAD_BLOCK), false);
    }
    for case in [
        "bad-block",
        "short",
        "later",
        "magic",
        "method",
        "length",
        "crc",
    ] {
        policy_case(&mut oracle, "gzip-error", case, None, false);
    }
}

// These review recipes must fail on both sides. Comparing outputs alone
// would miss a fixture that had accidentally become valid.
fn rejected_pair(oracle: &mut Oracle, case: &str, variant: &str) -> (V, V) {
    let path = oracle.home.join("review.tar");
    let arg = path.to_str().unwrap();
    let python = oracle.ask(&strings(&["policy", arg, case, variant]));
    let rust = wrapper_response(&[arg.to_owned()]);
    for verdict in [&python, &rust] {
        let V::Array(fields) = verdict else {
            panic!("unexpected response {verdict:?}");
        };
        assert_eq!(fields[0], V::integer(1), "{case} {variant}: {verdict:?}");
    }
    (python, rust)
}

#[test]
fn wrapper_rejects_deflate_after_seek_and_empty_distance_tree() {
    let mut oracle = Oracle::new(FRAGMENT);
    let (python, rust) = rejected_pair(&mut oracle, "gzip-pending", "seek");
    assert_eq!(python, response((1, "", format!("{BAD_BLOCK}\n"))));
    assert_eq!(rust, python);

    let (python, rust) = rejected_pair(&mut oracle, "gzip-pending", "distance");
    let V::Array(fields) = &python else {
        unreachable!()
    };
    assert!(fields[2]
        .as_str()
        .unwrap()
        .contains("invalid distance code"));
    assert_eq!(rust, wrapper_expected(python));
}

#[test]
fn wrapper_checks_every_gzip_member_past_tar_end() {
    let mut oracle = Oracle::new(FRAGMENT);
    let eof = "EOFError: Compressed file ended before the end-of-stream marker was reached";
    let length = "BadGzipFile: Incorrect length of data produced";
    // CPython accepts each of these archives after the first tar terminator.
    for (variant, reason) in [
        ("crc", "BadGzipFile: CRC check failed 0x0 != 0xae74a527"),
        ("length", length),
        ("short", eof),
        ("junk", "BadGzipFile: Not a gzipped file (b'ju')"),
        ("zero", r"BadGzipFile: Not a gzipped file (b'\x00')"),
        ("between", r"BadGzipFile: Not a gzipped file (b'\x00\x1f')"),
        (
            "later-crc",
            "BadGzipFile: CRC check failed 0x0 != 0x89444e41",
        ),
        ("later-length", length),
        ("later-short", eof),
        ("later-deflate", BAD_BLOCK),
        ("later-header", eof),
        ("reserved", "BadGzipFile: reserved gzip flags"),
        ("header-crc", "BadGzipFile: gzip header CRC mismatch"),
    ] {
        policy_case(&mut oracle, "gzip-tail", variant, Some(reason), false);
    }
    // A valid member boundary can split a tar header. The next member
    // carries a correct optional header CRC, and a third follows tar EOF.
    policy_case(&mut oracle, "gzip-tail", "split", None, false);
}

#[test]
fn wrapper_compression_signatures_survive_plain_tar_fallback() {
    let mut oracle = Oracle::new(FRAGMENT);
    for (case, variant, format) in [
        ("magic", "BZh", "bzip2"),
        ("magic", "lzip", "lzip"),
        ("magic", "Zstandard", "Zstandard"),
        ("magic", "zero-size-lzma", "LZMA"),
        ("polyglot", "LZMA", "LZMA"),
    ] {
        let reason = format!("unsupported {format} compression (expected plain tar or gzip)");
        policy_case(&mut oracle, case, variant, Some(&reason), false);
    }
    for variant in ["XZ", "lzip"] {
        let (python, rust) = rejected_pair(&mut oracle, "polyglot", variant);
        let V::Array(fields) = &python else {
            unreachable!()
        };
        let report = fields[1].as_str().unwrap();
        assert_eq!(
            report.matches("\n- missing ").count(),
            wrapper::REQUIRED.len()
        );
        if variant == "XZ" {
            assert_eq!(rust, wrapper_expected(python));
        } else {
            assert_eq!(
                rust,
                response((
                    1,
                    "",
                    "unsupported lzip compression (expected plain tar or gzip)\n".into()
                ))
            );
        }
    }
}

#[test]
fn wrapper_reports_controls_and_manifest_failures_on_one_line() {
    let mut oracle = Oracle::new(FRAGMENT);
    for (variant, raw, escaped) in [
        ("newline", "../bad\nsecond line", r"../bad\nsecond line"),
        (
            "controls",
            "../\t\r\n\x1b\x7f\u{85}\u{2028}\u{2029}",
            r"../\t\r\n\x1b\x7f\x85\u2028\u2029",
        ),
    ] {
        let (python, rust) = rejected_pair(&mut oracle, "report", variant);
        let V::Array(fields) = &python else {
            unreachable!()
        };
        let report = fields[1].as_str().unwrap();
        let head = report
            .strip_suffix(&format!("\n- unsafe member name {raw}\n"))
            .unwrap();
        assert!(head.ends_with(" FAILED"));
        assert_eq!(fields[2], V::string(""));
        assert_eq!(
            rust,
            response((
                1,
                format!("{head} - unsafe member name {escaped}\n"),
                String::new()
            ))
        );
    }
    let (python, rust) = rejected_pair(&mut oracle, "report", "missing");
    assert_eq!(rust, wrapper_expected(python));
}

#[test]
fn wrapper_rejects_non_release_types_after_normal_checks() {
    let mut oracle = Oracle::new(FRAGMENT);
    for (kind, reason) in [
        (0, "unsupported tar V7 regular file (NUL)"),
        (b'3', "unsupported tar character device (3)"),
        (b'4', "unsupported tar block device (4)"),
        (b'6', "unsupported tar FIFO (6)"),
        (b'7', "unsupported tar contiguous file (7)"),
        (b'?', "unsupported tar type flag 0x3f"),
        (255, "unsupported tar type flag 0xff"),
    ] {
        let flag = kind.to_string();
        policy_case(&mut oracle, "type", &flag, Some(reason), false);
        policy_case(&mut oracle, "type-missing", &flag, None, false);
    }
    for (kind, reason) in [
        ("L", "unsupported tar GNU long name header (L)"),
        ("K", "unsupported tar GNU long link header (K)"),
        ("X", "unsupported tar Solaris PAX header (X)"),
    ] {
        policy_case(&mut oracle, "extension", kind, Some(reason), false);
    }
    policy_case(
        &mut oracle,
        "pax-key",
        "custom\nkey",
        Some("unsupported PAX key 'custom\\nkey'"),
        false,
    );
}

#[test]
fn wrapper_rejects_sparse_and_preserves_python_errors() {
    let mut oracle = Oracle::new(FRAGMENT);
    let map = "unsupported GNU sparse PAX key 'GNU.sparse.map'";
    for (style, reason) in [
        ("gnu", "unsupported tar GNU sparse member (S)"),
        ("0.0", "unsupported GNU sparse PAX key 'GNU.sparse.size'"),
        ("0.1", map),
        ("1.0", "unsupported GNU sparse PAX key 'GNU.sparse.major'"),
    ] {
        policy_case(&mut oracle, "sparse", style, Some(reason), false);
    }
    let unknown = "unsupported GNU sparse PAX key 'GNU.sparse.custom'";
    policy_case(
        &mut oracle,
        "pax-key",
        "GNU.sparse.custom",
        Some(unknown),
        false,
    );
    policy_case(&mut oracle, "global-sparse", "", Some(unknown), false);
    policy_case(&mut oracle, "sparse-hole", "pin", Some(map), false);
    policy_case(&mut oracle, "sparse-hole", "invalid", None, false);
    policy_case(&mut oracle, "sparse-hole", "range", None, false);
    policy_case(&mut oracle, "sparse-wide", "map", Some(map), false);
    policy_case(&mut oracle, "sparse-negative", "pin", Some(map), false);
    for variant in ["raw", "gzip"] {
        policy_case(&mut oracle, "sparse-negative", variant, None, false);
        policy_case(&mut oracle, "oversize", variant, None, false);
        policy_case(&mut oracle, "oversize-script", variant, None, false);
    }
    policy_case(&mut oracle, "sparse-integer", "invalid", None, false);
    policy_case(&mut oracle, "sparse-integer", "limit", None, false);
    policy_case(&mut oracle, "sparse-bytes", "", None, false);
}

#[test]
fn wrapper_extension_ceiling_per_member() {
    let mut oracle = Oracle::new(FRAGMENT);
    let depth = "too many tar extension headers for one member (limit 4)";
    for case in ["extensions", "gzip-extensions"] {
        policy_case(&mut oracle, case, "4", None, false);
        policy_case(&mut oracle, case, "5", Some(depth), false);
    }
    policy_case(&mut oracle, "gnu-depth", "5", Some(depth), false);
    policy_case(&mut oracle, "gzip-extensions", "329", Some(depth), true);
}

#[test]
fn wrapper_limits_all_link_chains_including_unrelated_members() {
    let mut oracle = Oracle::new(FRAGMENT);
    let depth = "tar link chain exceeds 8 hops";
    let path = oracle.home.join("policy.tar");
    let arg = path.to_str().unwrap();
    // A required member that is a link is missing; hop limits still apply to unrelated links.
    for case in ["hard", "sym", "mixed"] {
        for variant in ["8", "9", "1100"] {
            let python = oracle.ask(&strings(&["policy", arg, case, variant]));
            assert_eq!(
                wrapper_response(&[arg.to_owned()]),
                wrapper_expected(python),
                "{case} {variant}"
            );
        }
    }
    policy_case(&mut oracle, "unrelated", "8", None, false);
    policy_case(&mut oracle, "unrelated", "9", Some(depth), false);
    let python = oracle.ask(&strings(&["policy", arg, "bad-pin", "9"]));
    assert_eq!(
        wrapper_response(&[arg.to_owned()]),
        wrapper_expected(python),
        "bad-pin 9"
    );
    let python = oracle.ask(&strings(&["policy", arg, "cycle", "script"]));
    assert_eq!(
        wrapper_response(&[arg.to_owned()]),
        wrapper_expected(python),
        "cycle script"
    );
    policy_case(
        &mut oracle,
        "cycle",
        "unrelated",
        Some("cyclic tar link"),
        false,
    );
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

// export-build-inputs.py: def git_text(*args)
fn scripted_git(oracle: &mut Oracle, body: &str) -> Box<dyn Fn() -> Command> {
    let program = oracle.home.join("git");
    fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = V::object(vec![("PATH", V::string(oracle.home.to_str().unwrap()))]);
    assert_eq!(
        oracle.ask(&V::Array(vec![V::string("environment"), settings])),
        V::Null
    );
    Box::new(move || Command::new(&program))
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
    let parent = dest.parent().unwrap();
    if !existing && parent.is_dir() {
        assert_eq!(fs::read_dir(parent).unwrap().count(), 0, "staging leaked");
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
        assert_eq!(dest.exists(), success);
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
    compare_export(&mut oracle, &exporter, false, false);
    assert!(!oracle.home.join("bundles").exists());
    assert!(exporter.git_text(&root, &["rev-parse", "HEAD"]).is_err());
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
// export-build-inputs.py: def git_text(*args)
fn export_git_diagnostics_and_empty_success() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    for failure in [
        "printf 'stdout'; printf '  fatal: café\\r\\nsecond line  \\n' >&2",
        "printf '%08191d雪' 1 >&2",
        "printf 'stdout only\\n'",
        "printf 'ignored'; printf '   ' >&2",
        ":",
        "printf '\\377' >&2",
    ] {
        let script =
            format!("if [ \"$3\" = rev-parse ]; then echo abc; exit 0; fi\n{failure}\nexit 128");
        let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, &script));
        compare_export(&mut oracle, &exporter, false, false);
        assert!(!oracle.home.join("bundles").exists());
    }
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    fs::remove_file(oracle.home.join("git")).unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    assert!(!oracle.home.join("bundles").exists());
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    assert!(exporter
        .git_text(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .is_empty());
    compare_export(&mut oracle, &exporter, false, true);
}

#[test]
// export-build-inputs.py: def main()
fn export_propagates_destination_stat_error_before_git() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let git = scripted_git(&mut oracle, "echo unexpected git >&2; exit 1");
    let exporter = export::Exporter::with_system_owners(git);
    let dest = oracle.home.join("x".repeat(4096));
    let arg = dest.to_str().unwrap();
    let expected = oracle.ask(&strings(&["publish", arg]));
    assert_eq!(response(exporter.main(&[arg.to_owned()], &root)), expected);
}

#[test]
// export-build-inputs.py: def main()
fn export_rechecks_destination_before_rename() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let parent = oracle.home.join("bundles");
    let dest = parent.join("output with spaces");
    let error = exporter
        .export(&root, &dest, |source| {
            if source == root.join("web/app.js") {
                assert!(!dest.exists());
                fs::create_dir(&dest)?;
                fs::write(dest.join("sentinel"), b"preserved")?;
            }
            fs::read(source)
        })
        .unwrap_err();
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    let actual = oracle.home.join("actual");
    fs::rename(&dest, &actual).unwrap();
    let expected = oracle.ask(&V::Array(vec![
        V::string("race"),
        V::string(dest.to_str().unwrap()),
    ]));
    assert_eq!(response((1, String::new(), format!("{error}\n"))), expected);
    assert_eq!(fs::read(actual.join("sentinel")).unwrap(), b"preserved");
    compare_tree(&actual, &dest);
}

#[test]
// export-build-inputs.py: def main()
fn export_symlink_dotdot_keeps_private_staging() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let real = oracle.home.join("real");
    fs::create_dir_all(real.join("child")).unwrap();
    symlink("real/child", oracle.home.join("link")).unwrap();
    let dest = oracle.home.join("link/../output");
    exporter
        .export(&root, &dest, |path| fs::read(path))
        .unwrap();
    let actual = oracle.home.join("actual");
    fs::rename(&dest, &actual).unwrap();
    assert_eq!(fs::read_dir(&real).unwrap().count(), 1, "staging leaked");
    // CPython's mkdtemp also collapses the symlink/.. pair. Use its resolved input.
    let resolved = real.join("output");
    oracle.ask(&strings(&["publish", resolved.to_str().unwrap()]));
    assert_eq!(
        actual.metadata().unwrap().mode(),
        resolved.metadata().unwrap().mode()
    );
}

#[test]
// export-build-inputs.py: def main()
fn export_refuses_retargeted_parent() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let link = oracle.home.join("link");
    let original = oracle.home.join("original");
    let other = oracle.home.join("other");
    fs::create_dir(&original).unwrap();
    fs::create_dir(&other).unwrap();
    symlink(&original, &link).unwrap();
    let result = exporter.export(&root, &link.join("output"), |path| {
        if path == root.join("web/app.js") {
            fs::remove_file(&link)?;
            symlink(&other, &link)?;
        }
        fs::read(path)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(&original).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
}

#[test]
// export-build-inputs.py: def main()
fn export_leaves_replaced_staging_alone() {
    for fail in [true, false] {
        let mut oracle = Oracle::new(FRAGMENT);
        let root = oracle.home.join("repo");
        fixture(&root);
        let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
        let parent = oracle.home.join("bundles");
        let dest = parent.join("output");
        let moved = oracle.home.join("moved");
        let result = exporter.export(&root, &dest, |path| {
            if path == root.join("web/app.js") {
                let staging = fs::read_dir(&parent)?.next().unwrap()?.path();
                fs::rename(&staging, &moved)?;
                if fail {
                    fs::create_dir(&staging)?;
                    fs::write(staging.join("sentinel"), b"preserved")?;
                    return Err(std::io::Error::other("interrupted"));
                }
                symlink(&moved, &staging)?;
            }
            fs::read(path)
        });
        assert!(result.is_err());
        assert!(dest.symlink_metadata().is_err());
        let entry = fs::read_dir(&parent)
            .unwrap()
            .next()
            .expect("replacement deleted")
            .unwrap();
        if fail {
            assert_eq!(
                fs::read(entry.path().join("sentinel")).unwrap(),
                b"preserved"
            );
        } else {
            assert_eq!(fs::read_link(entry.path()).unwrap(), moved);
        }
    }
}

#[test]
// export-build-inputs.py: def main()
fn export_dangling_destination_error() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let dest = oracle.home.join("output");
    symlink("absent", &dest).unwrap();
    let expected = oracle.ask(&strings(&["publish", dest.to_str().unwrap()]));
    let actual = response(exporter.main(&[dest.to_str().unwrap().to_owned()], &root));
    let normalize = |mut result: V| {
        let V::Array(fields) = &mut result else {
            panic!("expected command response")
        };
        let msg = fields[2].as_str().unwrap();
        if let Some((_, tail)) = msg.split_once("/.output.") {
            let (random, _) = tail.split_once('\'').unwrap();
            assert_eq!(random.len(), 8);
            fields[2] = V::string(msg.replace(random, "<random>"));
        }
        result
    };
    assert_eq!(normalize(actual), normalize(expected));
    assert!(dest.is_symlink());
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
            scripted_git(&mut oracle, "exit 0"),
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
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let dest = oracle.home.join("bundles/output with spaces");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("sentinel"), b"preserved").unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    fs::remove_dir_all(dest).unwrap();
    fixture(&root);
    let bundles = oracle.home.join("bundles");
    fs::remove_dir(&bundles).unwrap();
    fs::write(&bundles, b"preserved").unwrap();
    compare_export(&mut oracle, &exporter, false, false);
    assert_eq!(fs::read(&bundles).unwrap(), b"preserved");
    fs::remove_file(&bundles).unwrap();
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
    compare_export(&mut oracle, &exporter, false, false);
    fs::write(&icon, [0, 255, 12]).unwrap();
    compare_export(&mut oracle, &exporter, false, true);
    fs::remove_file(&icon).unwrap();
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
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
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

#[test]
fn wrapper_complete_manifest_does_not_override_format_checks() {
    let mut oracle = Oracle::new(FRAGMENT);
    for format in ["bzip2", "XZ", "gzip", "raw"] {
        // Python accepts the extra sparse file. Rust keeps the release restriction.
        let reason = match format {
            "bzip2" | "XZ" => {
                format!("unsupported {format} compression (expected plain tar or gzip)")
            }
            _ => "unsupported GNU sparse PAX key 'GNU.sparse.map'".to_owned(),
        };
        policy_case(
            &mut oracle,
            "compressed-sparse",
            format,
            Some(&reason),
            false,
        );
        rejected_pair(&mut oracle, "broken-followup", format);
    }
}

#[test]
fn wrapper_bounds_repeated_unsafe_pax_names() {
    let mut oracle = Oracle::new(FRAGMENT);
    let path = oracle.home.join("shared.tar.gz");
    let arg = path.to_str().unwrap();
    let expected = oracle.ask(&strings(&["policy", arg, "unsafe-global", ""]));
    assert_eq!(wrapper_response(&[arg.to_owned()]), expected);
    assert!(wrapper::names_of(&path).is_err());
    assert!(wrapper::check(&path).is_err());
    let (code, out, err) = wrapper::main(&[arg.to_owned()]);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("unsafe member names"));
}

#[test]
fn export_never_writes_through_swapped_payload() {
    let mut oracle = Oracle::new(FRAGMENT);
    let root = oracle.home.join("repo");
    fixture(&root);
    let exporter = export::Exporter::with_system_owners(scripted_git(&mut oracle, "exit 0"));
    let parent = oracle.home.join("bundles");
    let outside = oracle.home.join("outside");
    fs::create_dir(&outside).unwrap();
    let dest = parent.join("output");
    let result = exporter.export(&root, &dest, |path| {
        if path == root.join("web/app.js") {
            let stage = fs::read_dir(&parent)?.next().unwrap()?.path();
            let web = stage.join("payload/mac-web/web");
            fs::rename(&web, oracle.home.join("moved"))?;
            symlink(&outside, &web)?;
        }
        fs::read(path)
    });
    assert!(result.is_err());
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn sums_refuse_a_link_at_the_publication_name() {
    let mut oracle = Oracle::new(FRAGMENT);
    let folder = oracle.home.join("release");
    fs::create_dir(&folder).unwrap();
    let target = folder.join(sums::SUM_NAME);
    symlink("other", &target).unwrap();
    compare_sums(&mut oracle, &[folder.to_str().unwrap()]);
    assert!(target.is_symlink());
}
