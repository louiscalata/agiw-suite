use agiw_orchestrator_mcp::{build_icons_program, tool_programs};
use std::process::ExitCode;

// brand/build-icons.py: def main()
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return tool_programs::failure("non-UTF-8 argument");
    };
    let root = match tool_programs::checkout_root() {
        Ok(path) => path,
        Err(code) => return code,
    };
    match build_icons_program::main(&root, &argv, &mut build_icons_program::run_command) {
        Ok((code, stdout, stderr)) => tool_programs::finish(code, &stdout, &stderr),
        Err(message) => tool_programs::failure(&message),
    }
}
