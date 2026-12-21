use agiw_orchestrator_mcp::fleet_worker_live::{load_token, repo_patch, LiveServices};
use agiw_orchestrator_mcp::tool_programs;
use agiw_orchestrator_mcp::windows_worker::{self, Context, Server};
use std::io;
use std::process::ExitCode;
use std::sync::Arc;

// windows_worker.py: def main(argv=None)
fn main() -> ExitCode {
    let Ok(argv) = tool_programs::argv() else {
        return ExitCode::from(2);
    };
    let root = match tool_programs::checkout_root() {
        Ok(root) => root,
        Err(exit) => return exit,
    };
    let columns = std::env::var("COLUMNS").ok();
    let services = Arc::new(LiveServices::new(&root, repo_patch(&root)));
    let context = Context {
        root: &root,
        prog: "windows_worker.py",
        columns: columns.as_deref(),
        env: services.env(),
        services: services.clone(),
        stdout: &mut io::stdout().lock(),
        stderr: &mut io::stderr().lock(),
    };
    agiw_posix_sys::exit_zero_on_sigint();
    windows_worker::main(&argv, context, load_token, Server::listen).into()
}
