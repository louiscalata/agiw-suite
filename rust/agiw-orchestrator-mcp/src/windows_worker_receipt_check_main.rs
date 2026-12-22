// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn main() -> std::process::ExitCode {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    let agiw_orchestrator_mcp::argparse::Parsed::Exit {
        code,
        stdout,
        stderr,
    } = agiw_orchestrator_mcp::windows_worker_receipt_check::main(
        &root,
        &argv,
        "windows_worker_receipt_check.py",
        columns.as_deref(),
    )
    else {
        panic!("Parsed::Namespace");
    };
    agiw_orchestrator_mcp::tool_programs::finish_buffered(code, &stdout, &stderr)
}
