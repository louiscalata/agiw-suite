use std::process::ExitCode;

// eci_fast_check.py: def main(argv=None)
fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| {
            agiw_orchestrator_mcp::python_str::fsdecode(&arg)
                .as_str()
                .expect("utf-8 argv")
                .to_string()
        })
        .collect();
    let columns = std::env::var("COLUMNS").ok();
    let (code, stdout, stderr) =
        agiw_orchestrator_mcp::eci_fast_check::main(&argv, columns.as_deref());
    agiw_orchestrator_mcp::tool_programs::finish_buffered(code, &stdout, &stderr)
}
