use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::server::handler::{MonitorServer, Options};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const WAIT: Duration = Duration::from_secs(4);

// server.py: def __init__(self, address, store, **options)
pub fn options(home: &Path) -> Options {
    let mut options = Options::new(home);
    options.home = Some(home.to_owned());
    options.jev = Some(Arc::new(|_| Value::Null));
    options.controls_enabled = Arc::new(|| false);
    options
}

pub struct Running(Arc<MonitorServer>, thread::JoinHandle<()>);

impl Running {
    // server.py: def main()
    pub fn start(server: &Arc<MonitorServer>) -> Self {
        let listener = server.clone();
        Self(
            server.clone(),
            thread::spawn(move || listener.serve_forever()),
        )
    }
}

impl Drop for Running {
    // server.py: def shutdown(*_)
    fn drop(&mut self) {
        self.0.shutdown();
        let end = Instant::now() + WAIT;
        while !self.1.is_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(2));
        }
        if !thread::panicking() {
            assert!(self.1.is_finished());
        }
    }
}
