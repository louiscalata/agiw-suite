use agiw_orchestrator_mcp::{checkout, suite_monitor, tool_programs};
use std::process::ExitCode;

// suite_monitor.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = checkout::checkout_root(std::env::current_exe());
    match suite_monitor::main(&root, &argv) {
        Ok(code) => ExitCode::from(code),
        Err(e) if e.class == "SystemExit" => ExitCode::from(e.message.parse::<u8>().unwrap_or(1)),
        Err(e) => tool_programs::finish_buffered(1, "", &format!("{}: {}\n", e.class, e.message)),
    }
}
