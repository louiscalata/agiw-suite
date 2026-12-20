use agiw_orchestrator_mcp::{checkout, tool_programs, tool_services};
use std::process::ExitCode;

// fleet_router_client.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = checkout::checkout_root(std::env::current_exe());
    let columns = std::env::var("COLUMNS").ok();
    tool_services::router(&root, &argv, columns.as_deref(), None)
}
