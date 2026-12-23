use super::{Array, Object, Outcome, ProbeError, Value};

pub(super) const SAMPLE_EDGES: usize = 496;
pub(super) const HTTP_EDGES: usize = 492;
pub(super) const RECONCILE_EDGES: usize = 495;
pub(super) const PRESENCE_EDGES: usize = 495;
pub(super) const AUTO_UNLOAD_EDGES: usize = 493;
pub(super) const MONITOR_BUSY_EDGES: usize = 493;

// server.py: def enforce_snapshot_evidence(data)
pub(super) fn check_copy_depth(root: &Value) -> Outcome<()> {
    check_copy_depth_with_limit(root, SAMPLE_EDGES)
}

// server.py: def _read_locked(self)
pub(super) fn check_copy_depth_with_limit(root: &Value, max_edges: usize) -> Outcome<()> {
    let mut pending = vec![(root, 0)];
    while let Some((value, depth)) = pending.pop() {
        if depth > max_edges {
            return Err(ProbeError {
                code: "RECURSIONERROR",
                message: "maximum recursion depth exceeded".into(),
            });
        }
        match value {
            Array(items) => pending.extend(items.iter().rev().map(|v| (v, depth + 1))),
            Object(fields) => pending.extend(fields.iter().rev().map(|(_, v)| (v, depth + 1))),
            _ => {}
        }
    }
    Ok(())
}
