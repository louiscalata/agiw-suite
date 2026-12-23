use std::path::Path;

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("fixture checkout")
}
