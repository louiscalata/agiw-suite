mod checkout;
mod fuzz_support;
#[path = "cli_support/isolated.rs"]
mod isolated;
mod l15;
use agiw_orchestrator_mcp::{
    argparse::Parsed,
    bundle_nisi as bundle,
    json::{self, Value as V},
};
use fuzz_support::{soup, XorShift64Star};
use std::{
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn path_value(path: &Path) -> V {
    V::string(path.to_str().expect("path"))
}

// bundle_nisi.py: def main()
fn run(op: &str, args: &[V]) -> Result<(V, String, String), bundle::Error> {
    let args: Vec<_> = args
        .iter()
        .map(|v| match v {
            V::String(s) => s.as_str().unwrap().to_owned(),
            _ => panic!("argument"),
        })
        .collect();
    let value = match op {
        "main" => {
            let Parsed::Exit {
                code,
                stdout,
                stderr,
            } = bundle::main(&args[1..], Some(&args[0]), checkout::root())
            else {
                panic!("exit")
            };
            return Ok((V::integer(code.into()), stdout, stderr));
        }
        "resource_inputs" => V::Array(
            bundle::resource_inputs(checkout::root())?
                .iter()
                .map(|p| path_value(p))
                .collect(),
        ),
        "_no_symlink_components" => {
            bundle::no_symlink_components(Path::new(&args[0]))?;
            V::Null
        }
        "verify" => bundle::verify(Path::new(&args[0]))?,
        "verify_raw" => bundle::verify(&Path::new(&args[0]).join(OsString::from_vec(vec![0xff])))?,
        "copy_bundle" => {
            let target = Path::new(&args[0]);
            let result = bundle::copy_bundle(target, Path::new(&args[1]))?;
            let mut paths = bundle::resource_inputs(checkout::root())?;
            paths.sort();
            let modes = paths
                .iter()
                .map(|p| {
                    let path = target.join(
                        p.strip_prefix(bundle::source(checkout::root()))
                            .expect("payload"),
                    );
                    V::integer(
                        (path.metadata().expect("copied").permissions().mode() & 0o777).into(),
                    )
                })
                .collect();
            fs::remove_dir_all(target).expect("cleanup");
            V::Array(vec![result, V::Array(modes)])
        }
        _ => panic!("unknown function"),
    };
    Ok((value, String::new(), String::new()))
}

// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn traversal_destination(temp: &l15::Temp) -> PathBuf {
    let child = temp.0.canonicalize().expect("private root").join("child");
    fs::create_dir(&child).expect("nested directory");
    child.join("../out")
}

#[test]
// bundle_nisi.py: def copy_bundle(destination, source=SOURCE)
fn traversal_refusal_cannot_write_outside_fixture() {
    let temp = l15::Temp::new();
    let target = traversal_destination(&temp);
    assert_eq!(
        target
            .parent()
            .expect("parent")
            .canonicalize()
            .expect("resolved parent"),
        temp.0.canonicalize().expect("private root")
    );
    let error =
        bundle::copy_bundle(&target, &bundle::source(checkout::root())).expect_err("traversal");
    assert_eq!(error.code, "VALUEERROR");
    assert_eq!(error.message, "Traversal path refused");
    assert!(!target.try_exists().expect("destination absent"));
}

#[test]
// bundle_nisi.py: def main()
fn deleted_cwd_destination() {
    if let Some(expected) = isolated::input() {
        let gone = std::env::current_dir().unwrap().join("gone");
        fs::create_dir(&gone).unwrap();
        std::env::set_current_dir(&gone).unwrap();
        fs::remove_dir(gone).unwrap();
        bundle::verify(&bundle::source(checkout::root())).expect("absolute source");
        let args = ["80", "--destination", "relative-out"].map(V::string);
        let (code, out, err) = run("main", &args).unwrap();
        assert_eq!(
            V::Array(vec![code, V::Null, V::Null, V::string(out), V::string(err)]),
            expected
        );
        return;
    }
    let output = l15::oracle(
        include_str!("bundle_nisi.pyfragment"),
        r#"[["deleted_cwd", ["80", "--destination", "relative-out"]]]"#,
    );
    let expected = json::loads_with_message(&output).unwrap();
    let home = l15::Temp::new();
    isolated::run(&home.0, home.0.to_str().unwrap(), &expected, None);
}

