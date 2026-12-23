pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_router_install::{router_install_state, router_policy};
use std::fs::{self, File};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use suite_oracle::{corpus, Oracle};

const GEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const STAMP: &str = "20240315T120000Z";
const KIND: &str = "codemode.router.install-fence.v1";
const POLICY_KIND: &str = "codemode.router.policy.v1";

struct Ready {
    root: PathBuf,
    script: String,
    holds: bool,
    install: Option<Value>,
    _guards: Vec<File>,
}

// telemetry.py: def _router_install_state(root)
fn write_mode(path: &Path, body: &[u8], mode: u32) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(mode);
    fs::set_permissions(path, perms).unwrap();
}

// telemetry.py: def _router_install_state(root)
fn fresh(home: &Path, n: &mut u32) -> (PathBuf, PathBuf, String) {
    let id = *n;
    *n += 1;
    let base = home.join(format!("c{id}"));
    let root = base.join("root");
    let bin = base.join("bin");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&bin).unwrap();
    (root, bin, format!("c{id}/bin/pipeline_router.py"))
}

// telemetry.py: def _router_install_state(root)
fn fence_text(state: &str, generation: &str, stamp: &str, since: &str, owner: &str) -> String {
    format!(
        "{{\"schemaVersion\":1,\"kind\":\"{KIND}\",\"state\":\"{state}\",\"generation\":{generation},\"stamp\":{stamp},\"sinceUnix\":{since},\"ownerLock\":{owner}}}"
    )
}

// telemetry.py: def _router_install_state(root)
fn valid_fence(state: &str, owner: &str) -> String {
    fence_text(
        state,
        &format!("\"{GEN}\""),
        &format!("\"{STAMP}\""),
        "1700000000",
        owner,
    )
}

// telemetry.py: def _router_install_state(root)
fn owner_ino(ino: u64) -> String {
    format!("{{\"dev\":0,\"ino\":{ino}}}")
}

// telemetry.py: def _router_policy(root, install)
fn policy_text(concurrency: &str) -> String {
    format!("{{\"schemaVersion\":1,\"kind\":\"{POLICY_KIND}\",\"concurrency\":\"{concurrency}\"}}")
}

// telemetry.py: def _router_policy(root, install)
fn install_obj(state: &str, in_progress: bool, bound: Value) -> Value {
    Value::object(vec![
        ("state", Value::string(state)),
        ("generation", Value::Null),
        ("barrier", Value::Bool(false)),
        ("inProgress", Value::Bool(in_progress)),
        ("ownerLockBound", bound),
    ])
}

// telemetry.py: def _router_install_state(root)
fn touch_fence_py(bin: &Path) {
    fs::write(bin.join("router_fence.py"), b"").unwrap();
}

// telemetry.py: def _router_install_state(root)
fn put_fence(root: &Path, body: &str) {
    write_mode(&root.join("install-fence.json"), body.as_bytes(), 0o600);
}

// telemetry.py: def _router_policy(root, install)
fn put_policy(root: &Path, body: &str, mode: u32) {
    write_mode(&root.join("policy.json"), body.as_bytes(), mode);
}

// telemetry.py: def _router_drain_probe(path)
fn put_lock(root: &Path, mode: u32) -> PathBuf {
    let path = root.join("owner.lock");
    write_mode(&path, b"lock", mode);
    path
}

// telemetry.py: def _router_install_state(root)
fn hold_flock(path: &Path, shared: bool) -> File {
    let file = File::open(path).unwrap();
    if shared {
        file.lock_shared().unwrap();
    } else {
        file.lock().unwrap();
    }
    file
}

// telemetry.py: def _router_install_state(root)
fn path_absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err()
}

