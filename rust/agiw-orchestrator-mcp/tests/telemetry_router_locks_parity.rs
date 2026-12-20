pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_router_locks::{
    any_run_lock_live, probe_lock, router_drain_probe,
};
use std::fs::{self, File};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use suite_oracle::{corpus, Oracle};

// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn check_probe(oracle: &mut Oracle, uid: u32, rel: &str, bound: Option<u64>, links: u64) {
    let mut pairs = vec![
        ("fn", Value::string("probe_lock")),
        ("path", Value::string(rel)),
        ("links", Value::integer(i128::from(links))),
    ];
    if let Some(ino) = bound {
        pairs.push(("bound_ino", Value::integer(i128::from(ino))));
    }
    let case = Value::object(pairs);
    let answer = oracle.ask(&case);
    let got = Value::string(probe_lock(&oracle.home.join(rel), uid, bound, links));
    assert_eq!(
        json::dumps(&answer, json::DUMPS_COMPACT),
        json::dumps(&got, json::DUMPS_COMPACT),
        "{rel}"
    );
}

// telemetry.py: def _any_run_lock_live(lock_dir: Path) -> bool
fn check_any(oracle: &mut Oracle, uid: u32, rel: &str) {
    let case = Value::object(vec![
        ("fn", Value::string("any_run_lock_live")),
        ("path", Value::string(rel)),
    ]);
    let answer = oracle.ask(&case);
    let got = Value::Bool(any_run_lock_live(&oracle.home.join(rel), uid));
    assert_eq!(
        json::dumps(&answer, json::DUMPS_COMPACT),
        json::dumps(&got, json::DUMPS_COMPACT),
        "{rel}"
    );
}

// telemetry.py: def _router_drain_probe(path: Path) -> str
fn check_drain(oracle: &mut Oracle, uid: u32, rel: &str) {
    let case = Value::object(vec![
        ("fn", Value::string("router_drain_probe")),
        ("path", Value::string(rel)),
    ]);
    let answer = oracle.ask(&case);
    let got = Value::string(router_drain_probe(&oracle.home.join(rel), uid));
    assert_eq!(
        json::dumps(&answer, json::DUMPS_COMPACT),
        json::dumps(&got, json::DUMPS_COMPACT),
        "{rel}"
    );
}

