pub mod suite_oracle;

use agiw_orchestrator_mcp::{
    json::{self, Value as V},
    peer_link::crypto::hex,
    urandom::mkdtemp,
    vendor_sync::{self, digest, Error, VendorState},
};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;
use suite_oracle::{corpus, oracle_io, soup, Cleanup};

const CLI: &[u8] = b"fixture cli\n";
const DATA: &[u8] = b"\xff\x00fixture";
const METADATA: &str =
    r#"{"name":"nisi","version":"1.2.3","license":"Apache-2.0","engines":{"node":">=22"}}"#;

struct Oracle {
    pipe: oracle_io::Oracle,
    home: Cleanup,
    releases: String,
}

impl Oracle {
    // vendor-sync.py: def check(dest)
    fn new() -> Self {
        let home = Cleanup(mkdtemp("vendor-check-").expect("mkdtemp"));
        let pipe = oracle_io::Oracle::new(
            Command::new(oracle_io::python())
                .args([
                    "-I",
                    "-B",
                    "-c",
                    include_str!("vendor_sync.pyfragment"),
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
                ])
                .env_clear()
                .env("HOME", &home.0)
                .env("TMPDIR", &home.0)
                .current_dir(&home.0),
        );
        let mut oracle = Self {
            pipe,
            home,
            releases: String::new(),
        };
        let response = oracle.ask("releases", "");
        let V::Array(pair) = &response else {
            panic!("release URL")
        };
        oracle.releases = pair[1].as_str().unwrap().to_owned();
        oracle
    }

    // vendor-sync.py: def check(dest)
    fn ask(&mut self, op: &str, arg: &str) -> V {
        let request = V::Array(vec![V::string(op), V::string(arg)]);
        let line = self.pipe.ask(&json::dumps(&request, json::DUMPS_COMPACT));
        json::loads_with_message(&line).unwrap()
    }

    // vendor-sync.py: def parse_manifest(data)
    fn parse(&mut self, bytes: &[u8]) {
        let expected = self.ask("parse_manifest", &hex(bytes));
        let actual = response(vendor_sync::parse_manifest(bytes));
        assert_eq!(actual, expected, "{bytes:?}");
    }

    // vendor-sync.py: def check(dest)
    fn tree(&mut self, name: &str) {
        let path = self.home.0.join(name);
        assert_eq!(
            response(vendor_sync::check(&path)),
            self.ask("check", name),
            "check {name}"
        );
        assert_eq!(
            response(vendor_sync::vendor_state(&path).map(state)),
            self.ask("vendor_state", name),
            "vendor_state {name}"
        );
    }

    // vendor-sync.py: def parse_manifest(data)
    fn manifest(&self, version: &str, metadata: &[u8]) -> V {
        let base = &self.releases;
        V::object(vec![
            ("schema", V::integer(1)),
            ("name", V::string("nisi")),
            ("version", V::string(version)),
            ("source_url", V::string(format!("{base}/tag/v{version}"))),
            (
                "archive_url",
                V::string(format!("{base}/download/v{version}/nisi-{version}.tgz")),
            ),
            ("archive_bytes", V::integer(1)),
            ("archive_sha256", V::string("a".repeat(64))),
            ("source_commit", V::string("0".repeat(40))),
            ("license", V::string("Apache-2.0")),
            ("node_requirement", V::string(">=22")),
            (
                "files",
                V::object(vec![
                    ("lib/sub/data.bin", V::string(digest(DATA))),
                    ("package.json", V::string(digest(metadata))),
                    ("bin/nisi.mjs", V::string(digest(CLI))),
                ]),
            ),
        ])
    }

    // vendor-sync.py: def check(dest)
    fn fixture(&self, name: &str, metadata: &[u8]) -> (PathBuf, V) {
        let root = self.home.0.join(name);
        let package = root.join("package");
        fs::create_dir_all(package.join("lib/sub")).unwrap();
        fs::create_dir(package.join("bin")).unwrap();
        fs::write(package.join("package.json"), metadata).unwrap();
        fs::write(package.join("lib/sub/data.bin"), DATA).unwrap();
        let cli = package.join("bin/nisi.mjs");
        fs::write(&cli, CLI).unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o751)).unwrap();
        let manifest = self.manifest("1.2.3", metadata);
        fs::write(root.join("manifest.json"), encoded(&manifest)).unwrap();
        (root, manifest)
    }
}

impl Drop for Oracle {
    // vendor-sync.py: def check(dest)
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.pipe.finish();
        }
    }
}

