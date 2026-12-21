use super::{check, corpus, manifest_args, odd};

#[test]
// package-release.sh: PY, monitor_server, app, cargo_version, rustc_version, *inputs) = sys.argv[1:]
fn leading_arguments() {
    let args = manifest_args("0", "1.2.3", "rust");
    for count in 14..=18 {
        check("release-manifest", "arity", &args[..count], &[]);
    }
}

#[test]
// package-release.sh: PY, inputs.extend(str(path.relative_to(frozen)) for path in (frozen / 'rust').rglob('*') if path.is_file())
fn sources_and_binaries() {
    for server in ["python", "rust", "other"] {
        let mut args = manifest_args("1", "1.2.3", server);
        args.extend(["plain", "rust/z", "rust/z", "./rust/z", "sub/run", "plain"]);
        check("release-manifest", "files", &args, &[]);
        check("release-manifest", "linked-roots", &args, &[]);
        let mut args = manifest_args("0", "1.2.3", server);
        args.push("plain");
        for case in [
            "missing-rust",
            "file-rust",
            "missing-bin",
            "empty-bin",
            "file-bin",
            "bin-folder",
            "bin-dir-link",
            "bin-dangling",
        ] {
            check("release-manifest", case, &args, &[]);
        }
        args.push("absent");
        check("release-manifest", "missing-bin", &args, &[]);
    }
}

#[test]
// package-release.sh: PY, hashlib.sha256(path.read_bytes()).hexdigest()
fn seeded_rust_files() {
    let (mut rng, count) = corpus(16);
    for _ in 0..count {
        let name = odd(&mut rng);
        let version = odd(&mut rng);
        let source = format!("rust/crate/src/{name}");
        let mut args = manifest_args("1", &version, "rust");
        args.extend([source.as_str(), "plain", &name]);
        check("release-manifest", "odd", &args, &[]);
    }
}
