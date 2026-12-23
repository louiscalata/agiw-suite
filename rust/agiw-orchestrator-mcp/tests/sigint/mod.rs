mod interpreter {
    include!("../oracle_io/python.rs");
}

use std::path::Path;
use std::process::Command;

// Background jobs can inherit SIG_IGN or a blocked SIGINT. Reset both before
// exec so Python installs its normal handler and the target keeps the same PID.
// Wrap only the argv, then configure the environment, cwd and stdio as usual.
pub fn command(target: Command) -> Command {
    let program = Path::new(target.get_program());
    assert!(program.is_absolute(), "expected absolute path: {program:?}");
    let mut command = Command::new(interpreter::python());
    command
        .args([
            "-I",
            "-B",
            "-c",
            r#"
import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGINT})
os.execv(sys.argv[1], sys.argv[1:])
"#,
        ])
        .arg(program)
        .args(target.get_args());
    command
}
