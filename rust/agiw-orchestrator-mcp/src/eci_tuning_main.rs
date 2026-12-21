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
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_str().expect("utf-8 argv").to_string())
        .collect();
    let columns = std::env::var("COLUMNS").ok();
    let root = agiw_orchestrator_mcp::checkout::checkout_root(std::env::current_exe());
    let (code, stdout, stderr) =
        agiw_orchestrator_mcp::eci_tuning::main(&argv, columns.as_deref(), &root);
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

// eci_tuning.py: def main(argv=None)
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
