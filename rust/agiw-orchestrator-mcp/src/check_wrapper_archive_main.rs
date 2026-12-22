use agiw_orchestrator_mcp::{check_wrapper_archive, tool_programs};
use std::process::ExitCode;

// check-wrapper-archive.py: def main()
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return tool_programs::finish_buffered(1, "", "non-UTF-8 argument\n");
    };
    let (code, out, err) = check_wrapper_archive::main(&argv);
    tool_programs::finish_buffered(code, &out, &err)
}
