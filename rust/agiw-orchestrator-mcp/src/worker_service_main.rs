use agiw_orchestrator_mcp::{checkout, tool_programs, tool_services};
use std::process::ExitCode;

// worker_service.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = checkout::checkout_root(std::env::current_exe());
    let columns = std::env::var("COLUMNS").ok();
    tool_services::worker(&root, &argv, columns.as_deref())
}
