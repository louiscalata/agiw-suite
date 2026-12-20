use std::io::Write;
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
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let _ = out.write_all(stdout.as_bytes());
    let _ = out.flush();
    let _ = err.write_all(stderr.as_bytes());
    let _ = err.flush();
    ExitCode::from(code)
}
