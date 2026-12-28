use super::{fuzz, oracle, outcome, soup, Temp};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Null};
use agiw_orchestrator_mcp::peer_link::{windows::*, Error};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const NODE: &str = "11111111-2222-4333-8444-555555555555";
const SCRIPT: &str = include_str!("../peer_link_windows.pyfragment");

#[derive(Default)]
struct Fixture {
    root: PathBuf,
    style: &'static str,
    changes: i128,
    values: BTreeMap<String, (Value, u32)>,
}

impl Registry for Fixture {
    // peer_link.py: def _gen_get(node)
    fn query(&mut self, node: &str) -> Result<(Value, u32), Error> {
        self.values
            .get(node)
            .cloned()
            .ok_or_else(|| Error::new("FILENOTFOUNDERROR", ""))
    }
    // peer_link.py: def _gen_set(node, generation)
    fn set(&mut self, node: &str, generation: &str, kind: u32) -> Result<(), Error> {
        self.values
            .insert(node.to_owned(), (Value::string(generation), kind));
        Ok(())
    }
    // peer_link.py: def _gen_revoke_all()
    fn name_at(&mut self, index: usize) -> Result<Option<String>, Error> {
        if self.style == "blocked" {
            return Err(Error::new("PERMISSIONERROR", "unreadable"));
        }
        Ok(self.values.keys().nth(index).cloned())
    }
    // peer_link.py: def _gen_delete(node)
    fn delete(&mut self, node: &str) -> Result<(), Error> {
        self.values
            .remove(node)
            .map(|_| ())
            .ok_or_else(|| Error::new("FILENOTFOUNDERROR", ""))
    }
}

impl Security for Fixture {
    // peer_link.py: def _win_owner_and_allow_sids(target)
    fn access(&mut self, path: &Path) -> Result<Access, Error> {
        let (owner, allowed) = if path != self.root {
            (
                "self",
                Some(vec![if self.style == "exposed" {
                    "other".into()
                } else {
                    "self".into()
                }]),
            )
        } else if self.style == "foreign" {
            ("other", Some(vec![]))
        } else if self.style == "bad-readback"
            || (matches!(self.style, "blocked" | "open" | "replant") && self.changes == 0)
        {
            ("self", None)
        } else {
            ("self", Some(vec!["self".into()]))
        };
        Ok(Access {
            owner: owner.into(),
            allowed,
        })
    }
    // peer_link.py: def _is_reparse(info)
    fn attributes(&mut self, _: &Path) -> Result<u32, Error> {
        Ok(0)
    }
    // peer_link.py: def _win_restrict_dir(directory, info)
    fn tighten(&mut self, dir: &Path, sid: &str) -> Result<bool, Error> {
        assert_eq!(dir, self.root);
        assert_eq!(sid, "self");
        self.changes += 1;
        if self.style == "replant" {
            fs::write(dir.join("control-token"), []).expect("fixture");
        }
        Ok(self.style != "failed")
    }
}

// peer_link.py: def _gen_revoke_all()
fn registry_case(input: Value, kind: u32) -> Result<Value, Error> {
    let mut reg = Fixture::default();
    reg.values.insert(NODE.into(), (input, kind));
    let first = gen_get(&mut reg, NODE)?;
    gen_set(&mut reg, NODE, &"a".repeat(32))?;
    let after = gen_get(&mut reg, NODE)?;
    gen_delete(&mut reg, NODE)?;
    gen_delete(&mut reg, NODE)?;
    let empty = gen_get(&mut reg, NODE)?;
    gen_set(&mut reg, "a", &"b".repeat(32))?;
    gen_set(&mut reg, "b", &"c".repeat(32))?;
    gen_revoke_all(&mut reg)?;
    Ok(Array(vec![
        first.map_or(Null, Value::string),
        after.map_or(Null, Value::string),
        empty.map_or(Null, Value::string),
        Value::integer(reg.values.len() as i128),
    ]))
}

