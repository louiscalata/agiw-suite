use std::sync::Arc;
use std::time::Duration;

use crate::json::Value;
use crate::model_control;
use crate::online_code_repair::{self, OnlineCodeRepair};
use crate::server::handler::Repair;
use crate::server::SnapshotStore;

// online_code_repair.py: def __init__(self, runner, **options)
pub struct LiveRepair {
    inner: OnlineCodeRepair,
    store: Option<Arc<SnapshotStore>>,
}

impl LiveRepair {
    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn new(inner: OnlineCodeRepair) -> Self {
        Self { inner, store: None }
    }

    // server.py: def __init__(self, address, store, **options)
    pub fn with_store(inner: OnlineCodeRepair, store: Arc<SnapshotStore>) -> Self {
        Self {
            inner,
            store: Some(store),
        }
    }
}

// online_code_repair.py: def _request(self, action)
fn snapshot(
    result: crate::inference_collect::Outcome<Option<Value>>,
) -> online_code_repair::Result<Value> {
    result
        .map(|value| value.unwrap_or(Value::Null))
        .map_err(|error| {
            online_code_repair::Error::new(error.code, error.message.as_str().unwrap_or(error.code))
        })
}

// server.py: def do_POST(self)
pub fn control_error(error: crate::online_code_repair::Error) -> model_control::ControlError {
    model_control::ControlError::exception(
        match error.code {
            "RECURSIONERROR" => "RecursionError",
            "VALUEERROR" => "ValueError",
            "UNICODEDECODEERROR" | "UNICODEERROR" => "UnicodeDecodeError",
            "JSONDECODEERROR" => "JSONDecodeError",
            _ => "Exception",
        },
        error.message,
    )
}

impl Repair for LiveRepair {
    // server.py: def do_GET(self)
    fn read(&self) -> model_control::Outcome<Value> {
        match &self.store {
            None => Ok(self.inner.read()),
            Some(store) => self
                .inner
                .read_with(|| snapshot(store.read_http()))
                .map_err(control_error),
        }
    }

    // server.py: def monitor_busy(server)
    fn read_busy(&self) -> model_control::Outcome<Value> {
        match &self.store {
            None => Ok(self.inner.read()),
            Some(store) => self
                .inner
                .read_with(|| snapshot(store.read_busy()))
                .map_err(control_error),
        }
    }

    // server.py: def do_POST(self)
    fn request_fix(&self, scope: &str) -> model_control::Outcome<Value> {
        match &self.store {
            None => self.inner.request_fix(scope),
            Some(store) => self
                .inner
                .request_fix_with(scope, || snapshot(store.read())),
        }
        .map_err(control_error)
    }

    // server.py: def do_POST(self)
    fn request_headless(&self, action: &str) -> model_control::Outcome<Value> {
        match &self.store {
            None => self.inner.request_headless(action),
            Some(store) => self
                .inner
                .request_headless_with(action, || snapshot(store.read())),
        }
        .map_err(control_error)
    }

    // server.py: def shutdown(*_)
    fn cancel(&self) {
        self.inner.cancel();
    }

    // server.py: def main()
    fn join(&self, timeout: Duration) {
        let _ = self.inner.join(timeout.as_secs_f64());
    }
}
