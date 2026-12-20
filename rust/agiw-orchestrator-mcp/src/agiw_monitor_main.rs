use agiw_orchestrator_mcp::agiw_monitor;
use std::process::ExitCode;

// server.py: def main()
fn main() -> ExitCode {
    agiw_monitor::main(std::env::current_exe).map_or(ExitCode::FAILURE, ExitCode::from)
}