// vendor-sync.py: def parse_manifest(data)
fn encoded(value: &V) -> Vec<u8> {
    json::dumps(value, json::DUMPS_COMPACT).into_bytes()
}

// vendor-sync.py: def check(dest)
fn response(result: Result<V, Error>) -> V {
    match result {
        Ok(value) => V::Array(vec![V::string("ok"), value]),
        Err(e) => V::Array(vec![V::string(e.class), V::string(e.message)]),
    }
}

// vendor-sync.py: def vendor_state(path)
fn state(snapshot: VendorState) -> V {
    let package = snapshot.package.map_or(V::Null, |(mode, files)| {
        let rows = files
            .into_iter()
            .map(|(name, (mode, hash))| {
                V::Array(vec![
                    V::string(name),
                    V::Array(vec![
                        V::integer(mode.into()),
                        hash.map_or(V::Null, V::string),
                    ]),
                ])
            })
            .collect();
        V::Array(vec![V::integer(mode.into()), V::Array(rows)])
    });
    V::Array(vec![
        V::integer(snapshot.dev.into()),
        V::integer(snapshot.ino.into()),
        snapshot.pin.map_or(V::Null, |bytes| V::string(hex(&bytes))),
        package,
        V::integer(snapshot.dest_mode.into()),
        snapshot
            .pin_mode
            .map_or(V::Null, |mode| V::integer(mode.into())),
    ])
}

// vendor-sync.py: def parse_manifest(data)
fn without(value: &V, key: &str) -> V {
    let V::Object(pairs) = value else {
        panic!("object")
    };
    V::Object(pairs.iter().filter(|(k, _)| k != key).cloned().collect())
}

