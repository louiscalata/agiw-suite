use agiw_orchestrator_mcp::{pc_tunnel, tool_programs};
use agiw_posix_sys::gap_signals::{record_stop_signals, stop_requested};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

// pc_tunnel.py: def main(argv=None)
fn main() -> ExitCode {
    record_stop_signals();
    let stop = Arc::new(pc_tunnel::Stop::default());
    let event = Arc::clone(&stop);
    let watcher = std::thread::Builder::new().spawn(move || {
        while !stop_requested() {
            if event.wait(Duration::from_millis(50)) {
                return;
            }
        }
        event.stop();
    });
    if let Err(e) = watcher {
        return tool_programs::io_failure(e, None);
    }
    let result = pc_tunnel::main(&stop);
    stop.stop();
    match result {
        Ok((code, output)) => {
            let line = output.map_or_else(String::new, |text| text + "\n");
            tool_programs::finish_buffered(u8::try_from(code).unwrap_or(1), &line, "")
        }
        Err((class, message)) => {
            tool_programs::finish_buffered(1, "", &format!("{class}: {message}\n"))
        }
    }
}