#[test]
// telemetry.py: def _probe_lock(path: Path, *, bound_ino: int | None = None, links: int = 1) -> str
fn router_locks_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_locks.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let home = oracle.home.clone();
    let write_mode = |path: &Path, mode: u32| {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"k").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let private_dir = |rel: &str| {
        let path = home.join(rel);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    };

    fs::create_dir_all(home.join("probe")).unwrap();
    check_probe(&mut oracle, uid, "probe/missing.lock", None, 1);
    write_mode(&home.join("probe/target"), 0o600);
    symlink("target", home.join("probe/sym.lock")).unwrap();
    check_probe(&mut oracle, uid, "probe/sym.lock", None, 1);
    fs::create_dir(home.join("probe/not-a-file")).unwrap();
    check_probe(&mut oracle, uid, "probe/not-a-file", None, 1);
    write_mode(&home.join("probe/open.lock"), 0o644);
    check_probe(&mut oracle, uid, "probe/open.lock", None, 1);
    write_mode(&home.join("probe/hl-a.lock"), 0o600);
    fs::hard_link(home.join("probe/hl-a.lock"), home.join("probe/hl-b.lock")).unwrap();
    check_probe(&mut oracle, uid, "probe/hl-a.lock", None, 1);
    check_probe(&mut oracle, uid, "probe/hl-a.lock", None, 2);
    write_mode(&home.join("probe/bound.lock"), 0o600);
    let bound_ino = fs::metadata(home.join("probe/bound.lock")).unwrap().ino();
    check_probe(&mut oracle, uid, "probe/bound.lock", Some(bound_ino), 1);
    check_probe(
        &mut oracle,
        uid,
        "probe/bound.lock",
        Some(bound_ino.wrapping_add(1)),
        1,
    );
    write_mode(&home.join("probe/free.lock"), 0o600);
    check_probe(&mut oracle, uid, "probe/free.lock", None, 1);
    check_drain(&mut oracle, uid, "probe/free.lock");
    check_drain(&mut oracle, uid, "probe/missing.lock");
    check_drain(&mut oracle, uid, "probe/open.lock");
    {
        write_mode(&home.join("probe/ex.lock"), 0o600);
        let file = File::options()
            .read(true)
            .write(true)
            .open(home.join("probe/ex.lock"))
            .unwrap();
        file.lock().unwrap();
        check_probe(&mut oracle, uid, "probe/ex.lock", None, 1);
        check_drain(&mut oracle, uid, "probe/ex.lock");
        drop(file);
    }
    {
        write_mode(&home.join("probe/sh.lock"), 0o600);
        let file = File::options()
            .read(true)
            .write(true)
            .open(home.join("probe/sh.lock"))
            .unwrap();
        file.lock_shared().unwrap();
        check_probe(&mut oracle, uid, "probe/sh.lock", None, 1);
        check_drain(&mut oracle, uid, "probe/sh.lock");
        drop(file);
    }

    check_any(&mut oracle, uid, "any/missing");
    fs::create_dir_all(home.join("any/open")).unwrap();
    fs::set_permissions(home.join("any/open"), fs::Permissions::from_mode(0o755)).unwrap();
    check_any(&mut oracle, uid, "any/open");
    private_dir("any/real");
    symlink("real", home.join("any/link")).unwrap();
    check_any(&mut oracle, uid, "any/link");
    private_dir("any/empty");
    check_any(&mut oracle, uid, "any/empty");
    private_dir("any/names");
    write_mode(&home.join("any/names/readme"), 0o644);
    write_mode(&home.join("any/names/notes.txt"), 0o600);
    check_any(&mut oracle, uid, "any/names");
    private_dir("any/free");
    write_mode(&home.join("any/free/a.lock"), 0o600);
    check_any(&mut oracle, uid, "any/free");
    {
        private_dir("any/held");
        write_mode(&home.join("any/held/a.lock"), 0o600);
        let file = File::options()
            .read(true)
            .write(true)
            .open(home.join("any/held/a.lock"))
            .unwrap();
        file.lock().unwrap();
        check_any(&mut oracle, uid, "any/held");
        drop(file);
    }
    private_dir("any/unsafe");
    write_mode(&home.join("any/unsafe/a.lock"), 0o644);
    check_any(&mut oracle, uid, "any/unsafe");
    private_dir("any/dangling");
    symlink("missing-target", home.join("any/dangling/a.lock")).unwrap();
    check_any(&mut oracle, uid, "any/dangling");

    let (mut rng, count) = corpus(64);
    for i in 0..count {
        if rng.below(8) == 0 {
            let rel = format!("absent-{i}");
            check_any(&mut oracle, uid, &rel);
            check_probe(&mut oracle, uid, &rel, None, 1);
            check_drain(&mut oracle, uid, &rel);
            continue;
        }
        let dir_rel = format!("z{i}");
        private_dir(&dir_rel);
        if rng.below(6) == 0 {
            fs::set_permissions(home.join(&dir_rel), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut holders = Vec::new();
        let mut rels = Vec::new();
        let entries = rng.below(6);
        for j in 0..entries {
            let kind = rng.below(10);
            let rel = match kind {
                0 | 1 | 5 | 6 => format!("{dir_rel}/e{j}.lock"),
                2 => format!("{dir_rel}/dangle{j}.lock"),
                3 => format!("{dir_rel}/note{j}.txt"),
                4 => format!("{dir_rel}/sub{j}"),
                7 => format!("{dir_rel}/hl{j}.lock"),
                8 => format!("{dir_rel}/dir{j}.lock"),
                _ => format!("{dir_rel}/alias{j}"),
            };
            let path = home.join(&rel);
            match kind {
                0 => write_mode(&path, 0o600),
                1 => write_mode(&path, 0o644),
                2 => symlink("missing-target", &path).unwrap(),
                3 => write_mode(&path, 0o644),
                4 => {
                    fs::create_dir(&path).unwrap();
                }
                5 | 6 => {
                    write_mode(&path, 0o600);
                    let file = File::options().read(true).write(true).open(&path).unwrap();
                    if kind == 5 {
                        file.lock().unwrap();
                    } else {
                        file.lock_shared().unwrap();
                    }
                    holders.push(file);
                }
                7 => {
                    write_mode(&path, 0o600);
                    let other = home.join(format!("{dir_rel}/hlb{j}.lock"));
                    fs::hard_link(&path, &other).unwrap();
                    rels.push(format!("{dir_rel}/hlb{j}.lock"));
                }
                8 => {
                    fs::create_dir(&path).unwrap();
                }
                _ => {
                    write_mode(&home.join(format!("{dir_rel}/src{j}")), 0o600);
                    symlink(format!("src{j}"), &path).unwrap();
                }
            }
            rels.push(rel);
        }
        check_any(&mut oracle, uid, &dir_rel);
        if rng.below(5) == 0 {
            let link_rel = format!("{dir_rel}-link");
            symlink(format!("z{i}"), home.join(&link_rel)).unwrap();
            check_any(&mut oracle, uid, &link_rel);
        }
        for rel in &rels {
            let full = home.join(rel);
            let ino = fs::metadata(&full).ok().map(|meta| meta.ino());
            let bound = match rng.below(3) {
                0 => None,
                1 => ino,
                _ => Some(ino.unwrap_or(1).wrapping_add(9)),
            };
            let links = if rng.below(2) == 0 { 1 } else { 2 };
            check_probe(&mut oracle, uid, rel, bound, links);
            check_drain(&mut oracle, uid, rel);
        }
        let missing = format!("{dir_rel}/no-such.lock");
        check_probe(&mut oracle, uid, &missing, None, 1);
        check_drain(&mut oracle, uid, &missing);
        drop(holders);
    }
}
