// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn main() -> std::process::ExitCode {
    let argv: Vec<_> = std::env::args_os().skip(1).collect();
    match agiw_orchestrator_mcp::freeze_build_inputs::main(&argv) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let line = format!("{}: {}\n", exception_class(error.code), error.message);
            agiw_orchestrator_mcp::tool_programs::finish_buffered(1, "", &line)
        }
    }
}

// freeze_build_inputs.py: def freeze_inputs(source_fd, destination, inputs)
fn exception_class(code: &'static str) -> &'static str {
    match code {
        "BLOCKINGIOERROR" => "BlockingIOError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        "CHILDPROCESSERROR" => "ChildProcessError",
        "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
        "CONNECTIONERROR" => "ConnectionError",
        "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
        "CONNECTIONRESETERROR" => "ConnectionResetError",
        "ENVIRONMENTERROR" => "OSError",
        "FILEEXISTSERROR" => "FileExistsError",
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "INDEXERROR" => "IndexError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "IOERROR" => "OSError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "JSONDECODEERROR" => "JSONDecodeError",
        "KEYERROR" => "KeyError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "OSERROR" => "OSError",
        "OVERFLOWERROR" => "OverflowError",
        "PERMISSIONERROR" => "PermissionError",
        "PROCESSLOOKUPERROR" => "ProcessLookupError",
        "RECURSIONERROR" => "RecursionError",
        "RUNTIMEERROR" => "RuntimeError",
        "TIMEOUTERROR" => "TimeoutError",
        "TYPEERROR" => "TypeError",
        "UNICODEDECODEERROR" => "UnicodeDecodeError",
        "UNICODEENCODEERROR" => "UnicodeEncodeError",
        "UNICODEERROR" => "UnicodeError",
        "VALUEERROR" => "ValueError",
        "ZERODIVISIONERROR" => "ZeroDivisionError",
        other => other,
    }
}
