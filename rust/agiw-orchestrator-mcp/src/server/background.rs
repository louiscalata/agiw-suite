use super::{depth, handler::Handler, store::control_error, SnapshotStore};
use crate::auto_unload::{CallbackError, Reply};
use crate::eci_fast_check::values::s;
use crate::inference_collect::{Outcome, ProbeError};
use crate::json::Value;
use crate::model_control::{self, ActionGuard};
use crate::py_int::PyInt;

impl SnapshotStore {
    // peer_feed.py: def offer(self, read_snapshot)
    pub(crate) fn read_presence(&self) -> Outcome<Option<Value>> {
        self.read_with_limit(depth::PRESENCE_EDGES)
    }

    // server.py: def monitor_busy(server)
    pub(crate) fn read_busy(&self) -> Outcome<Option<Value>> {
        self.read_with_limit(depth::MONITOR_BUSY_EDGES)
    }

    // server.py: def do_GET(self)
    pub(crate) fn read_http(&self) -> Outcome<Option<Value>> {
        self.read_with_limit(depth::HTTP_EDGES)
    }

    // model_control.py: def _work(self, action, model_id, model_key, started, ...)
    pub fn read_model(&self) -> model_control::Outcome<Value> {
        Ok(self.read().map_err(control_error)?.unwrap_or(Value::Null))
    }
}

impl super::handler::SampleController {
    // model_control.py: def reconcile(self, operation_id)
    pub fn reconcile_model(&self, operation: &Value) -> Outcome<()> {
        self.model_control
            .reconcile_with_store(operation, || {
                Ok(self
                    .store
                    .read_with_limit(depth::RECONCILE_EDGES)
                    .map_err(control_error)?
                    .unwrap_or(Value::Null))
            })
            .map(drop)
            .map_err(|error| ProbeError {
                code: if error.class == "ControlError" {
                    "CONTROLERROR"
                } else {
                    error.class
                },
                message: error.message,
            })
    }
}

impl Handler {
    // server.py: def main()
    pub fn request_auto_unload(&self, instance: &str, guard: ActionGuard) -> Reply {
        self.model_control
            .request_with_store(
                &s("unload"),
                &s(instance),
                model_control::RequestSource::AutoUnload(guard),
                None,
                None,
                || {
                    Ok(self
                        .store
                        .read_with_limit(depth::AUTO_UNLOAD_EDGES)
                        .map_err(control_error)?
                        .unwrap_or(Value::Null))
                },
            )
            .map_err(|e| match e.status {
                Some(status) => CallbackError::Refused {
                    status: PyInt::from_i128(status.into()),
                    message: e.message,
                },
                None => CallbackError::Exception(e.class.into()),
            })
    }
}