// telemetry.py: def _router_policy(root, install)
fn check(oracle: &mut Oracle, uid: u32, ready: &Ready) {
    let case = {
        let mut pairs = vec![
            ("script", Value::string(ready.script.clone())),
            ("root", Value::string(ready.root.to_str().unwrap())),
            ("holds", Value::Bool(ready.holds)),
        ];
        if let Some(install) = &ready.install {
            pairs.push(("install", install.clone()));
        }
        Value::object(pairs)
    };
    let answer = oracle.ask(&case);
    let script = oracle.home.join(&ready.script);
    let install = router_install_state(&ready.root, &script, uid);
    let policy_install = ready.install.as_ref().unwrap_or(&install);
    let holds = ready.holds;
    let policy = router_policy(&ready.root, policy_install, uid, &|| holds);
    let got = Value::Array(vec![install, policy]);
    assert_eq!(
        json::dumps(&got, json::DUMPS_COMPACT),
        json::dumps(&answer, json::DUMPS_COMPACT),
        "{}",
        json::dumps(&case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _router_install_state(root)
fn bare(home: &Path, n: &mut u32, fence_py: bool) -> Ready {
    let (root, bin, script) = fresh(home, n);
    if fence_py {
        touch_fence_py(&bin);
    }
    Ready {
        root,
        script,
        holds: false,
        install: None,
        _guards: Vec::new(),
    }
}

#[test]
// telemetry.py: def _router_install_state(root)
fn router_install_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_router_install.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let home = oracle.home.clone();
    let mut n = 0u32;

    check(&mut oracle, uid, &bare(&home, &mut n, false));
    check(&mut oracle, uid, &bare(&home, &mut n, true));

    for state in ["installing", "installed", "rolling-back", "rolled-back"] {
        let ready = bare(&home, &mut n, false);
        put_fence(&ready.root, &valid_fence(state, "null"));
        check(&mut oracle, uid, &ready);
    }

    let ready = bare(&home, &mut n, false);
    let lock = put_lock(&ready.root, 0o600);
    let ino = fs::metadata(&lock).unwrap().ino();
    put_fence(&ready.root, &valid_fence("installed", &owner_ino(ino)));
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    let lock = put_lock(&ready.root, 0o600);
    let ino = fs::metadata(&lock).unwrap().ino();
    put_fence(
        &ready.root,
        &valid_fence("installed", &owner_ino(ino.wrapping_add(1))),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(&ready.root, &valid_fence("installed", &owner_ino(1)));
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &format!(
            "{{\"schemaVersion\":1,\"kind\":\"{KIND}\",\"state\":\"installed\",\"generation\":\"{GEN}\",\"stamp\":\"{STAMP}\",\"sinceUnix\":1700000000,\"ownerLock\":null,\"extra\":1}}"
        ),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &format!(
            "{{\"schemaVersion\":1,\"kind\":\"{KIND}\",\"state\":\"installed\",\"generation\":\"{GEN}\",\"stamp\":\"{STAMP}\",\"sinceUnix\":1700000000}}"
        ),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, true);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace("\"schemaVersion\":1", "\"schemaVersion\":true"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace("\"schemaVersion\":1", "\"schemaVersion\":1.0"),
    );
    check(&mut oracle, uid, &ready);

    for version in ["0", "3", "-1", "10"] {
        let ready = bare(&home, &mut n, false);
        put_fence(
            &ready.root,
            &valid_fence("installed", "null").replace(
                "\"schemaVersion\":1",
                &format!("\"schemaVersion\":{version}"),
            ),
        );
        check(&mut oracle, uid, &ready);
    }

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace(KIND, "other"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(&ready.root, &valid_fence("pending", "null"));
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace(GEN, &GEN[..63]),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace(GEN, &"A".repeat(64)),
    );
    check(&mut oracle, uid, &ready);

    for length in [65usize, 128] {
        let ready = bare(&home, &mut n, false);
        put_fence(
            &ready.root,
            &valid_fence("installed", "null").replace(GEN, &"ab".repeat(length)[..length]),
        );
        check(&mut oracle, uid, &ready);
    }

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &fence_text("installed", "1", &format!("\"{STAMP}\""), "1", "null"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "null").replace(STAMP, "20240315T120000"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &fence_text(
            "installed",
            &format!("\"{GEN}\""),
            &format!("\"{STAMP}\""),
            "\"1\"",
            "null",
        ),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &format!(
            "{{\"schemaVersion\":1,\"kind\":\"{KIND}\",\"state\":\"installed\",\"generation\":\"{GEN}\",\"stamp\":\"{STAMP}\",\"ownerLock\":null}}"
        ),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "{\"dev\":0,\"ino\":1,\"extra\":1}"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "{\"dev\":0,\"ino\":-1}"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "{\"dev\":0,\"ino\":true}"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_fence(
        &ready.root,
        &valid_fence("installed", "{\"dev\":0,\"ino\":\"1\"}"),
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, true);
    write_mode(&ready.root.join("install-fence.json"), b"not-json", 0o600);
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    write_mode(
        &ready.root.join("install-fence.json"),
        valid_fence("installed", "null").as_bytes(),
        0o644,
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    write_mode(
        &ready.root.join("install-fence.json"),
        &vec![b'x'; 2048],
        0o600,
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    write_mode(
        &ready.root.join("owner.lock.install-barrier"),
        b"barrier",
        0o600,
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    let lock = put_lock(&ready.root, 0o600);
    fs::hard_link(&lock, ready.root.join("owner.lock.install-barrier")).unwrap();
    put_fence(&ready.root, &valid_fence("installed", "null"));
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    put_lock(&ready.root, 0o600);
    write_mode(
        &ready.root.join("owner.lock.install-barrier"),
        b"other",
        0o600,
    );
    check(&mut oracle, uid, &ready);

    let ready = bare(&home, &mut n, false);
    let body = valid_fence("rolling-back", "null");
    put_fence(&ready.root, &body);
    fs::hard_link(
        ready.root.join("install-fence.json"),
        ready.root.join("install-fence.json.link"),
    )
    .unwrap();
    check(&mut oracle, uid, &ready);

    for state in [
        "absent",
        "rolled-back",
        "missing",
        "invalid",
        "installing",
        "rolling-back",
    ] {
        let mut ready = bare(&home, &mut n, false);
        ready.install = Some(install_obj(state, false, Value::Null));
        check(&mut oracle, uid, &ready);
    }

    for in_progress in [true, false] {
        for bound in [Value::Null, Value::Bool(true), Value::Bool(false)] {
            for holds in [true, false] {
                let mut ready = bare(&home, &mut n, false);
                ready.holds = holds;
                ready.install = Some(install_obj("installed", in_progress, bound.clone()));
                put_policy(&ready.root, &policy_text("single"), 0o600);
                put_lock(&ready.root, 0o600);
                check(&mut oracle, uid, &ready);
            }
        }
    }

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_lock(&ready.root, 0o600);
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    put_lock(&ready.root, 0o600);
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("multi"), 0o600);
    put_lock(&ready.root, 0o600);
    check(&mut oracle, uid, &ready);

    let shapes = [
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"single\",\"extra\":1}",
        "{\"schemaVersion\":true,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"single\"}",
        "{\"schemaVersion\":1,\"kind\":\"other\",\"concurrency\":\"single\"}",
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"both\"}",
        "not-json",
    ];
    for body in shapes {
        let mut ready = bare(&home, &mut n, false);
        ready.install = Some(install_obj("installed", false, Value::Null));
        put_policy(&ready.root, body, 0o600);
        check(&mut oracle, uid, &ready);
    }

    for version in ["0", "3", "-1", "10"] {
        let mut ready = bare(&home, &mut n, false);
        ready.install = Some(install_obj("installed", false, Value::Null));
        put_policy(
            &ready.root,
            &format!(
                "{{\"schemaVersion\":{version},\"kind\":\"{POLICY_KIND}\",\"concurrency\":\"single\"}}"
            ),
            0o600,
        );
        check(&mut oracle, uid, &ready);
    }

    for body in [
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"other\"}",
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"\"}",
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":\"Single\"}",
        "{\"schemaVersion\":1,\"kind\":\"codemode.router.policy.v1\",\"concurrency\":null}",
    ] {
        let mut ready = bare(&home, &mut n, false);
        ready.install = Some(install_obj("installed", false, Value::Null));
        put_policy(&ready.root, body, 0o600);
        check(&mut oracle, uid, &ready);
    }

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o644);
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Bool(true)));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    put_lock(&ready.root, 0o600);
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    let lock = put_lock(&ready.root, 0o600);
    ready._guards.push(hold_flock(&lock, false));
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    let lock = put_lock(&ready.root, 0o600);
    ready._guards.push(hold_flock(&lock, true));
    check(&mut oracle, uid, &ready);

    let mut ready = bare(&home, &mut n, false);
    ready.install = Some(install_obj("installed", false, Value::Null));
    put_policy(&ready.root, &policy_text("single"), 0o600);
    put_lock(&ready.root, 0o644);
    check(&mut oracle, uid, &ready);

    let (mut rng, count) = corpus(64);
    let states = ["installing", "installed", "rolling-back", "rolled-back"];
    let conc = ["single", "multi"];
    let bounds = [Value::Null, Value::Bool(true), Value::Bool(false)];
    for _ in 0..count {
        let mut ready = bare(&home, &mut n, rng.below(2) == 0);
        ready.holds = rng.below(2) == 0;
        let piece = rng.below(8);
        let fence_path = ready.root.join("install-fence.json");
        let link_path = ready.root.join("fence-link");
        if path_absent(&fence_path) {
            if piece == 0 {
                put_fence(&ready.root, &valid_fence(rng.choice(&states), "null"));
            } else if piece == 1 {
                let lock = ready.root.join("owner.lock");
                if path_absent(&lock) {
                    let lock = put_lock(&ready.root, 0o600);
                    let ino = fs::metadata(&lock).unwrap().ino();
                    let owner = if rng.below(2) == 0 {
                        owner_ino(ino)
                    } else {
                        owner_ino(ino.wrapping_add(9))
                    };
                    put_fence(&ready.root, &valid_fence(rng.choice(&states), &owner));
                }
            } else if piece == 2 {
                write_mode(&fence_path, b"{", 0o600);
            } else if piece == 3 {
                write_mode(
                    &fence_path,
                    valid_fence("installed", "null").as_bytes(),
                    0o644,
                );
            } else if piece == 4 {
                write_mode(&fence_path, &vec![b'y'; 1500], 0o600);
            } else if piece == 5 {
                symlink("missing", &fence_path).unwrap();
            } else if piece == 6 {
                put_fence(&ready.root, &valid_fence("installed", "null"));
                if path_absent(&link_path) {
                    fs::hard_link(&fence_path, &link_path).unwrap();
                }
            } else if path_absent(&fence_path) {
                put_fence(
                    &ready.root,
                    &valid_fence("installed", "null").replace(GEN, &"A".repeat(64)),
                );
            }
        }
        let lock_piece = rng.below(5);
        let lock_file = ready.root.join("owner.lock");
        let mut lock_path = None;
        if path_absent(&lock_file) {
            if lock_piece == 1 {
                lock_path = Some(put_lock(&ready.root, 0o600));
            } else if lock_piece == 2 {
                lock_path = Some(put_lock(&ready.root, 0o644));
            } else if lock_piece == 3 {
                symlink("missing-lock", &lock_file).unwrap();
            }
        } else if lock_piece == 1 || lock_piece == 2 {
            lock_path = Some(lock_file);
        }
        let barrier = rng.below(4);
        let barrier_path = ready.root.join("owner.lock.install-barrier");
        if path_absent(&barrier_path) {
            if barrier == 1 {
                write_mode(&barrier_path, b"x", 0o600);
            } else if barrier == 2 {
                if let Some(path) = &lock_path {
                    if lock_piece == 1 && path_absent(&barrier_path) {
                        fs::hard_link(path, &barrier_path).unwrap();
                    }
                }
            }
        }
        let policy_piece = rng.below(6);
        let policy_path = ready.root.join("policy.json");
        if path_absent(&policy_path) {
            if policy_piece == 1 {
                put_policy(&ready.root, &policy_text(rng.choice(&conc)), 0o600);
            } else if policy_piece == 2 {
                put_policy(&ready.root, "{\"schemaVersion\":1}", 0o600);
            } else if policy_piece == 3 {
                put_policy(&ready.root, "nope", 0o600);
            } else if policy_piece == 4 {
                put_policy(&ready.root, &policy_text("single"), 0o644);
            } else if policy_piece == 5 {
                symlink("missing-policy", &policy_path).unwrap();
            }
        }
        if rng.below(3) == 0 {
            let bound = rng.choice(&bounds).clone();
            ready.install = Some(install_obj(rng.choice(&states), rng.below(2) == 0, bound));
        }
        if lock_piece == 1 && rng.below(3) == 0 {
            if let Some(path) = &lock_path {
                if fs::symlink_metadata(path).is_ok() {
                    ready._guards.push(hold_flock(path, rng.below(2) == 0));
                }
            }
        }
        check(&mut oracle, uid, &ready);
    }
}
