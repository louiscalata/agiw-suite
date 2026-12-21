#![deny(warnings)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::model_control::ControlError;
use agiw_orchestrator_mcp::online_code_repair::{self as repair, Error, OnlineCodeRepair};
use agiw_orchestrator_mcp::server::handler::Repair;
use agiw_orchestrator_mcp::server_repair_live::{control_error, LiveRepair};

struct Temp(PathBuf);

impl Temp {
    // server.py: def do_POST(self)
    fn new() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "server-repair-live-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("temp directory");
        Self(root)
    }
}

impl Drop for Temp {
    // server.py: def do_POST(self)
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove fixtures");
    }
}

// server.py: def do_POST(self)
fn runner() -> Arc<repair::Runner> {
    Arc::new(|_: &[&str], _: Option<&[u8]>, _: f64| panic!("unexpected owner invocation"))
}

// server.py: def do_POST(self)
fn inner_at(root: &Path) -> OnlineCodeRepair {
    OnlineCodeRepair::new(repair::Options::scripted(root, runner()))
}

// server.py: def do_POST(self)
fn live_at(root: &Path) -> LiveRepair {
    LiveRepair::new(inner_at(root))
}

// server.py: def do_POST(self)
fn time_dependent(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("time") || lower.contains("stamp") || lower == "now" || lower.ends_with("at")
}

// server.py: def do_POST(self)
fn key_str(key: &agiw_orchestrator_mcp::json::PyStr) -> &str {
    key.as_str().expect("object key")
}

// server.py: def do_POST(self)
fn assert_stable_read(left: &Value, right: &Value) {
    assert!(left.get("status").is_some());
    assert_eq!(left.get("status"), right.get("status"));
    let Value::Object(left_items) = left else {
        panic!("expected object");
    };
    let Value::Object(right_items) = right else {
        panic!("expected object");
    };
    for (key, item) in left_items {
        let name = key_str(key);
        if time_dependent(name) {
            continue;
        }
        assert_eq!(right.get(name), Some(item));
    }
    for (key, _) in right_items {
        let name = key_str(key);
        if time_dependent(name) {
            continue;
        }
        assert!(left.get(name).is_some());
    }
}

// server.py: def do_POST(self)
fn assert_value_error(err: &ControlError, message: &str) {
    assert_eq!(err.class, "ValueError");
    assert!(err.status.is_none());
    assert_eq!(err, &ControlError::exception("ValueError", message));
}

// server.py: def do_POST(self)
#[test]
fn read_matches_inner_on_stable_fields() {
    let temp = Temp::new();
    let live = live_at(&temp.0);
    let other = inner_at(&temp.0);
    assert_stable_read(&live.read().unwrap(), &other.read());
}

// server.py: def do_POST(self)
#[test]
fn invalid_fix_and_headless_map_value_error() {
    let temp = Temp::new();
    let live = live_at(&temp.0);
    let fix_inner = inner_at(&temp.0);
    let headless_inner = inner_at(&temp.0);
    let fix_message = fix_inner
        .request_fix("bogus")
        .expect_err("invalid scope")
        .message;
    let headless_message = headless_inner
        .request_headless("bogus")
        .expect_err("invalid headless")
        .message;
    match live.request_fix("bogus") {
        Ok(_) => panic!("expected fix error"),
        Err(err) => assert_value_error(&err, &fix_message),
    }
    match live.request_headless("bogus") {
        Ok(_) => panic!("expected headless error"),
        Err(err) => assert_value_error(&err, &headless_message),
    }
}

// server.py: def do_POST(self)
#[test]
fn valid_fix_scopes_match_inner_without_runner() {
    let temp = Temp::new();
    let live = live_at(&temp.0);
    let other = inner_at(&temp.0);
    for scope in ["nisi", "route", "both", "all"] {
        match (live.request_fix(scope), other.request_fix(scope)) {
            (Ok(left), Ok(right)) => assert_eq!(left, right),
            _ => panic!("expected both ok"),
        }
    }
}

// server.py: def do_POST(self)
#[test]
fn control_error_maps_codes_and_preserves_message() {
    let table = [
        ("VALUEERROR", "ValueError"),
        ("UNICODEDECODEERROR", "UnicodeDecodeError"),
        ("UNICODEERROR", "UnicodeDecodeError"),
        ("JSONDECODEERROR", "JSONDecodeError"),
        ("OSERROR", "Exception"),
        ("TIMEOUTERROR", "Exception"),
        ("RUNTIMEERROR", "Exception"),
    ];
    for (code, class) in table {
        let message = format!("preserved-{code}");
        let mapped = control_error(Error::new(code, message.clone()));
        assert_eq!(mapped.class, class);
        assert!(mapped.status.is_none());
        assert_eq!(mapped, ControlError::exception(class, message));
    }
}

// server.py: def do_POST(self)
#[test]
fn cancel_then_join_still_reads() {
    let temp = Temp::new();
    let live = live_at(&temp.0);
    live.cancel();
    live.join(Duration::from_millis(50));
    assert!(live.read().unwrap().get("status").is_some());
}

// server.py: def do_POST(self)
#[test]
fn join_returns_within_timeout_when_nothing_runs() {
    let temp = Temp::new();
    let live = live_at(&temp.0);
    let timeout = Duration::from_millis(200);
    let started = Instant::now();
    live.join(timeout);
    let elapsed = started.elapsed();
    assert!(
        elapsed < timeout,
        "idle join waited {elapsed:?}, timeout was {timeout:?}"
    );
}
