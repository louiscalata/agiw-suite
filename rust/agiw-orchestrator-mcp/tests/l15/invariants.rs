use agiw_orchestrator_mcp::json::{self, Value};

// invariant_pipeline.py: def generate()
pub fn compare(actual: impl IntoIterator<Item = Value>, output: &str) {
    let mut lines = output.split_inclusive('\n');
    let mut mismatches = std::collections::BTreeMap::new();
    for (i, row) in actual.into_iter().enumerate() {
        let mut body = json::dumps(&row, json::DUMPS_COMPACT);
        body.push('\n');
        let expected = lines.next().expect("missing Python output");
        if body != expected {
            let diff = body
                .bytes()
                .zip(expected.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(body.len().min(expected.len()));
            let start = diff.saturating_sub(75);
            let actual = &body[start..body.len().min(diff + 100)];
            let wanted = &expected[start..expected.len().min(diff + 100)];
            if mismatches.len() < 10 {
                mismatches
                    .entry((actual.to_owned(), wanted))
                    .or_insert((i, diff));
            }
        }
    }
    assert!(lines.next().is_none(), "extra Python output");
    assert!(
        mismatches.is_empty(),
        "Rust and Python differences by case and byte {mismatches:#?}"
    );
}
