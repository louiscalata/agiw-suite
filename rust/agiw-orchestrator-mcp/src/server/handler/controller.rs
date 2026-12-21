use super::{Handler, ModelControl, SnapshotStore, Value};
use crate::inference_collect::Outcome;
use std::sync::Arc;

pub(crate) struct SampleController {
    pub(crate) model_control: ModelControl,
    pub(in crate::server) store: Arc<SnapshotStore>,
}

impl From<&Handler> for SampleController {
    // server.py: def main()
    fn from(handler: &Handler) -> Self {
        Self {
            model_control: handler.model_control.clone(),
            store: handler.store.clone(),
        }
    }
}

impl Handler {
    // model_control.py: def reconcile(self, operation_id)
    pub fn reconcile_model(&self, operation: &Value) -> Outcome<()> {
        SampleController::from(self).reconcile_model(operation)
    }
}
