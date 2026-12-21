use super::{Array, Object, Outcome, ProbeError, Value};

// server.py: def enforce_snapshot_evidence(data)
pub(super) fn check_copy_depth(root: &Value) -> Outcome<()> {
    const MAX_COPY_EDGES: usize = 496;
    let mut pending = vec![(root, 0)];
    while let Some((value, depth)) = pending.pop() {
        if depth > MAX_COPY_EDGES {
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
