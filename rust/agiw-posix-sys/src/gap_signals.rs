use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

// pc_tunnel.py: def _stop(_signum, _frame)
extern "C" fn stop_handler(_signum: i32) {
    STOP_REQUESTED.store(true, Ordering::Relaxed);
}

// pc_tunnel.py: def _stop(_signum, _frame)
pub fn stop_requested() -> bool {
    STOP_REQUESTED.load(Ordering::Relaxed)
}

// pc_tunnel.py: def main(argv=None)
fn stop_action(sig: i32, action: Option<&crate::SigAction>) -> crate::SigAction {
    let mut old = crate::SigAction::default();
    let action = action.map_or(std::ptr::null(), std::ptr::from_ref);
    let status = unsafe { crate::ffi::sigaction(sig, action, &mut old) };
    assert_eq!(status, 0, "sigaction: {}", std::io::Error::last_os_error());
    old
}

// pc_tunnel.py: def main(argv=None)
fn install(sig: i32) {
    stop_action(
        sig,
        Some(&crate::SigAction {
            handler: stop_handler as *const () as usize,
            ..crate::SigAction::default()
        }),
    );
}

// pc_tunnel.py: def main(argv=None)
pub fn record_stop_signals() {
    install(crate::SIGTERM);
    install(crate::SIGINT);
}

#[cfg(test)]
mod tests {
    #[test]
    // pc_tunnel.py: def main(argv=None)
    fn installed_term_handler_omits_sa_restart() {
        #[cfg(target_os = "macos")]
        const SA_RESTART: i32 = 2;
        #[cfg(target_os = "linux")]
        const SA_RESTART: i32 = 0x1000_0000;
        let previous = super::stop_action(crate::SIGTERM, None);
        super::install(crate::SIGTERM);
        let recorded = super::stop_action(crate::SIGTERM, None);
        super::stop_action(crate::SIGTERM, Some(&previous));
        assert_eq!(recorded.handler, super::stop_handler as *const () as usize);
        assert_eq!(recorded.flags & SA_RESTART, 0);
    }
}