// peer_link.py: def _win_restrict_dir(directory, info)
fn folder_case(root: &Path, style: &'static str) -> Result<Value, Error> {
    let mut backend = Fixture {
        root: root.to_owned(),
        style,
        ..Fixture::default()
    };
    let folder = root.join("elsewhere");
    fs::create_dir_all(&folder).expect("folder");
    let record = folder.join(format!("{NODE}.JSON"));
    let control = root.join("control-token");
    fs::write(&record, []).expect("record");
    fs::write(&control, []).expect("control");
    backend
        .values
        .insert(NODE.into(), (Value::string("a".repeat(32)), 1));
    backend
        .values
        .insert("extra".into(), (Value::string("b".repeat(32)), 1));
    let attributes = if style == "reparse" { 1024 } else { 0 };
    let mut dirs = Directories::default();
    for _ in 0..2 {
        dirs.restrict_dir(&mut backend, "self", root, attributes)?
    }
    Ok(Array(vec![
        Bool(record.exists()),
        Bool(control.exists()),
        Value::integer(backend.values.len() as i128),
        Value::integer(backend.changes),
    ]))
}

// peer_link.py: def _win_protect(data, entropy)
fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Error> {
    Ok([entropy, b"/", data].concat())
}

// peer_link.py: def _win_unprotect(blob, entropy)
fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Error> {
    data.strip_prefix(entropy)
        .and_then(|x| x.strip_prefix(b"/"))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| {
            Error::new(
                "LOOSESECRET",
                "this secret was not sealed by this Windows account",
            )
        })
}

#[test]
// peer_link.py: def _win_restrict_dir(directory, info)
fn generations_and_exposure() {
    let home = Temp::new();
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for style in [
        "private",
        "exposed",
        "open",
        "replant",
        "failed",
        "bad-readback",
        "blocked",
        "foreign",
        "reparse",
    ] {
        let root = home.0.join(format!("folder-{}", cases.len()));
        let result = folder_case(&root, style);
        fs::remove_dir_all(&root).expect("clean fixture");
        cases.push(Array(vec![Value::string("folder"), Value::string(style)]));
        expected.push(outcome(result));
    }
    let (mut rng, count) = fuzz();
    let mut data = vec![
        (Value::string("f".repeat(32)), 1),
        (Null, 1),
        (Value::string("f".repeat(32)), 2),
        (Value::string("F".repeat(32)), 1),
    ];
    for _ in 0..count {
        data.push((Value::string(soup(&mut rng, 8)), rng.below(3) as u32))
    }
    for (input, kind) in data {
        cases.push(Array(vec![
            Value::string("registry"),
            input.clone(),
            Value::integer(kind.into()),
        ]));
        expected.push(outcome(registry_case(input, kind)));
    }
    let actual = oracle(SCRIPT, &cases, &home.0);
    for (i, (a, b)) in expected.into_iter().zip(actual).enumerate() {
        assert_eq!(a, b, "registry case {i}")
    }
}

