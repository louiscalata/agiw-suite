use agiw_orchestrator_mcp::{agiw_status, agiw_status_program, python_str};
use std::process::ExitCode;

agiw_posix_sys::record_status_stdio!();

// agiw_status.py: def main(argv=None)
fn main() -> ExitCode {
    let argv = std::env::args_os()
        .skip(1)
        .map(|arg| python_str::fsdecode(&arg))
        .collect::<Vec<_>>();
    agiw_status_program::run(&argv, agiw_status::read_summary)
}
