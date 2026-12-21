use agiw_orchestrator_mcp::{argparse::Parsed, https_curl::Curl, nisi_release_pin, tool_programs};
use std::process::ExitCode;

// nisi_release_pin.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let columns = std::env::var("COLUMNS").ok();
    let curl = Curl::system();
    match nisi_release_pin::main(&argv, columns.as_deref(), &root, |request| {
        curl.release(request)
    }) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => tool_programs::finish(code, &stdout, &stderr),
        Parsed::Namespace(_) => tool_programs::failure("Unexpected argument namespace"),
    }
}
