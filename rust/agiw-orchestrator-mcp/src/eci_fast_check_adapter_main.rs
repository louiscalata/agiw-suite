use agiw_orchestrator_mcp::{eci_fast_check_adapter, tool_programs};
use std::process::ExitCode;

// eci_fast_check_adapter.py: def main(argv=None)
fn main() -> ExitCode {
    agiw_posix_sys::record_sigint();
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let columns = std::env::var("COLUMNS").ok();
    let (code, stdout, stderr) = eci_fast_check_adapter::main(&argv, columns.as_deref());
    tool_programs::finish_buffered(code, &stdout, &stderr)
}
