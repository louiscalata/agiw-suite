use agiw_orchestrator_mcp::{free_pool_lane_live, http, python_str::fsdecode, tool_programs};
use std::process::ExitCode;
use std::time::Duration;

// free_pool_lane.py: def main(argv=None)
fn main() -> ExitCode {
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::Builder::new()
        .stack_size(http::THREAD_STACK)
        .spawn(move || {
            let argv: Vec<_> = std::env::args_os().skip(1).map(|s| fsdecode(&s)).collect();
            let columns = std::env::var("COLUMNS").ok();
            let _ = send.send(free_pool_lane_live::main(&argv, columns.as_deref()));
        });
    let (code, output) = match worker {
        Ok(_) => receive
            .recv_timeout(Duration::from_secs(330))
            .unwrap_or_else(|_| (2, "CLIENT_TIMEOUT\n".into())),
        Err(_) => (2, "CALLER_UNAVAILABLE\n".into()),
    };
    if code == 1 {
        return tool_programs::finish_buffered(code, "", &output);
    }
    tool_programs::finish_pool_output(code, &output, None)
}
