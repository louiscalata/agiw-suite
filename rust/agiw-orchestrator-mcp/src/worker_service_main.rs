use agiw_orchestrator_mcp::{tool_programs, tool_services};
use std::process::ExitCode;

// worker_service.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let columns = std::env::var("COLUMNS").ok();
    tool_services::worker(&root, &argv, columns.as_deref())
}