#[test]
// vendor-sync.py: def unique_keys(items)
fn byte_encodings_and_object_pairs() {
    let mut oracle = Oracle::new();
    let mut good = oracle.manifest("1.2.3", METADATA.as_bytes());
    good.set("extra", V::string("é🦀"));
    let text = json::dumps_unicode(&good, json::DUMPS_COMPACT)
        .into_string()
        .unwrap();
    for bom in ["", "\u{feff}"] {
        let raw = format!("{bom}{text}");
        oracle.parse(raw.as_bytes());
        oracle.parse(
            &raw.encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>(),
        );
        oracle.parse(
            &raw.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        oracle.parse(
            &raw.chars()
                .flat_map(|c| u32::from(c).to_be_bytes())
                .collect::<Vec<_>>(),
        );
        oracle.parse(
            &raw.chars()
                .flat_map(|c| u32::from(c).to_le_bytes())
                .collect::<Vec<_>>(),
        );
    }
    for bytes in [
        b"".as_slice(),
        b"{",
        b"[]",
        b"null",
        b"{} trailing",
        b"\xff",
        b"\xc2",
        b"\xff\xfe{",
        b"\x00\x00\xfe\xff\x00",
        b"{\"x\":\x80}",
        br#"{"schema":1,"schema":2}"#,
        br#"{"a":[{"b":1,"\u0062":2}]}"#,
        br#"{"a":{"nested":{"x":true,"x":null}}}"#,
        br#"{"a":{"x":1,"x":2},bad}"#,
        br#"{"a":1,"a":2,}"#,
        br#"{"a":1,"\u0061":2}"#,
        br#"{"\ud800":1,"\ud800":2}"#,
    ] {
        oracle.parse(bytes);
    }
    oracle.parse(
        format!(
            "{}{}{}",
            "[".repeat(160),
            r#"{"x":1,"x":2}"#,
            "]".repeat(160)
        )
        .as_bytes(),
    );
    oracle.parse("9".repeat(4301).as_bytes());
}

#[test]
// vendor-sync.py: def parse_manifest(data)
fn manifest_fields_and_validation_order() {
    let mut oracle = Oracle::new();
    let good = oracle.manifest("1.2.3", METADATA.as_bytes());
    oracle.parse(&encoded(&good));
    let V::Object(fields) = &good else {
        panic!("manifest")
    };
    for (key, _) in fields {
        let key = key.as_str().unwrap();
        oracle.parse(&encoded(&without(&good, key)));
        for bad in [
            V::Null,
            V::Bool(true),
            V::integer(0),
            V::Float(1.0),
            V::string(""),
            V::Array(vec![]),
            V::Object(vec![]),
        ] {
            let mut changed = good.clone();
            changed.set(key, bad);
            oracle.parse(&encoded(&changed));
        }
    }
    for version in [
        "01.002.03",
        "1.2.3-A0.rc-3",
        "1.2",
        "1.2.3.4",
        "1.2.3-",
        "v1.2.3",
        "1.2.3-rc..1",
        "1.2.3-rc--a",
        "1.2.3+build",
        "١.2.3",
        "1.2.3\n",
        "1.2.3-ß",
    ] {
        oracle.parse(&encoded(&oracle.manifest(version, METADATA.as_bytes())));
    }
    for (key, value) in [
        ("name", V::string("Nisi")),
        ("source_url", V::string("wrong")),
        ("archive_url", V::string("wrong")),
        ("archive_bytes", V::integer(-1)),
        ("archive_bytes", V::integer(67_108_864)),
        ("archive_bytes", V::integer(67_108_865)),
        ("archive_bytes", V::integer(i128::MAX)),
        ("archive_sha256", V::string("A".repeat(64))),
        ("archive_sha256", V::string("a".repeat(63))),
        ("source_commit", V::string("F".repeat(40))),
        ("source_commit", V::string("0".repeat(41))),
        ("license", V::string(" ")),
        ("files", V::object(vec![("bad", V::Null)])),
        (
            "files",
            V::object(vec![("z", V::string("x")), ("../a", V::Null)]),
        ),
        (
            "files",
            V::object(vec![("z.", V::Null), ("a", V::string("x"))]),
        ),
    ] {
        let mut changed = good.clone();
        changed.set(key, value);
        oracle.parse(&encoded(&changed));
    }
    for (bad, missing) in [
        ("version", "name"),
        ("source_url", "archive_url"),
        ("archive_sha256", "source_commit"),
        ("license", "node_requirement"),
    ] {
        let mut changed = without(&good, missing);
        changed.set(bad, V::string(""));
        oracle.parse(&encoded(&changed));
    }
}

#[test]
// vendor-sync.py: def path_parts(name)
fn file_paths_and_seeded_manifest_mutations() {
    let mut oracle = Oracle::new();
    let mut manifest = oracle.manifest("1.2.3", METADATA.as_bytes());
    for name in [
        "",
        "/",
        "/x",
        "a/",
        "a//b",
        ".",
        "..",
        "../a",
        "a/.../x",
        "a/b.",
        "a\\b",
        "a\0b",
        "a b",
        "a:b",
        "é",
        "a'b",
        "a'\"b",
        "a\nb",
        "a/\u{00a0}",
        "a/Con",
        "PrN.log",
        "aux",
        "nUl.d.ts",
        "a/C0M1",
        "a/com0.b",
        "lPt9",
        "COM10",
        "LPT",
        ".hidden",
        "a/...x",
        "a_b/X-9.js",
    ] {
        manifest.set("files", V::object(vec![(name, V::string(digest(DATA)))]));
        oracle.parse(&encoded(&manifest));
    }
    let (mut rng, count) = corpus(96);
    for _ in 0..count {
        let mut changed = oracle.manifest("1.2.3", METADATA.as_bytes());
        let key = *rng.choice(&[
            "schema",
            "name",
            "version",
            "archive_bytes",
            "source_url",
            "archive_url",
            "source_commit",
            "archive_sha256",
            "license",
            "node_requirement",
            "files",
            "extra",
        ]);
        let text = soup(&mut rng, 6);
        let value = match rng.below(5) {
            0 => V::integer(rng.below(80_000_000) as i128),
            1 => V::Bool(rng.below(2) == 0),
            2 => V::object(vec![(&text, V::string(digest(DATA)))]),
            3 => V::Array(vec![V::string(text)]),
            _ => V::string(text),
        };
        changed.set(key, value);
        oracle.parse(&encoded(&changed));
    }
}

#[test]
// vendor-sync.py: def vendor_state(path)
fn root_entries_links_and_io_errors() {
    let mut oracle = Oracle::new();
    let home = oracle.home.0.clone();
    oracle.tree("absent'file");
    fs::write(home.join("plain"), []).unwrap();
    oracle.tree("plain");
    oracle.tree("plain/child");
    let root = home.join("dest");
    fs::create_dir(&root).unwrap();
    oracle.tree("dest");
    fs::create_dir(root.join("package")).unwrap();
    oracle.tree("dest");
    fs::remove_dir(root.join("package")).unwrap();
    let pin = root.join("manifest.json");
    fs::write(
        &pin,
        encoded(&oracle.manifest("1.2.3", METADATA.as_bytes())),
    )
    .unwrap();
    oracle.tree("dest");
    fs::create_dir(root.join("package")).unwrap();
    oracle.tree("dest");
    fs::write(root.join("extra"), []).unwrap();
    oracle.tree("dest");
    let (valid, _) = oracle.fixture("valid", METADATA.as_bytes());
    symlink(&valid, home.join("linked")).unwrap();
    oracle.tree("linked");
    oracle.tree("linked/.");
    for entry in [
        "manifest.json",
        "package",
        "package/bin",
        "package/lib/sub",
        "package/bin/nisi.mjs",
        "package/package.json",
    ] {
        let (tree, _) = oracle.fixture("links", METADATA.as_bytes());
        let path = tree.join(entry);
        fs::rename(&path, home.join("target")).unwrap();
        symlink(home.join("target"), &path).unwrap();
        oracle.tree("links");
        fs::remove_file(&path).unwrap();
        oracle.tree("links");
        fs::rename(home.join("target"), &path).unwrap();
        fs::remove_dir_all(tree).unwrap();
    }
}

#[test]
// vendor-sync.py: def check(dest)
fn package_contents_modes_and_hash_order() {
    let mut oracle = Oracle::new();
    for kind in [
        "good",
        "bad-pin",
        "bad-encoding",
        "duplicate-pin",
        "pin-dir",
        "package-file",
        "missing",
        "extra",
        "nested-extra",
        "nested-missing",
        "dir-as-file",
        "file-as-dir",
        "cli-mode",
        "bad-hash",
        "two-hashes",
        "missing-cli",
        "missing-metadata",
        "overlap",
        "no-read",
    ] {
        let (root, mut manifest) = oracle.fixture(kind, METADATA.as_bytes());
        let pin = root.join("manifest.json");
        let package = root.join("package");
        let cli = package.join("bin/nisi.mjs");
        let data = package.join("lib/sub/data.bin");
        match kind {
            "good" => (),
            "bad-pin" => fs::write(&pin, b"{}").unwrap(),
            "bad-encoding" => fs::write(&pin, b"\xff").unwrap(),
            "duplicate-pin" => fs::write(&pin, br#"{"x":{"a":1,"a":2}}"#).unwrap(),
            "pin-dir" => {
                fs::remove_file(&pin).unwrap();
                fs::create_dir(&pin).unwrap();
            }
            "package-file" => {
                fs::remove_dir_all(&package).unwrap();
                fs::write(&package, []).unwrap();
            }
            "missing" => fs::remove_dir_all(package.join("lib")).unwrap(),
            "extra" => fs::create_dir(package.join("extra")).unwrap(),
            "nested-extra" => fs::write(package.join("lib/sub/extra"), []).unwrap(),
            "nested-missing" => fs::remove_file(&data).unwrap(),
            "dir-as-file" => {
                fs::remove_file(&data).unwrap();
                fs::create_dir(&data).unwrap();
            }
            "file-as-dir" => {
                fs::remove_dir_all(package.join("bin")).unwrap();
                fs::write(package.join("bin"), []).unwrap();
            }
            "cli-mode" => fs::set_permissions(&cli, fs::Permissions::from_mode(0o655)).unwrap(),
            "bad-hash" => fs::write(&cli, b"change").unwrap(),
            "two-hashes" => {
                fs::write(&cli, b"change").unwrap();
                fs::write(&data, b"also changed").unwrap();
            }
            "missing-cli" | "missing-metadata" => {
                let entry = if kind == "missing-cli" {
                    "bin/nisi.mjs"
                } else {
                    "package.json"
                };
                let files = without(manifest.get("files").unwrap(), entry);
                manifest.set("files", files);
                fs::write(&pin, encoded(&manifest)).unwrap();
                fs::remove_file(package.join(entry)).unwrap();
                if kind == "missing-cli" {
                    fs::remove_dir(package.join("bin")).unwrap();
                }
            }
            "overlap" => {
                let mut files = manifest.get("files").unwrap().clone();
                files.set("lib", V::string(digest(DATA)));
                manifest.set("files", files);
                fs::write(&pin, encoded(&manifest)).unwrap();
            }
            "no-read" => fs::set_permissions(&data, fs::Permissions::from_mode(0o000)).unwrap(),
            _ => unreachable!(),
        }
        oracle.tree(kind);
    }
}

#[test]
// vendor-sync.py: def check(dest)
fn metadata_after_hash_verification() {
    let mut oracle = Oracle::new();
    for metadata in [
        "[]".to_string(),
        "{}".to_string(),
        "{".to_string(),
        METADATA.replace("nisi", "other"),
        METADATA.replace("1.2.3", "1.2.4"),
        METADATA.replace("Apache-2.0", "MIT"),
        METADATA.replace("engines", "other"),
        METADATA.replace(r#"{"node":">=22"}"#, "null"),
        METADATA.replace(">=22", ">=24"),
        METADATA.replace(r#""node":"#, r#""node":1,"node":"#),
        format!("\u{feff}{METADATA}"),
    ] {
        let (root, _) = oracle.fixture("metadata", metadata.as_bytes());
        oracle.tree("metadata");
        fs::remove_dir_all(root).unwrap();
    }
    oracle.fixture("invalid-bytes", b"\xff");
    oracle.tree("invalid-bytes");
}

#[test]
// vendor-sync.py: def package_state(directory, files)
fn seeded_tree_mutations() {
    let mut oracle = Oracle::new();
    let (mut rng, count) = corpus(48);
    for _ in 0..count {
        let (root, mut manifest) = oracle.fixture("mutated", METADATA.as_bytes());
        let package = root.join("package");
        let name = *rng.choice(&["lib/sub/data.bin", "package.json", "bin/nisi.mjs"]);
        let path = package.join(name);
        let data = soup(&mut rng, 8);
        match rng.below(7) {
            0 => fs::remove_file(path).unwrap(),
            1 => fs::write(path, data).unwrap(),
            2 => fs::set_permissions(
                path,
                fs::Permissions::from_mode((rng.below(0o1000) as u32) | 0o400),
            )
            .unwrap(),
            3 => fs::write(path.with_extension("extra"), data).unwrap(),
            4 => {
                fs::remove_file(&path).unwrap();
                symlink("absent", path).unwrap();
            }
            n => {
                let mut files = manifest.get("files").unwrap().clone();
                files.set(name, V::string(digest(data.as_bytes())));
                manifest.set("files", files);
                fs::write(root.join("manifest.json"), encoded(&manifest)).unwrap();
                if n == 6 {
                    fs::write(path, data).unwrap();
                }
            }
        }
        oracle.tree("mutated");
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
// vendor-sync.py: def parse_manifest(data)
fn manifest_object_pairs_depth() {
    let mut oracle = Oracle::new();
    for pattern in ["[", "{", "[{", "{["] {
        for depth in 9996..=10000 {
            let levels: String = pattern.chars().cycle().take(depth).collect();
            let open = levels.replace('{', r#"{"a":"#);
            let close: String = levels
                .chars()
                .rev()
                .map(|c| if c == '[' { ']' } else { '}' })
                .collect();
            let data = format!("{open}0{close}");
            let expected = oracle.ask("parse_manifest", &hex(data.as_bytes()));
            let actual = response(vendor_sync::parse_manifest(data.as_bytes()));
            assert_eq!(actual, expected, "{pattern} at {depth}");
        }
    }
}

#[test]
// vendor-sync.py: def unique_keys(items)
fn manifest_depth_error_precedence() {
    let mut oracle = Oracle::new();
    for leaf in [
        r#"{"a":0,"a":1}"#,
        r#"{"a":0,"a":1,}"#,
        r#"{"x":{"a":0,"a":1},bad}"#,
    ] {
        for depth in 9993..=9997 {
            let data = format!("{}{leaf}{}", "[".repeat(depth), "]".repeat(depth));
            let expected = oracle.ask("parse_manifest", &hex(data.as_bytes()));
            let actual = response(vendor_sync::parse_manifest(data.as_bytes()));
            assert_eq!(actual, expected, "{leaf} inside {depth} arrays");
        }
    }
}

#[test]
// vendor-sync.py: def package_state(directory, files)
fn deep_package_with_descriptor_limit() {
    let mut oracle = Oracle::new();
    let (root, manifest) = oracle.fixture("deep", METADATA.as_bytes());
    let mut text = String::from_utf8(encoded(&manifest)).unwrap();
    let package = root.join("package");
    let prefix = "a/".repeat(40);
    fs::create_dir_all(package.join(&prefix)).unwrap();
    fs::rename(package.join("lib"), package.join(&prefix).join("lib")).unwrap();
    text = text.replace("lib/sub/data.bin", &format!("{prefix}lib/sub/data.bin"));
    fs::write(root.join("manifest.json"), text).unwrap();
    assert_eq!(
        oracle.ask("limited", env!("CARGO_BIN_EXE_vendor-sync")),
        V::Array(vec![V::string("ok"), V::Bool(true)])
    );
}
