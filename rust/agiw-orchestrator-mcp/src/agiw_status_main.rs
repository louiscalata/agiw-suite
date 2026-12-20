// agiw_status.py: def main(argv=None)
fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| {
            agiw_orchestrator_mcp::python_str::fsdecode(&arg)
                .as_str()
                .expect("utf-8 argv")
                .to_string()
        })
        .collect();
    let (code, stdout, stderr) = agiw_orchestrator_mcp::agiw_status::main(&argv);
    {
        let mut out = std::io::stdout().lock();
        emit(&mut out, stdout.as_str().expect("utf-8 stdout").as_bytes());
    }
    {
        let mut err = std::io::stderr().lock();
        emit(&mut err, stderr.as_bytes());
    }
    std::process::ExitCode::from(code)
}

// agiw_status.py: def main(argv=None)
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