#[test]
// bundle_nisi.py: def main()
fn bundle_parity() {
    let temp = l15::Temp::new();
    let traversal = l15::Temp::new();
    let root = temp.0.canonicalize().expect("root").join("bundle");
    fs::create_dir(&root).expect("bundle directory");
    let valid = bundle::source(checkout::root());
    let link = root.join("link");
    symlink(&root, &link).expect("link");
    let mut cases = vec![];
    let mut add =
        |op: &str, args: Vec<V>| cases.push(V::Array(vec![V::string(op), V::Array(args)]));
    add("resource_inputs", vec![]);
    fs::create_dir(root.join("\u{fffd}")).expect("distinct UTF-8 directory");
    add("verify_raw", vec![path_value(&root)]);
    for path in [
        valid.clone(),
        link.clone(),
        link.join(""),
        link.join("."),
        link.join("child"),
        root.join("../other"),
        root.join("absent"),
    ] {
        add("_no_symlink_components", vec![path_value(&path)]);
        add("verify", vec![path_value(&path)]);
    }
    for path in [
        root.join("out"),
        root.clone(),
        root.join("absent/out"),
        link.join("out"),
        traversal_destination(&traversal),
    ] {
        add("copy_bundle", vec![path_value(&path), path_value(&valid)]);
    }
    for mode in [
        "tamper",
        "extra",
        "extra-dir",
        "file-link",
        "dir-link",
        "missing",
        "manifest",
        "manifest-link",
        "no-manifest",
    ] {
        let target = root.join(mode);
        bundle::copy_bundle(&target, &valid).expect("fixture copy");
        let file = target.join("package/index.mjs");
        let manifest = target.join("manifest.json");
        match mode {
            "tamper" => fs::write(&file, "changed"),
            "extra" => fs::write(target.join("unexpected"), ""),
            "extra-dir" => fs::create_dir(target.join("unexpected")),
            "file-link" => {
                fs::remove_file(&file).expect("remove");
                symlink(valid.join("package/index.mjs"), &file)
            }
            "dir-link" => symlink(valid.join("package"), target.join("unexpected")),
            "missing" => fs::remove_file(&file),
            "manifest" => fs::write(&manifest, "{}"),
            "manifest-link" => {
                fs::remove_file(&manifest).expect("remove");
                symlink(valid.join("manifest.json"), manifest)
            }
            "no-manifest" => fs::remove_file(manifest),
            _ => unreachable!(),
        }
        .expect("mutation");
        add("verify", vec![path_value(&target)]);
        add(
            "copy_bundle",
            vec![path_value(&root.join("refused")), path_value(&target)],
        );
    }
    for flag in [
        "--verify",
        "--help",
        "--list-inputs",
        "--destination",
        "--v",
        "--unknown",
    ] {
        add("main", vec![V::string("80"), V::string(flag)]);
    }
    add("main", vec![V::string("80")]);
    add(
        "main",
        vec![
            V::string("80"),
            V::string("--destination"),
            path_value(&root),
        ],
    );
    let copy = root.join("cli-copy");
    add(
        "main",
        vec![
            V::string("80"),
            V::string("--destination"),
            path_value(&copy),
        ],
    );
    let (seed, count) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let columns = (rng.below(120) + 24).to_string();
        let unknown = format!("--x{}", soup(&mut rng, 3));
        let flag = *rng.choice(&[
            "--h",
            "-h",
            "--bad",
            "--verify=false",
            "--list",
            "--d",
            "--",
            "--v",
            &unknown,
        ]);
        add("main", vec![V::string(columns), V::string(flag)]);
    }
    let mut expected = vec![];
    for case in &cases {
        let V::Array(fields) = case else {
            unreachable!()
        };
        let [V::String(op), V::Array(args)] = fields.as_slice() else {
            unreachable!()
        };
        let row = match run(op.as_str().unwrap(), args) {
            Ok((result, out, err)) => {
                vec![result, V::Null, V::Null, V::string(out), V::string(err)]
            }
            Err(error) => vec![
                V::Null,
                V::string(error.code),
                V::string(error.message),
                V::string(""),
                V::string(""),
            ],
        };
        expected.push(V::Array(row));
    }
    bundle::verify(&copy).expect("copied from CLI");
    fs::remove_dir_all(&copy).expect("cleanup");
    assert!(!root.join("refused").exists());
    assert!(!root.read_dir().expect("root").any(|e| e
        .expect("entry")
        .file_name()
        .to_string_lossy()
        .starts_with(".nisi-stage-")));
    let output = l15::oracle(
        include_str!("bundle_nisi.pyfragment"),
        &json::dumps(&V::Array(cases.clone()), json::DUMPS_COMPACT),
    );
    assert_eq!(output.lines().count(), cases.len());
    for ((case, result), line) in cases.iter().zip(expected).zip(output.lines()) {
        assert_eq!(
            json::loads(line, json::LOADS),
            json::Parsed::Value(result),
            "{case:?}"
        );
    }
}

