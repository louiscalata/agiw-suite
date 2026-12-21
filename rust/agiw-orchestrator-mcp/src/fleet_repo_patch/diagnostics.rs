use super::{Diagnostics, V};

impl Diagnostics {
    // agiw/fleet_repo_patch.py: def _last_patch(patcher)
    pub fn last_patch(&self) -> Option<&V> {
        self.last
            .as_ref()
            .filter(|value| matches!(value, V::Object(_)))
    }
}
