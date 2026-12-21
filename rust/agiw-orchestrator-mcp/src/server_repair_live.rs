use std::time::Duration;

use crate::json::Value;
use crate::model_control;
use crate::online_code_repair::OnlineCodeRepair;
use crate::server::handler::Repair;

// online_code_repair.py: def __init__(self, runner, **options)
pub struct LiveRepair {
    inner: OnlineCodeRepair,
}

impl LiveRepair {
    // online_code_repair.py: def __init__(self, runner, **options)
    pub fn new(inner: OnlineCodeRepair) -> Self {
        Self { inner }
    }
}

// server.py: def do_POST(self)
pub fn control_error(error: crate::online_code_repair::Error) -> model_control::ControlError {
    model_control::ControlError::exception(
        match error.code {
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
    fn read(&self) -> Value {
        self.inner.read()
    }

    // server.py: def do_POST(self)
    fn request_fix(&self, scope: &str) -> model_control::Outcome<Value> {
        self.inner.request_fix(scope).map_err(control_error)
    }

    // server.py: def do_POST(self)
    fn request_headless(&self, action: &str) -> model_control::Outcome<Value> {
        self.inner.request_headless(action).map_err(control_error)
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
