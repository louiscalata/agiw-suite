use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::json::Value;
use crate::machine_state::CLOCK_SKEW_SECONDS;
use crate::telemetry_live::{router_record, RouterRecordCache};

const ROUTER_READ_RETRIES: usize = 3;
const ROUTER_READ_RETRY_S: f64 = 0.02;

// telemetry.py: class LastRouterObservation
pub struct LastRouterObservation {
    state: Mutex<(Option<f64>, Option<Value>)>,
}

impl LastRouterObservation {
    // telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
    pub fn new() -> Self {
        Self {
            state: Mutex::new((None, None)),
        }
    }

    // telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
    pub fn store(&self, sampled: f64, value: Value) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = (Some(sampled), Some(value));
    }
}

impl Default for LastRouterObservation {
    // telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
    fn default() -> Self {
        Self::new()
    }
}

// telemetry.py: def _router_listed_record(path: Path, archive: Path, *, read: bool) -> tuple[str, dict[str, Any] | None, os.stat_result | None]
pub fn router_listed_record(
    path: &Path,
    archive: &Path,
    read: bool,
    limit: usize,
    uid: u32,
    cache: &mut RouterRecordCache,
    sleeper: &mut dyn FnMut(f64),
) -> (String, Option<Value>, Option<std::fs::Metadata>) {
    for attempt in 0..ROUTER_READ_RETRIES {
        let info = match std::fs::symlink_metadata(path) {
            Ok(info) => Some(info),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => return ("unreadable".to_string(), None, None),
        };
        if let Some(info) = info {
            if !read {
                return ("unread".to_string(), None, Some(info));
            }
            let (status, record) = router_record(path, &info, limit, uid, cache);
            if status != "absent" {
                return (status, record, Some(info));
            }
        }
        if std::fs::symlink_metadata(archive).is_ok() {
            return ("finished".to_string(), None, None);
        }
        if attempt + 1 < ROUTER_READ_RETRIES {
            sleeper(ROUTER_READ_RETRY_S);
        }
    }
    ("unreadable".to_string(), None, None)
}

// telemetry.py: def last_router_observation(max_age: float = 5.0) -> dict[str, Any] | None
pub fn last_router_observation(
    last: &LastRouterObservation,
    wall: f64,
    max_age: f64,
) -> Option<Value> {
    let guard = last.state.lock().unwrap_or_else(PoisonError::into_inner);
    let sampled = guard.0;
    let value = guard.1.clone();
    drop(guard);
    let (Some(sampled), Some(value)) = (sampled, value) else {
        return None;
    };
    let age = wall - sampled;
    if !(-CLOCK_SKEW_SECONDS <= age && age <= max_age) {
        return None;
    }
    Some(value)
}
