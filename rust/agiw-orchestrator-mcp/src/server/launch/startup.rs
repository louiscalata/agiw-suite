use crate::argparse::Parsed;
use std::io::{self, Write};

// server.py: def main()
pub fn announce_port(mut stdout: impl Write, port: u16) -> io::Result<Option<Parsed>> {
    let result = writeln!(
        stdout,
        "{{\"port\": {port}, \"pid\": {}}}",
        std::process::id()
    )
    .and_then(|()| stdout.flush());
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
            let message = crate::agiw_monitor::startup_error(&error);
            Ok(Some(Parsed::Exit {
                code: 120,
                stdout: String::new(),
                stderr: format!(
                    "{message}\nException ignored on flushing sys.stdout:\n{message}\n"
                ),
            }))
        }
        other => other.map(|()| None),
    }
}