#[test]
// peer_link.py: def _seal(secret, purpose)
fn sealed_values() {
    let home = Temp::new();
    let (mut rng, count) = fuzz();
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    let mut inputs = vec![
        "".to_string(),
        "a".into(),
        "ab".into(),
        "abc".into(),
        "xé".into(),
        "😀ü".into(),
    ];
    for _ in 0..count {
        inputs.push(soup(&mut rng, 10))
    }
    let mut stored = vec![
        Null,
        Value::string(""),
        Value::string("dpapi1:%%%"),
        super::parse(r#""dpapi1:\ud800""#),
        Value::string("dpapi1:QQ==="),
        Value::string("dpapi1:YS//"),
        Value::string("dpapi1:YWJj"),
    ];
    for input in inputs {
        let result = seal(&input, "a", protect);
        let raw = seal(
            &input.chars().filter(char::is_ascii).collect::<String>(),
            "a",
            protect,
        )
        .expect("synthetic fixture");
        stored.push(Value::string(raw));
        cases.push(Array(vec![
            Value::string("seal"),
            Value::string(input),
            Value::string("a"),
        ]));
        expected.push(outcome(result.map(Value::string)));
    }
    let Value::String(lone) = &mut super::parse(r#""\ud800""#) else {
        panic!("surrogate fixture")
    };
    let lone = std::mem::take(lone);
    let sample = Value::string("dpapi1:YWJj");
    expected.push(outcome(seal(&lone, "a", protect).map(Value::string)));
    cases.push(Array(vec![
        Value::string("seal"),
        Value::string(&lone),
        Value::string("a"),
    ]));
    expected.push(outcome(
        unseal(&sample, &lone, unprotect).map(Value::string),
    ));
    cases.push(Array(vec![
        Value::string("unseal"),
        sample,
        Value::string(lone),
    ]));
    for item in stored {
        let result = unseal(&item, "a", unprotect);
        cases.push(Array(vec![
            Value::string("unseal"),
            item,
            Value::string("a"),
        ]));
        expected.push(outcome(result.map(Value::string)));
    }
    let actual = oracle(SCRIPT, &cases, &home.0);
    for (i, (a, b)) in expected.into_iter().zip(actual).enumerate() {
        assert_eq!(a, b, "sealing case {i}")
    }
}

#[test]
fn quarantine_revokes_only_the_local_generation() {
    let home = Temp::new();
    let local = "22222222-2222-4222-8222-222222222222";
    let folder = home.0.join("other/nested");
    fs::create_dir_all(&folder).unwrap();
    fs::write(home.0.join("identity.json"), "{").unwrap();
    fs::write(
        home.0.join("identity.backup.json"),
        format!(r#"{{"nodeUuid":"{local}"}}"#),
    )
    .unwrap();
    fs::write(folder.join(format!("{NODE}.json")), []).unwrap();
    let mut backend = Fixture {
        style: "exposed",
        ..Fixture::default()
    };
    let name = format!("{local}:{NODE}");
    gen_set(&mut backend, &name, &"a".repeat(32)).unwrap();
    gen_set(&mut backend, NODE, &"b".repeat(32)).unwrap();
    retire_exposed(&mut backend, "self", &home.0, false).unwrap();
    assert_eq!(gen_get(&mut backend, &name).unwrap(), None);
    assert_eq!(gen_get(&mut backend, NODE).unwrap(), Some("b".repeat(32)));
}

#[test]
fn quarantine_without_identity_revokes_only_this_peer() {
    let home = Temp::new();
    let record = home.0.join(format!("{NODE}.json"));
    fs::write(&record, []).unwrap();
    fs::write(home.0.join("identity.json"), "{").unwrap();
    fs::write(home.0.join("identity.backup.json"), "{").unwrap();
    let mut backend = Fixture {
        root: home.0.clone(),
        style: "exposed",
        ..Fixture::default()
    };
    let local = "22222222-2222-4222-8222-222222222222";
    let other = format!("{NODE}:{local}");
    for name in [&other, &format!("{local}:{NODE}"), NODE] {
        gen_set(&mut backend, name, &"a".repeat(32)).unwrap();
    }
    Directories::default()
        .restrict_dir(&mut backend, "self", &home.0, 0)
        .unwrap();
    assert!(!record.exists());
    assert_eq!(backend.values.len(), 1);
    assert!(backend.values.contains_key(&other));
}

#[test]
fn unseal_preserves_temporary_errors() {
    let stored = Value::string(seal("fixture", "link", protect).unwrap());
    let failure = unseal(&stored, "link", |_, _| {
        Err(Error::new("PERMISSIONERROR", "unavailable"))
    });
    assert_eq!(failure.unwrap_err().code, "PERMISSIONERROR");
    assert_eq!(unseal(&stored, "link", unprotect).unwrap(), "fixture");
}
