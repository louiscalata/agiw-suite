use agiw_orchestrator_mcp::agiw_monitor;
use std::process::ExitCode;

// server.py: def main()
fn main() -> ExitCode {
    let result = agiw_monitor::main(std::env::current_exe);
    ExitCode::from(agiw_monitor::finish(result, std::io::stderr().lock()))
}
