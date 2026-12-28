use super::fuzz_support::{soup, XorShift64Star};
use super::{oracle, parse, Temp};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Null};
use agiw_orchestrator_mcp::peer_link::{crypto::hex, is_uuid, storage::*, Error};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

const NODE: &str = "abcdef01-2345-4678-9123-456789abcdef";
const ORACLE: &str = include_str!("../peer_link_storage.pyfragment");

// peer_link.py: def _read_private(path, secret=True)
fn compare(home: &Path, cases: Vec<(Value, Value)>) {
    let (cases, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let actual = oracle(ORACLE, &cases, home);
    for (index, (a, b)) in expected.into_iter().zip(actual).enumerate() {
        assert_eq!(a, b, "storage case {index}");
    }
}

// peer_link.py: def _read_identity(path)
fn refusal(error: Error) -> Value {
    Array(vec![
        Value::string(error.code),
        Value::string(error.message),
    ])
}

// peer_link.py: def _read_identity(path)
fn fuzz() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(32, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// peer_link.py: def load_identity(state_dir)
fn identity_case(
    root: &Path,
    restore: bool,
    main: Option<&[u8]>,
    copy: Option<&[u8]>,
) -> (Value, Value) {
    fs::create_dir(root).expect("mkdir");
    let paths = [root.join(IDENTITY_FILE), root.join(IDENTITY_BACKUP)];
    let mut case = vec![Value::string("identity"), Bool(restore)];
    for (file, contents) in paths.iter().zip([main, copy]) {
        case.push(contents.map_or(Null, |bytes| {
            fs::write(file, bytes).expect("identity fixture");
            Value::string(hex(bytes))
        }));
    }
    let result = if restore {
        restore_identity(root)
    } else {
        load_identity(root)
    };
    let value = if main.is_none() && copy.is_none() && !restore {
        let id = result.expect("first run");
        let text = fs::read_to_string(&paths[0]).expect("new identity");
        let doc = parse(&text);
        Array(vec![
            Bool(is_uuid(&id)),
            Bool(doc.get("nodeUuid") == Some(&Value::string(&id))),
            Bool(matches!(doc.get("createdAt"), Some(Value::Integer(_)))),
            Bool(text == fs::read_to_string(&paths[1]).expect("backup")),
        ])
    } else {
        let mut values = vec![result.map_or_else(refusal, Value::string)];
        values.extend(paths.map(|p| fs::read(p).map_or(Null, |bytes| Value::string(hex(&bytes)))));
        Array(values)
    };
    (Array(case), value)
}

#[test]
// peer_link.py: def _read_private(path, secret=True)
fn identity_utf8_read_ahead() {
    let home = Temp::new();
    let mut cases = Vec::new();
    let backup = format!(r#"{{"nodeUuid":"{NODE}"}}"#);
    for (count, offset, suffix) in [
        (1, 65_537, b"\xff".as_slice()),
        (1, 73_727, b"\xff"),
        (1, 73_728, b"\xff"),
        (0, 65_536, b"\xff"),
        (0, 65_535, b"\r\n\xff"),
        (0, 65_535, b"\r"),
        (0, 65_534, b"\xc2"),
        (8192, 74_897, b"\xff"),
        (8192, 74_898, b"\xff"),
        (1, 73_727, b"\xc2\xff"),
        (1, 65_537, b"\xc2"),
        (1, 65_537, b"\xed\xa0"),
        (1, 65_537, b"\xed\xa0\x80"),
    ] {
        let mut raw =
            format!(r#"{{"nodeUuid":"{NODE}","name":"{}"}}"#, "é".repeat(count)).into_bytes();
        raw.resize(offset, b' ');
        raw.extend_from_slice(suffix);
        cases.push(identity_case(
            &home.0.join(format!("r{}", cases.len())),
            false,
            Some(&raw),
            Some(backup.as_bytes()),
        ));
    }
    compare(&home.0, cases);
}

#[test]
// peer_link.py: def restore_identity(state_dir)
fn identity_damage_and_recovery() {
    let home = Temp::new();
    let mut cases = Vec::new();
    let first = format!(r#"{{"nodeUuid":"{NODE}"}}"#);
    let second = first.replace("abc", "def");
    let (mut random, count) = fuzz();
    let mut inputs = vec![
        (None, None),
        (Some(first.as_bytes()), None),
        (None, Some(first.as_bytes())),
        (Some(first.as_bytes()), Some(second.as_bytes())),
        (Some(first.as_bytes()), Some(first.as_bytes())),
    ];
    for bad in [
        "",
        "{}",
        r#"{"nodeUuid":false}"#,
        "[]",
        "1",
        r#"{"nodeUuid":1,"nodeUuid":2}"#,
        r#"{"x":NaN}"#,
        "\u{feff}{}",
        "{",
    ] {
        inputs.push((Some(bad.as_bytes()), Some(first.as_bytes())));
    }
    inputs.push((Some(first.as_bytes()), Some(b"\xff")));
    for (main, copy) in inputs {
        for restore in [false, true] {
            cases.push(identity_case(
                &home.0.join(format!("r{}", cases.len())),
                restore,
                main,
                copy,
            ));
        }
    }
    for _ in 0..count {
        let mut bytes = first.as_bytes().to_vec();
        let position = random.below(bytes.len());
        bytes[position] = random.below(256) as u8;
        let mut pair = [bytes.as_slice(), first.as_bytes()];
        if random.below(2) == 1 {
            pair.reverse();
        }
        for restore in [false, true] {
            cases.push(identity_case(
                &home.0.join(format!("r{}", cases.len())),
                restore,
                Some(pair[0]),
                Some(pair[1]),
            ));
        }
    }
    compare(&home.0, cases);
}

// peer_link.py: def _restrict_dir(directory)
fn mode(path: &Path) -> Value {
    Value::integer((path.metadata().expect("mode").permissions().mode() & 0o777).into())
}

#[test]
// peer_link.py: def _read_private(path, secret=True)
fn secret_file_rejects_each_group_and_other_bit() {
    let home = Temp::new();
    let path = home.0.join("record");
    fs::write(&path, "fixture").expect("private file");
    let modes = [0o600, 0o640, 0o620, 0o610, 0o604, 0o602, 0o601];
    let cases =
        modes.map(|mode| Array(vec![Value::string("private"), Value::integer(mode.into())]));
    for (mode, expected) in modes.into_iter().zip(oracle(ORACLE, &cases, &home.0)) {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("mode");
        let actual = read_private(&path, true).map_or_else(refusal, Value::string);
        assert_eq!(actual, expected, "mode {mode:04o}");
        assert_eq!(actual == Value::string("fixture"), mode == 0o600);
    }
}

// peer_link.py: def load_control_token(state_dir)
fn control(root: &Path, style: &str) -> Value {
    fs::create_dir(root).expect("control directory");
    let planted = "c".repeat(64);
    let file = root.join(if style == "case" {
        "Control-Token"
    } else {
        "control-token"
    });
    if style != "absent" {
        let bytes = match style {
            "malformed" => b"oops".to_vec(),
            "binary" => vec![255],
            "upper" => vec![b'A'; 64],
            _ => format!("\t{planted}\n").into_bytes(),
        };
        fs::write(&file, bytes).expect("control fixture");
        fs::set_permissions(
            &file,
            fs::Permissions::from_mode(if style == "wide" { 0o644 } else { 0o600 }),
        )
        .expect("mode");
    }
    let value = load_control_token(root).expect("load fixture");
    let mut files = fs::read_dir(root)
        .expect("listing")
        .map(|item| item.expect("file").file_name())
        .collect::<Vec<_>>();
    files.sort_unstable();
    Array(vec![
        Bool(value == planted),
        Bool(value == load_control_token(root).expect("reread")),
        Value::integer(value.len() as i128),
        Array(
            files
                .into_iter()
                .map(|s| Value::string(s.to_str().expect("name")))
                .collect(),
        ),
        mode(&root.join("control-token")),
    ])
}

// peer_link.py: def pin(self, node, name, host, key)
fn trust(
    root: &Path,
    style: &str,
    name: impl Into<agiw_orchestrator_mcp::json::PyStr>,
) -> Result<Value, Error> {
    let name = name.into();
    fs::create_dir(root).expect("trust directory");
    let store = TrustStore::new(root);
    let folder = &store.dir;
    let variant = folder.join(format!("{}.JSON", NODE.to_uppercase()));
    match style {
        "symlink" => {
            fs::create_dir(root.join("other")).expect("other");
            symlink(root.join("other"), folder).expect("symlink");
        }
        "case-dir" => fs::create_dir(root.join("TRUSTED")).expect("case variant"),
        "case-file" => {
            fs::create_dir(folder).expect("folder");
            fs::write(&variant, b"{}").expect("variant");
        }
        _ => {}
    }
    store.pin(NODE, &name, "windows", &[0; 32])?;
    let file = folder.join(format!("{NODE}.json"));
    match style {
        "conflict" => store.pin(NODE, &name, "windows", &[b'x'; 32])?,
        "repeat" => store.pin(NODE, &name, "mac", &[0; 32])?,
        "wide" => fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("wide mode"),
        "case" => {
            fs::rename(&file, folder.join("step")).expect("temporary name");
            fs::rename(folder.join("step"), &variant).expect("case variant");
        }
        "malformed" => fs::write(&file, b"{}").expect("empty record"),
        "syntax" => fs::write(&file, b"{").expect("invalid record"),
        "key-short" => fs::write(
            &file,
            format!(r#"{{"nodeUuid":"{NODE}","host":"windows","linkKey":"12"}}"#),
        )
        .expect("short record"),
        _ => {}
    }
    let pin = store.load()?.remove(NODE).map_or(Null, |pin| {
        Array(vec![
            Value::string(pin.node),
            Value::string(pin.name),
            Value::string(pin.host),
            Bool(pin.key == [0; 32]),
            Bool(matches!(
                pin.record.get("pinnedAt"),
                Some(Value::Integer(_))
            )),
        ])
    });
    Ok(Array(vec![
        pin,
        Array(store.quarantined().into_iter().map(Value::string).collect()),
        Bool(store.remove(NODE)?),
        Bool(store.remove(NODE)?),
    ]))
}

#[test]
fn successful_repair_clears_only_the_paired_node() {
    let home = Temp::new();
    let store = TrustStore::new(&home.0);
    let other = "11111111-1111-4111-8111-111111111111";
    for node in [NODE, other] {
        store.pin(node, "pc", "windows", &[0; 32]).unwrap();
        let path = store.dir.join(format!("{node}.json"));
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(store.load().unwrap().is_empty());
    assert_eq!(store.quarantined().len(), 2);
    store.pin(NODE, "pc", "windows", &[1; 32]).unwrap();
    assert_eq!(store.quarantined(), [other]);
}

#[test]
// peer_link.py: def load(self)
fn private_files_and_trust() {
    let home = Temp::new();
    let mut cases = Vec::new();
    let (mut random, count) = fuzz();
    for style in [
        "valid",
        "wide",
        "case",
        "malformed",
        "upper",
        "binary",
        "absent",
    ] {
        cases.push((
            Array(vec![Value::string("control"), Value::string(style)]),
            control(&home.0.join(format!("r{}", cases.len())), style),
        ));
    }
    for style in [
        "valid",
        "wide",
        "case",
        "case-dir",
        "case-file",
        "symlink",
        "conflict",
        "repeat",
        "malformed",
        "syntax",
        "key-short",
    ] {
        let name = format!("{}{}", "中😀".repeat(33), soup(&mut random, 5));
        let result =
            trust(&home.0.join(format!("r{}", cases.len())), style, &name).unwrap_or_else(refusal);
        cases.push((
            Array(vec![
                Value::string("trust"),
                Value::string(style),
                Value::string(name),
            ]),
            result,
        ));
    }
    let Value::String(name) = &mut parse(&format!(r#""{}\ud800x""#, "a".repeat(63))) else {
        unreachable!()
    };
    let name = std::mem::take(name);
    let result =
        trust(&home.0.join(format!("r{}", cases.len())), "valid", &name).unwrap_or_else(refusal);
    cases.push((
        Array(vec![
            Value::string("trust"),
            Value::string("valid"),
            Value::string(name),
        ]),
        result,
    ));
    let root = home.0.join("snapshots");
    for _ in 0..=count {
        let path = root.join("peers.json");
        let doc = Value::object(vec![(
            "peers",
            Array(vec![Value::string(soup(&mut random, 24)), Null]),
        )]);
        write_snapshot(&path, &doc).expect("snapshot");
        let result = Array(vec![
            Value::string(read_private(&path, true).expect("reread snapshot")),
            mode(&path),
            mode(&root),
        ]);
        cases.push((Array(vec![Value::string("snapshot"), doc]), result));
    }
    compare(&home.0, cases);
}

#[test]
// peer_link.py: def _ace_allow_sid(ace)
fn access_and_path_checks() {
    let home = Temp::new();
    let mut cases = Vec::new();
    let (mut rng, count) = fuzz();
    let mut aces = vec![vec![], vec![1, 0], vec![0, 0, 8, 0, 0, 0, 0, 0]];
    for kind in [0, 1, 4, 5, 6, 9, 10, 11, 12] {
        for flags in 0u8..=3 {
            let mut ace = vec![kind, 0, 0, 0, 0, 0, 0, 0];
            if matches!(kind, 5 | 11) {
                ace.extend_from_slice(&[flags, 0, 0, 0]);
                ace.resize(12 + 16 * flags.count_ones() as usize, 0);
            }
            ace.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0]);
            ace[2] = ace.len() as u8;
            aces.push(ace);
        }
    }
    for _ in 0..count {
        let mut ace = rng.choice(&aces).clone();
        for _ in 0..=rng.below(4) {
            if !ace.is_empty() {
                let i = rng.below(ace.len());
                ace[i] = rng.below(256) as u8;
            }
        }
        aces.push(ace);
        let attr = rng.next_u64() as u32;
        cases.push((
            Array(vec![
                Value::string("attributes"),
                Value::integer(attr.into()),
            ]),
            Bool(is_reparse(attr)),
        ));
    }
    for ace in aces {
        let result = ace_allow_sid(&ace).map_or_else(refusal, |raw| {
            raw.map_or(Null, |bytes| Value::string(hex(bytes)))
        });
        cases.push((
            Array(vec![Value::string("ace"), Value::string(hex(&ace))]),
            result,
        ));
    }
    for owner in ["self", "other"] {
        for dacl in [false, true] {
            for sids in [
                None,
                Some(vec![]),
                Some(vec!["self", "S-1-5-18", "S-1-5-32-544", "S-1-3-4"]),
                Some(vec!["self", "other"]),
            ] {
                let result = win_check_private("self", owner, sids.as_deref(), "record", dacl)
                    .map_or_else(refusal, |()| Null);
                let list = sids.map_or(Null, |values| {
                    Array(values.into_iter().map(Value::string).collect())
                });
                cases.push((
                    Array(vec![
                        Value::string("acl"),
                        Value::string(owner),
                        list,
                        Bool(dacl),
                    ]),
                    result,
                ));
            }
        }
    }
    for path in [
        "Control-Token",
        "x/control-token",
        "other",
        "not-a-node.json",
        &format!("{NODE}.JSON"),
    ] {
        cases.push((
            Array(vec![Value::string("kind"), Value::string(path)]),
            secret_kind(path).map_or(Null, Value::string),
        ));
    }
    for output in [
        "",
        "0: header",
        "row\n0: allow",
        "row\n 12: deny",
        "row\n٣: grant",
        "row\n: bad",
        "row\nX1: allowed",
    ] {
        cases.push((
            Array(vec![Value::string("listing"), Value::string(output)]),
            Bool(has_extended_acl(output)),
        ));
    }
    for platform in ["windows", "darwin", "linux"] {
        for base in ["", "relative", home.0.to_str().expect("temp path")] {
            let path = state_dir(&home.0, platform, Some(Path::new(base)));
            cases.push((
                Array(vec![
                    Value::string("directory"),
                    Value::string(platform),
                    Value::string(base),
                ]),
                Value::string(path.to_str().expect("path")),
            ));
        }
    }
    compare(&home.0, cases);
}