#[test]
// bundle_nisi.py: def main() -> int
fn checkout_matches_module_directory() {
    let temp = l15::Temp::new();
    let root = temp.0.canonicalize().unwrap();
    let module = root.join("bundle_nisi.py");
    fs::copy(checkout::root().join("bundle_nisi.py"), &module).unwrap();
    fs::copy(
        checkout::root().join("pyproject.toml"),
        root.join("pyproject.toml"),
    )
    .unwrap();
    let expected = l15::oracle(
        include_str!("bundle_nisi_checkout.pyfragment"),
        module.to_str().unwrap(),
    );
    let nested = root.join("nested");
    let binary = nested.join("target/release/program");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, []).unwrap();
    let link = root.join("program-link");
    symlink(&binary, &link).unwrap();
    let check = |project: &str, marker: bool| {
        fs::write(nested.join("pyproject.toml"), project).unwrap();
        let other = nested.join("bundle_nisi.py");
        if marker {
            fs::write(&other, []).unwrap();
        } else if other.exists() {
            fs::remove_file(other).unwrap();
        }
        let checkout = agiw_orchestrator_mcp::checkout::checkout_root(Ok(link.clone()));
        assert_eq!(
            bundle::source(&checkout),
            Path::new(&expected),
            "{project:?} marker={marker}"
        );
    };
    check("[project]\nname = 'other'\n", true);
    check("[project]\nname = 'agiw'\n", false);
    check("[tool.other]\nname = 'agiw'\n", true);
    check(
        "[project]\nname = 'agiw-other'\n[project.urls]\nname = 'agiw'\n",
        true,
    );
    check("# [project]\n# name = 'agiw'\n", true);
    check("[project]\nname = 'agiw' junk\n", true);
    check("[project]\nname = 'agiw'\nname = 'other'\n", true);
    check("notes = '''\n[project]\nname = 'agiw'\n'''\n", true);
    check("[project] invalid\nname = 'agiw'\n", true);
    check("\"project.name\" = 'agiw'\n", true);
    let (seed, count) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    for _ in 0..count {
        let section = rng.choice(&["project", "project.urls", "tool.agiw"]);
        let name = rng.choice(&["agiw", "AGIW", "agiw-tool", "elsewhere"]);
        let quote = rng.choice(&["'", "\""]);
        let project = format!("[ {section} ]\nname={quote}{name}{quote} # agiw\n");
        check(
            &project,
            (*section != "project" || *name != "agiw") && rng.below(2) == 0,
        );
    }
}
