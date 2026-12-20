// bundle_nisi.py: def main() -> int:
fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_str().expect("utf-8 argv").to_string())
        .collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    match agiw_orchestrator_mcp::bundle_nisi::main(&argv, columns.as_deref(), &root) {
        agiw_orchestrator_mcp::argparse::Parsed::Exit {
            code,
            stdout,
            stderr,
        } => {
            {
                let mut out = std::io::stdout().lock();
                emit(&mut out, stdout.as_bytes());
            }
            {
                let mut err = std::io::stderr().lock();
                emit(&mut err, stderr.as_bytes());
            }
            std::process::ExitCode::from(code)
        }
        agiw_orchestrator_mcp::argparse::Parsed::Namespace(_) => {
            panic!("Parsed::Namespace");
        }
    }
}

// bundle_nisi.py: def main() -> int:
fn emit(stream: &mut impl std::io::Write, bytes: &[u8]) {
    if let Err(error) = stream.write_all(bytes) {
        if error.kind() != std::io::ErrorKind::BrokenPipe {
            panic!("{error}");
        }
        return;
    }
    if let Err(error) = stream.flush() {
        if error.kind() != std::io::ErrorKind::BrokenPipe {
            panic!("{error}");
        }
    }
}
