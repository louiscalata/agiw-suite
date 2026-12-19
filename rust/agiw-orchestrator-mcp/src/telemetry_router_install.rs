use crate::json::Value;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const ROUTER_SMALL_MAX: usize = 1024;
const ROUTER_FENCE_KIND: &str = "codemode.router.install-fence.v1";
const ROUTER_POLICY_KIND: &str = "codemode.router.policy.v1";
const ROUTER_BARRIER: &str = "owner.lock.install-barrier";

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn sha256_fullmatch(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 64
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn stamp_fullmatch(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 16 {
        return false;
    }
    let date = bytes
        .get(..8)
        .is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    let time = bytes
        .get(9..15)
        .is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    date && bytes.get(8) == Some(&b'T') && time && bytes.get(15) == Some(&b'Z')
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn is_reg(meta: &std::fs::Metadata) -> bool {
    meta.mode() & 0o170000 == 0o100000
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn keys_are(pairs: &[(crate::json::PyStr, Value)], expected: &[&str]) -> bool {
    pairs
        .iter()
        .all(|(key, _)| expected.iter().any(|item| key == item))
        && expected
            .iter()
            .all(|item| pairs.iter().any(|(key, _)| key == item))
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn non_negative_int(value: &Value) -> bool {
    matches!(value, Value::Integer(lexeme) if !lexeme.starts_with('-'))
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn bound_acceptable(bound: Option<&Value>) -> bool {
    match bound {
        None | Some(Value::Null) => true,
        Some(Value::Object(pairs)) => {
            const KEYS: [&str; 2] = ["dev", "ino"];
            let Some(object) = bound else {
                return false;
            };
            keys_are(pairs, &KEYS)
                && KEYS
                    .iter()
                    .all(|key| object.get(*key).is_some_and(non_negative_int))
        }
        Some(_) => false,
    }
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn fence_acceptable(fence: &Value) -> bool {
    let Value::Object(pairs) = fence else {
        return false;
    };
    const KEYS: [&str; 7] = [
        "schemaVersion",
        "kind",
        "state",
        "generation",
        "stamp",
        "sinceUnix",
        "ownerLock",
    ];
    if !keys_are(pairs, &KEYS) {
        return false;
    }
    if !matches!(fence.get("schemaVersion"), Some(Value::Integer(lexeme)) if lexeme == "1") {
        return false;
    }
    if fence.get("kind").and_then(Value::as_str) != Some(ROUTER_FENCE_KIND) {
        return false;
    }
    if !matches!(
        fence.get("state").and_then(Value::as_str),
        Some("installing" | "installed" | "rolling-back" | "rolled-back")
    ) {
        return false;
    }
    if !fence
        .get("generation")
        .and_then(Value::as_str)
        .is_some_and(sha256_fullmatch)
    {
        return false;
    }
    if !fence
        .get("stamp")
        .and_then(Value::as_str)
        .is_some_and(stamp_fullmatch)
    {
        return false;
    }
    if !fence
        .get("sinceUnix")
        .is_some_and(crate::telemetry_records::finite)
    {
        return false;
    }
    bound_acceptable(fence.get("ownerLock"))
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
fn ino_eq(inode: u64, lexeme: &str) -> bool {
    lexeme
        .parse::<u128>()
        .is_ok_and(|number| number == u128::from(inode))
}

// telemetry.py: def _router_install_state(root: Path) -> dict[str, Any]
pub fn router_install_state(root: &Path, router_script: &Path, uid: u32) -> Value {
    let mut state = "absent".to_string();
    let mut generation = Value::Null;
    let mut owner_lock_bound = Value::Null;
    let barrier_exists = std::fs::symlink_metadata(root.join(ROUTER_BARRIER)).is_ok();
    let lock = std::fs::symlink_metadata(root.join("owner.lock")).ok();
    let barrier = barrier_exists
        && lock
            .as_ref()
            .is_some_and(|meta| is_reg(meta) && meta.nlink() == 2);
    let fence_path = root.join("install-fence.json");
    let mut reader = |path: &Path, limit: usize| crate::telemetry_live::safe_file(path, limit, uid);
    let mut sleeper = std::thread::sleep;
    let (status, fence) = crate::telemetry_live::observe_retry(
        &fence_path,
        ROUTER_SMALL_MAX,
        &mut reader,
        &mut sleeper,
    );
    if status == "ok" {
        if fence.as_ref().is_some_and(fence_acceptable) {
            if let Some(fence) = fence.as_ref() {
                if let Some(text) = fence.get("state").and_then(Value::as_str) {
                    state = text.to_string();
                }
                if let Some(value) = fence.get("generation") {
                    generation = value.clone();
                }
                let bound = fence.get("ownerLock");
                let bound_present = bound.is_some_and(|value| !matches!(value, Value::Null));
                if bound_present {
                    if let Some(meta) = lock.as_ref() {
                        if let Some(Value::Integer(lexeme)) =
                            bound.and_then(|value| value.get("ino"))
                        {
                            owner_lock_bound = Value::Bool(ino_eq(meta.ino(), lexeme));
                        }
                    }
                }
            }
        } else {
            state = "invalid".to_string();
        }
    } else if status == "unreadable" {
        state = "invalid".to_string();
    } else if std::fs::symlink_metadata(router_script.with_file_name("router_fence.py")).is_ok() {
        state = "missing".to_string();
    }
    let in_progress = state == "installing" || state == "rolling-back" || barrier;
    Value::object(vec![
        ("state", Value::string(state)),
        ("generation", generation),
        ("barrier", Value::Bool(barrier)),
        ("inProgress", Value::Bool(in_progress)),
        ("ownerLockBound", owner_lock_bound),
    ])
}

// telemetry.py: def _router_policy(root: Path, install: dict[str, Any]) -> dict[str, Any]
fn policy_acceptable(value: &Value) -> bool {
    let Value::Object(pairs) = value else {
        return false;
    };
    const KEYS: [&str; 3] = ["schemaVersion", "kind", "concurrency"];
    pairs
        .iter()
        .all(|(key, _)| KEYS.iter().any(|item| key == item))
        && KEYS
            .iter()
            .all(|item| pairs.iter().any(|(key, _)| key == item))
        && matches!(value.get("schemaVersion"), Some(Value::Integer(lexeme)) if lexeme == "1")
        && value.get("kind").and_then(Value::as_str) == Some(ROUTER_POLICY_KIND)
        && matches!(
            value.get("concurrency").and_then(Value::as_str),
            Some("single" | "multi")
        )
}

// telemetry.py: def _router_policy(root: Path, install: dict[str, Any]) -> dict[str, Any]
fn policy_record(policy: Value, source: &str, drain_state: &str, draining: bool) -> Value {
    Value::object(vec![
        ("policy", policy),
        ("source", Value::string(source)),
        ("drainState", Value::string(drain_state)),
        ("draining", Value::Bool(draining)),
        ("sharedHolders", Value::Array(Vec::new())),
    ])
}

// telemetry.py: def _router_policy(root: Path, install: dict[str, Any]) -> dict[str, Any]
pub fn router_policy(
    root: &Path,
    install: &Value,
    uid: u32,
    monitor_holds: &dyn Fn() -> bool,
) -> Value {
    let state = install.get("state").and_then(Value::as_str);
    if matches!(state, Some("absent" | "rolled-back")) {
        return policy_record(
            Value::string("single"),
            "legacy-router",
            "not-applicable",
            false,
        );
    }
    if matches!(state, Some("missing" | "invalid")) {
        let source = format!("fence-{}", state.unwrap_or(""));
        return policy_record(Value::Null, source.as_str(), "unknown", false);
    }
    let policy_path = root.join("policy.json");
    let mut reader = |path: &Path, limit: usize| crate::telemetry_live::safe_file(path, limit, uid);
    let mut sleeper = std::thread::sleep;
    let (status, value) = crate::telemetry_live::observe_retry(
        &policy_path,
        ROUTER_SMALL_MAX,
        &mut reader,
        &mut sleeper,
    );
    let (policy, source) = if status == "absent" {
        ("single".to_string(), "default".to_string())
    } else if status == "ok" && value.as_ref().is_some_and(policy_acceptable) {
        let concurrency = value
            .as_ref()
            .and_then(|item| item.get("concurrency"))
            .and_then(Value::as_str)
            .unwrap_or("single");
        (concurrency.to_string(), "file".to_string())
    } else {
        return policy_record(Value::Null, "invalid", "unknown", false);
    };
    if policy != "single" {
        return policy_record(
            Value::string(policy.as_str()),
            source.as_str(),
            "not-applicable",
            false,
        );
    }
    let mut drain = "unknown";
    if state == Some("installed")
        && matches!(install.get("inProgress"), Some(Value::Bool(false)))
        && !matches!(install.get("ownerLockBound"), Some(Value::Bool(false)))
        && !monitor_holds()
    {
        drain = crate::telemetry_router_locks::router_drain_probe(&root.join("owner.lock"), uid);
    }
    policy_record(
        Value::string(policy.as_str()),
        source.as_str(),
        drain,
        drain != "drained",
    )
}
