use super::*;
use std::fs::File;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::time::{Duration, UNIX_EPOCH};
use Value::{Array, Bool, Float, Null};

// peer_feed.py: def load_config(path=None)
fn s(text: &str) -> Value {
    Value::string(text)
}

const FRAGMENT: &str = include_str!("files.pyfragment");

// peer_feed.py: def load_config(path=None)
fn compare(home: &Path, corpus: Vec<(Value, FeedResult<Value>)>) {
    let (inputs, results): (Vec<_>, Vec<_>) = corpus.into_iter().unzip();
    let expected = oracle(FRAGMENT, home, &inputs);
    for ((case, result), expected) in inputs.iter().zip(results).zip(expected) {
        assert_eq!(outcome(result), expected, "{case:?}");
    }
}

// peer_feed.py: def load_config(path=None)
fn config_pair((config, source): (Value, Option<Value>)) -> Value {
    Array(vec![config, source.unwrap_or(Null)])
}

#[test]
// peer_feed.py: def link_options(publish_status=False, peer_link_flag=False, config_path=None)
fn config_and_opt_ins() {
    let root = temp();
    let home = root.path();
    let mut rng = rng();
    let mut docs: Vec<_> = [
        "",
        "[]",
        "null",
        "{}",
        "{bad}",
        r#"{"publishStatus":true,"peerLink":true}"#,
        r#"{"publishStatus":false,"peerLink":1}"#,
        r#"{"publishStatus":null,"peerLink":"true"}"#,
        r#"{"publishStatus":true,"peerLink":false,"peerLink":true}"#,
        r#"{"future":{"x":1,"x":2}}"#,
        r#"{"future":{"x":NaN}}"#,
        r#"{"x":Infinity}"#,
        r#"{"x":-Infinity}"#,
        r#"{"x":1e999}"#,
        "\u{feff}{\"publishStatus\":true}",
        "\u{feff}\u{feff}{}",
    ]
    .map(|data| (data.as_bytes().to_vec(), 0o600))
    .into_iter()
    .collect();
    docs.push((vec![0xff, 0x80], 0o600));
    for n in [CONFIG_MAX_BYTES, CONFIG_MAX_BYTES + 1] {
        docs.push((format!("{:width$}", "{}", width = n).into_bytes(), 0o600));
    }
    docs.push((
        format!("{{\"other\":{}{}}}", "[".repeat(5000), "]".repeat(5000)).into_bytes(),
        0o600,
    ));
    for mode in [0o400, 0o644, 0o666, 0o620, 0o602] {
        docs.push((br#"{"peerLink":true}"#.to_vec(), mode));
    }
    for _ in 0..cases() {
        let values = ["true", "false", "null", "[]", "3", "NaN", r#""on""#];
        let a = rng.choice(&values);
        let b = rng.choice(&values);
        let ext = rng.choice(&["", r#","unknown":{}"#, r#","publishStatus":true"#]);
        let raw = format!("{{\"publishStatus\":{a},\"peerLink\":{b}{ext}}}");
        docs.push((raw.into_bytes(), *rng.choice(&[0o600, 0o644, 0o620])));
    }
    let mut names = vec![
        "missing".to_owned(),
        "folder".to_owned(),
        "linked".to_owned(),
        "c-5/".to_owned(),
        "nul\0name".to_owned(),
    ];
    fs::create_dir(home.join("folder")).unwrap();
    symlink("c-5", home.join("linked")).unwrap();
    for (i, (content, mode)) in docs.into_iter().enumerate() {
        let name = format!("c-{i}");
        let path = home.join(&name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        names.push(name);
    }
    let default = home.join("Library/Application Support/AGIW/config.json");
    let mut corpus = vec![(
        Array(vec![s("config")]),
        load_config_at(&default, false).map(config_pair),
    )];
    for (i, name) in names.iter().enumerate() {
        let path = home.join(name);
        let (publish, link) = (i & 1 != 0, i & 2 != 0);
        corpus.push((
            Array(vec![s("config"), s(name)]),
            load_config(Some(&path)).map(config_pair),
        ));
        corpus.push((
            Array(vec![s("options"), s(name), Bool(publish), Bool(link)]),
            link_options(publish, link, Some(&path)),
        ));
    }
    for name in ["folder/..", "folder/../."] {
        corpus.push((
            Array(vec![s("config"), s(name)]),
            load_config(Some(&home.join(name))).map(config_pair),
        ));
        corpus.push((
            Array(vec![s("options"), s(name), Bool(false), Bool(false)]),
            link_options(false, false, Some(&home.join(name))),
        ));
    }
    #[cfg(target_os = "macos")]
    for name in ["folder", "c-5"] {
        let file = File::open(home.join(name)).unwrap();
        corpus.push((
            Array(vec![s("extended"), s(name)]),
            fd_has_extended_acl(&file)
                .map(Bool)
                .map_err(|e| FeedError::io(e, None)),
        ));
        corpus.push((
            Array(vec![s("acl"), s(name)]),
            Ok(config_acl_problem(&file).map_or(Null, s)),
        ));
    }
    compare(home, corpus);
}

#[test]
// peer_feed.py: def _no_duplicate_keys(pairs)
fn strict_config_hooks() {
    let home = temp();
    let mut corpus = Vec::new();
    for pairs in [
        vec![],
        vec!["a"],
        vec!["z", "a"],
        vec!["a", "a"],
        vec!["a", "b", "a"],
    ] {
        let fields: Vec<_> = pairs
            .iter()
            .enumerate()
            .map(|(i, key)| (PyStr::from(*key), Value::integer(i as i128)))
            .collect();
        let raw = json::dumps(&Value::Object(fields.clone()), json::DUMPS_COMPACT);
        let args = Array(
            fields
                .into_iter()
                .map(|(k, v)| Array(vec![Value::String(k), v]))
                .collect(),
        );
        corpus.push((Array(vec![s("pairs"), args]), strict_json(raw.as_bytes())));
    }
    for name in ["NaN", "Infinity", "-Infinity"] {
        corpus.push((
            Array(vec![s("constant"), s(name)]),
            strict_json(name.as_bytes()),
        ));
    }
    compare(home.path(), corpus);
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn fixture_tree(path: &Path) -> Vec<(String, u32, Vec<u8>)> {
    let mut tree = Vec::new();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let mode = path.symlink_metadata().unwrap();
        let name = entry.file_name().into_string().unwrap();
        let data = if mode.is_file() {
            fs::read(&path).unwrap()
        } else if mode.is_symlink() {
            fs::read_link(&path)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else {
            for (child, bits, bytes) in fixture_tree(&path) {
                tree.push((format!("{name}/{child}"), bits, bytes));
            }
            Vec::new()
        };
        tree.push((name, mode.mode(), data));
    }
    tree.sort_unstable();
    tree
}

// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn prepare(root: &Path, layout: &str) {
    let status = root.join("llm-lab/status");
    let peers = status.join("agiw-peers");
    let target = peers.join("sample.json");
    fs::create_dir_all(root).unwrap();
    match layout {
        "missing" => (),
        "link-lab" => symlink(".", root.join("llm-lab")).unwrap(),
        "link-peers" => {
            fs::create_dir_all(&status).unwrap();
            symlink(".", peers).unwrap();
        }
        "old" | "link" | "folder" => {
            fs::create_dir_all(&peers).unwrap();
            match layout {
                "old" => fs::write(target, "old").unwrap(),
                "link" => {
                    fs::write(status.join("sentinel"), "keep").unwrap();
                    symlink("../sentinel", target).unwrap();
                }
                _ => fs::create_dir(target).unwrap(),
            }
        }
        _ => fs::create_dir_all(status).unwrap(),
    }
}

#[test]
// peer_feed.py: def write_presence(doc, share_root, require_mount=None)
fn atomic_writes_refusals_and_cleanup() {
    let root = temp();
    let home = root.path();
    let mut rng = rng();
    let sample =
        |host: &str, value: Value| Value::object(vec![("host", s(host)), ("value", value)]);
    let mut docs: Vec<_> = [
        "fresh",
        "missing",
        "link-lab",
        "link-peers",
        "old",
        "link",
        "folder",
        "mount",
    ]
    .map(|layout| (layout, sample("sample", s("苹\n😀"))))
    .into_iter()
    .collect();
    docs.push(("fresh", Array(vec![])));
    docs.push(("fresh", Value::object(vec![])));
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        docs.push(("fresh", sample("sample", Array(vec![Float(v)]))));
    }
    for host in [
        "",
        "_",
        "a.",
        "é",
        "a/b",
        "../x",
        &"x".repeat(63),
        &"x".repeat(64),
    ] {
        docs.push(("fresh", sample(host, Null)));
    }
    let overhead = json::dumps(&sample("sample", s("")), json::DUMPS_COMPACT).len();
    for len in [MAX_FILE, MAX_FILE + 1] {
        docs.push(("fresh", sample("sample", s(&"x".repeat(len - overhead)))));
    }
    for _ in 0..cases() {
        let layout = *rng.choice(&["fresh", "old", "folder", "link", "link-lab", "missing"]);
        let host = *rng.choice(&["sample", "sample", "sample", "invalid!host", "a.b-c", "x\n"]);
        docs.push((
            layout,
            sample(host, Value::string(fuzz_support::soup(&mut rng, 5))),
        ));
    }
    let mut corpus = Vec::new();
    for (i, (layout, doc)) in docs.into_iter().enumerate() {
        let dir = i.to_string();
        let share = home.join("rust").join(&dir);
        prepare(&share, layout);
        prepare(&home.join("python").join(&dir), layout);
        let mount = (layout == "mount").then_some(true);
        let result = write_presence(&doc, &share, mount).map(|()| Null);
        corpus.push((
            Array(vec![s("write"), s(&dir), doc, mount.map_or(Null, Bool)]),
            result,
        ));
    }
    compare(home, corpus);
    assert_eq!(
        fixture_tree(&home.join("rust")),
        fixture_tree(&home.join("python"))
    );
}

// peer_feed.py: def _sweep_own_temps(directory, host, now=None)
fn dated(path: &Path, stamp: u64) {
    File::create(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(stamp))
        .unwrap();
}

#[test]
// peer_feed.py: def _sweep_own_temps(directory, host, now=None)
fn removes_only_own_expired_regular_files() {
    let root = temp();
    let home = root.path();
    let mut corpus = Vec::new();
    for (i, (host, now)) in [
        ("sample", 1299),
        ("sample", 1300),
        ("sample", 1301),
        ("sample", 2000),
        ("other", 2000),
        ("sample.x", 2000),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = i.to_string();
        for implementation in ["python", "rust"] {
            let folder = home.join(implementation).join(&dir);
            fs::create_dir_all(&folder).unwrap();
            for name in [
                ".sample.json.0000000000000000.tmp",
                ".sample.json.0123456789abcdef.tmp",
                ".sample.json.000000000000000.tmp",
                ".sample.json.000000000000000A.tmp",
                ".sample.json.0000000000000000.tmp.xyz",
                ".other.json.0000000000000000.tmp",
                ".sample.x.json.0000000000000000.tmp",
                ".sample-x.json.0000000000000000.tmp",
            ] {
                dated(&folder.join(name), 1000);
            }
            dated(&folder.join(".sample.json.1111111111111111.tmp"), 1400);
            fs::create_dir(folder.join(".sample.json.2222222222222222.tmp")).unwrap();
            symlink(".", folder.join(".sample.json.3333333333333333.tmp")).unwrap();
        }
        let folder = File::open(home.join("rust").join(&dir)).unwrap();
        let removed = sweep_own_temps(&folder, host, Some(now as f64));
        corpus.push((
            Array(vec![s("sweep"), s(&dir), s(host), Value::integer(now)]),
            Ok(Value::integer(removed as i128)),
        ));
    }
    compare(home, corpus);
    assert_eq!(
        fixture_tree(&home.join("rust")),
        fixture_tree(&home.join("python"))
    );
}

// peer_feed.py: def _open_below(anchor, parts)
fn inode(file: File) -> Value {
    Value::integer(file.metadata().unwrap().ino().into())
}

#[test]
// peer_feed.py: def _read_at(directory, name)
fn share_path_and_descriptor_rules() {
    let root = temp();
    let home = root.path();
    let directory = home.join("dir");
    fs::create_dir(&directory).unwrap();
    symlink("dir", home.join("alias")).unwrap();
    symlink("record", directory.join("link")).unwrap();
    fs::write(directory.join("record"), "fixture").unwrap();
    fs::write(directory.join("limit"), vec![b'a'; MAX_FILE]).unwrap();
    fs::write(directory.join("large"), vec![b'a'; MAX_FILE + 1]).unwrap();
    fs::create_dir(directory.join("nested")).unwrap();
    let mut corpus = Vec::new();
    for (name, anchor) in [
        ("/", ""),
        (".", ""),
        ("", ""),
        ("/", "own"),
        ("path", ""),
        ("relative/path", ""),
        ("a/b/c", ""),
        ("path", "own"),
        ("/example/path", ""),
        (SHARE_STATUS, ""),
    ] {
        let path = share_anchor(
            Path::new(name),
            (!anchor.is_empty()).then(|| Path::new(anchor)),
        );
        corpus.push((
            Array(vec![s("anchor"), s(name), s(anchor)]),
            path.map(|path| s(path.to_str().unwrap())),
        ));
    }
    for name in [
        "dir",
        "alias",
        "missing",
        "dir/record",
        "dir/nested",
        "nul\0name",
    ] {
        let parts: Vec<_> = name.split('/').collect();
        corpus.push((
            Array(vec![s("dirs"), s(name)]),
            open_dirs(home, &parts, false).map(inode),
        ));
        corpus.push((
            Array(vec![s("below"), s(name)]),
            open_below(home, Path::new(name)).map(inode),
        ));
    }
    for errno in [2, 13, 20, 40, 62] {
        let error = FeedError::io(std::io::Error::from_raw_os_error(errno), None);
        corpus.push((
            Array(vec![s("refused"), Value::integer(errno.into())]),
            Ok(Bool(refused_folder(&error))),
        ));
    }
    let folder = File::open(directory).unwrap();
    for name in [
        "missing",
        "record",
        "link",
        "limit",
        "large",
        "nested",
        "nul\0name",
    ] {
        let row = read_at(&folder, name).map(|raw| Value::string(String::from_utf8(raw).unwrap()));
        corpus.push((Array(vec![s("read"), s("dir"), s(name)]), row));
    }
    compare(home, corpus);
}

#[test]
// peer_feed.py: def _peer_names(directory)
fn bounded_newest_regular_hosts() {
    let root = temp();
    let home = root.path();
    let mut corpus = Vec::new();
    for count in [0, 1, 31, 32, 33, 256, 257] {
        let name = count.to_string();
        let path = home.join(&name);
        fs::create_dir_all(&path).unwrap();
        for n in 0..count {
            dated(&path.join(format!("pc-{n}.json")), 1000 + n % 3);
        }
        if count == 1 {
            for invalid in [
                ".hidden.json",
                "_private.json",
                "λ.json",
                "pc.data",
                "name.JSON",
            ] {
                dated(&path.join(invalid), 2000);
            }
            symlink("pc-0.json", path.join("alias.json")).unwrap();
            fs::create_dir(path.join("folder.json")).unwrap();
        }
        let directory = File::open(&path).unwrap();
        let names =
            peer_names(&directory).map(|rows| Array(rows.into_iter().map(Value::string).collect()));
        corpus.push((Array(vec![s("names"), s(&name)]), names));
    }
    compare(home, corpus);
}
