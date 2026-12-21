use agiw_orchestrator_mcp::{https_curl::Curl, tool_programs, tool_services};
use std::process::ExitCode;

// fleet_router_client.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let columns = std::env::var("COLUMNS").ok();
    let opener = Curl::system().jev_opener();
    tool_services::router(&root, &argv, columns.as_deref(), Some(opener))
}
