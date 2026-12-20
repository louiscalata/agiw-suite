use agiw_orchestrator_mcp::{python_str::fsdecode, tool_programs, vendor_sync_program};
use std::process::ExitCode;

// vendor-sync.py: def main()
fn main() -> ExitCode {
    let args = std::env::args_os()
        .skip(1)
        .map(|s| fsdecode(&s))
        .collect::<Vec<_>>();
    let (code, out, err) = vendor_sync_program::main(
        &args,
        std::env::var("COLUMNS").ok().as_deref(),
        &vendor_sync_program::unavailable,
        &agiw_posix_sys::at::rename_no_replace,
    );
    tool_programs::finish(code, &out, &err)
}
