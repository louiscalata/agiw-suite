use crate::json::Value;
use crate::pair_status;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const PAIR_TTL: f64 = 5.0;

pub struct PairCache {
    pub state: Mutex<(f64, Option<Arc<pair_status::Readings>>)>,
    // (issued, stored) refresh numbers; only locked while `state` is held.
    tickets: Mutex<(u64, u64)>,
}

impl PairCache {
    // telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
    pub fn new() -> Self {
        Self {
            state: Mutex::new((f64::NEG_INFINITY, None)),
            tickets: Mutex::new((0, 0)),
        }
    }
}

impl Default for PairCache {
    // telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
    fn default() -> Self {
        Self::new()
    }
}

type ReadFiles = dyn Fn() -> std::result::Result<pair_status::Readings, pair_status::Error>;

type ReadStatus =
    dyn Fn(Option<f64>, &pair_status::Readings) -> std::result::Result<Value, pair_status::Error>;

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
fn reader_failed() -> Value {
    Value::object(vec![
        ("schema", Value::string(pair_status::SCHEMA)),
        ("state", Value::string("unknown")),
        ("reason", Value::string("reader-failed")),
        (
            "detail",
            Value::string("NVIDIA PAIR status reader failed; state unknown"),
        ),
        ("installed", Value::Null),
        (
            "evidence",
            Value::object(vec![
                ("logAgeSeconds", Value::Null),
                ("historyAgeSeconds", Value::Null),
            ]),
        ),
    ])
}

// telemetry.py: def _pair_snapshot(now: float | None = None, *, refresh: bool = True)
pub fn pair_snapshot(
    cache: &PairCache,
    clock: f64,
    now: Option<f64>,
    refresh: bool,
    read_files: &ReadFiles,
    read_status: &ReadStatus,
) -> Option<Value> {
    // Refreshes are numbered in start order; a slow older one must not replace a newer result.
    let (mut readings, ticket) = {
        let guard = cache.state.lock().unwrap_or_else(|err| err.into_inner());
        let ticket = (refresh && clock >= guard.0).then(|| {
            let mut tickets = cache.tickets.lock().unwrap_or_else(|err| err.into_inner());
            tickets.0 += 1;
            tickets.0
        });
        (guard.1.clone(), ticket)
    };
    if let Some(ticket) = ticket {
        let fresh = match read_files() {
            Ok(loaded) => loaded,
            Err(_) => pair_status::Readings {
                status: "reader-failed",
                files: BTreeMap::new(),
            },
        };
        let fresh = Arc::new(fresh);
        {
            let mut guard = cache.state.lock().unwrap_or_else(|err| err.into_inner());
            let mut tickets = cache.tickets.lock().unwrap_or_else(|err| err.into_inner());
            if ticket > tickets.1 {
                tickets.1 = ticket;
                guard.0 = clock + PAIR_TTL;
                guard.1 = Some(fresh);
            }
            readings = guard.1.clone();
        }
    }
    let readings = readings.as_deref()?;
    match read_status(now, readings) {
        Ok(value) => Some(value),
        Err(_) => Some(reader_failed()),
    }
}
