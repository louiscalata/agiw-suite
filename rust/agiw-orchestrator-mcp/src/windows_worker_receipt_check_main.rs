// agiw/windows_worker_receipt_check.py: def main(argv=None):
fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_str().expect("utf-8 argv").to_string())
        .collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or_else(|error| -error.duration().as_secs_f64());
    let agiw_orchestrator_mcp::argparse::Parsed::Exit {
        code,
        stdout,
        stderr,
    } = agiw_orchestrator_mcp::windows_worker_receipt_check::main(
        &root,
        &argv,
        "windows_worker_receipt_check.py",
        columns.as_deref(),
        now,
    )
    else {
        panic!("Parsed::Namespace");
    };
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

// agiw/windows_worker_receipt_check.py: def main(argv=None):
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
