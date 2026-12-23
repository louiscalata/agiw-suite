// eci_tuning.py: def main(argv=None)
fn main() -> std::io::Result<std::process::ExitCode> {
    let mut status = std::process::ExitCode::FAILURE;
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(agiw_orchestrator_mcp::http::THREAD_STACK)
            .spawn_scoped(scope, || status = run())
            .map(drop)
    })?;
    Ok(status)
}

// eci_tuning.py: def main(argv=None)
fn run() -> std::process::ExitCode {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    let (code, stdout, stderr) =
        agiw_orchestrator_mcp::eci_tuning::main(&argv, columns.as_deref(), &root);
    agiw_orchestrator_mcp::tool_programs::finish_buffered(code, &stdout, &stderr)
}
