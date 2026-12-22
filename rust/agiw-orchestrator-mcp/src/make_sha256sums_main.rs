use agiw_orchestrator_mcp::{make_sha256sums, tool_programs};
use std::process::ExitCode;

// make_sha256sums.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return tool_programs::finish_buffered(1, "", "non-UTF-8 argument\n");
    };
    let columns = std::env::var("COLUMNS").ok();
    let (code, out, err) = make_sha256sums::main(&argv, columns.as_deref());
    tool_programs::finish_buffered(code, &out, &err)
}
