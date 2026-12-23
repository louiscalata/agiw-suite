// bundle_nisi.py: def main() -> int:
fn main() -> std::process::ExitCode {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    match agiw_orchestrator_mcp::bundle_nisi::main(&argv, columns.as_deref(), &root) {
        agiw_orchestrator_mcp::argparse::Parsed::Exit {
            code,
            stdout,
            stderr,
        } => agiw_orchestrator_mcp::tool_programs::finish_buffered(code, &stdout, &stderr),
        agiw_orchestrator_mcp::argparse::Parsed::Namespace(_) => std::process::ExitCode::FAILURE,
    }
}
