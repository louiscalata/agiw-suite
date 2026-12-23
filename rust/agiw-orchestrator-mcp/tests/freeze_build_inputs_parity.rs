pub mod suite_oracle;

use agiw_orchestrator_mcp::freeze_build_inputs::{self as freeze, Retained};
use agiw_orchestrator_mcp::json::Value;
use std::fs::{self, File};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use suite_oracle::{corpus, Oracle};

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn enumerate(path: &Path, entries: &mut Vec<String>) {
    if path.is_dir() {
        for child in fs::read_dir(path).unwrap() {
            let child = child.unwrap().path();
            entries.push(child.to_str().unwrap().to_owned());
            enumerate(&child, entries);
        }
    }
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn tree(destination: &Path) -> Value {
    if !destination.exists() {
        return Value::Array(vec![]);
    }
    let mut entries = vec![destination.to_str().unwrap().to_owned()];
    enumerate(destination, &mut entries);
    entries.sort();
    Value::Array(
        entries
            .into_iter()
            .map(|entry| {
                let path = Path::new(&entry);
                let name = path.strip_prefix(destination).unwrap().to_str().unwrap();
                let bytes = if path.is_file() {
                    let data = fs::read(path).unwrap();
                    let mut text = String::new();
                    for b in data {
                        use std::fmt::Write;
                        write!(&mut text, "{b:02x}").unwrap();
                    }
                    Value::string(text)
                } else {
                    Value::Null
                };
                Value::Array(vec![
                    Value::string(if name.is_empty() { "." } else { name }),
                    Value::integer((path.metadata().unwrap().permissions().mode() & 0o7777).into()),
                    bytes,
                ])
            })
            .collect(),
    )
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn check(oracle: &mut Oracle, names: &[&str], existing: bool, change: bool) {
    let source = oracle.home.join("src");
    let dest = oracle.home.join("dest");
    let output = dest.join(".");
    let case = Value::Array(vec![
        Value::Array(names.iter().map(Value::string).collect()),
        Value::Bool(existing),
        Value::Bool(change),
    ]);
    let expected = oracle.ask(&case);
    if existing {
        fs::create_dir(&dest).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = File::open(&source).unwrap();
    let result = if change {
        let retained = Retained::retain(&root, names).unwrap();
        fs::write(source.join("mutable"), b"replacement content").unwrap();
        retained.copy_to(&dest)
    } else {
        freeze::freeze_inputs(&root, &output, names)
    };
    let result = match result {
        Ok(()) => Value::Null,
        Err(e) => Value::Array(vec![Value::string(e.code), Value::string(e.message)]),
    };
    assert_eq!(
        Value::Array(vec![result, tree(&dest)]),
        expected,
        "{case:?}"
    );
    if dest.exists() {
        fs::remove_dir_all(&dest).unwrap();
    }
}

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn files_and_refusals() {
    let mut oracle = Oracle::new(include_str!("freeze_build_inputs.pyfragment"));
    let root = oracle.home.join("src");
    fs::create_dir_all(root.join("d/e")).unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    fs::write(root.join("plain"), [0, 255, 3]).unwrap();
    fs::write(root.join("mutable"), b"old").unwrap();
    fs::write(root.join("d/e/run"), b"executable").unwrap();
    fs::set_permissions(root.join("d/e/run"), fs::Permissions::from_mode(0o700)).unwrap();
    symlink("plain", root.join("link")).unwrap();
    symlink("d", root.join("linked")).unwrap();
    for names in [
        &[][..],
        &["d", "plain"],
        &["plain", "link"],
        &["linked/e/run"],
        &["plain/run"],
        &[""],
        &[".."],
        &["."],
        &["/absolute"],
        &["a\0b"],
        &["d/../plain"],
        &["d/e/run", "d/e/run"],
        &["./d//e/run"],
        &["empty"],
    ] {
        check(&mut oracle, names, false, false);
    }
    check(&mut oracle, &["plain"], true, false);
    check(&mut oracle, &["mutable"], false, true);
    let (mut rng, cases) = corpus(64);
    for i in 0..cases {
        let name = format!("d/file-{i}-{}", rng.below(100));
        let data: Vec<u8> = (0..rng.below(64)).map(|_| rng.next_u64() as u8).collect();
        fs::write(root.join(&name), data).unwrap();
        let more = rng.choice(&["plain", "link", "d/e", "empty", "absent", "../bad", "d"]);
        check(&mut oracle, &[&name, more], false, false);
        fs::remove_file(root.join(name)).unwrap();
    }
}

#[test]
// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn trailing_slash_and_dot() {
    let mut oracle = Oracle::new(include_str!("freeze_build_inputs.pyfragment"));
    let root = oracle.home.join("src");
    fs::create_dir_all(root.join("d/e")).unwrap();
    fs::write(root.join("plain"), [0, 255, 3]).unwrap();
    fs::write(root.join("d/e/run"), b"executable").unwrap();
    fs::set_permissions(root.join("d/e/run"), fs::Permissions::from_mode(0o700)).unwrap();
    check(&mut oracle, &["plain/"], false, false);
    check(&mut oracle, &["plain/."], false, false);
    check(&mut oracle, &["d/e/run/"], false, false);
    check(&mut oracle, &["d/e/run/."], false, false);
}

#[test]
// freeze_build_inputs.py: def open_input(name)
fn manifest_and_descriptor_identity() {
    let mut oracle = Oracle::new(include_str!("freeze_build_inputs.pyfragment"));
    let root = oracle.home.join("src");
    let dir = root.join("vendor/nisi");
    fs::create_dir_all(dir.join("package")).unwrap();
    fs::write(dir.join("package/a"), b"kept").unwrap();
    check(&mut oracle, &["vendor/nisi"], false, false);
    for manifest in [
        r#"{"files":["a"]}"#,
        r#"{"files":{"a":{}}}"#,
        r#"{"files":["\ud800"]}"#,
        r#"{"files":"\udcff"}"#,
        r#"{"files":[]}"#,
        r#"{"files":[1]}"#,
        r#"{"files":true}"#,
        "[]",
        "{}",
        "{",
    ] {
        fs::write(dir.join("manifest.json"), manifest).unwrap();
        check(&mut oracle, &["vendor/nisi"], false, false);
    }
    for raw in [
        b"{\"files\":[\"a\"],\"extra\":\"\xed\xa0\x80\"}".as_slice(),
        b"{\"files\":[\"\xed\xbf\xbf\",]}",
        b"{\x00abc",
        b"\xff\xfe\x00",
        b"{\x00\x00\x00abc",
        b"\0\0\0{\x01\x02\x03\x04",
        b"\xef\xbb\xbf\xff",
    ] {
        fs::write(dir.join("manifest.json"), raw).unwrap();
        check(&mut oracle, &["vendor/nisi"], false, false);
    }
    let literal = dir.join("package/π");
    fs::write(&literal, b"literal").unwrap();
    for manifest in [
        r#"{"files":["a","\udccf\udc80"]}"#,
        r#"{"files":["a","π"]}"#,
    ] {
        fs::write(dir.join("manifest.json"), manifest).unwrap();
        check(&mut oracle, &["vendor/nisi"], false, false);
    }
    fs::remove_file(literal).unwrap();
    let retained = Retained::retain(&File::open(&root).unwrap(), &["vendor/nisi/package"]).unwrap();
    fs::rename(&dir, root.join("moved")).unwrap();
    let dest = oracle.home.join("copy");
    retained.copy_to(&dest).unwrap();
    assert_eq!(
        fs::read(dest.join("vendor/nisi/package/a")).unwrap(),
        b"kept"
    );
}

#[test]
// freeze_build_inputs.py: def open_input(name)
fn repeated_descriptors_exhaust_limit_before_mkdir() {
    let mut oracle = Oracle::new(include_str!("freeze_build_inputs.pyfragment"));
    fs::create_dir(oracle.home.join("src")).unwrap();
    fs::write(oracle.home.join("src/plain"), "x").unwrap();
    for name in ["plain", "empty"] {
        if name == "empty" {
            fs::create_dir(oracle.home.join("src/empty")).unwrap();
        }
        assert_eq!(
            oracle.ask(&Value::Array(vec![
                Value::string(name),
                Value::string(env!("CARGO_BIN_EXE_freeze-build-inputs"))
            ])),
            Value::Bool(true)
        );
    }
}
