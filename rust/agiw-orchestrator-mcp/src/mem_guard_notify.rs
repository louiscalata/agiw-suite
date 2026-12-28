use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

// mem_guard_events.py: class BackgroundNotifier
pub type Notifier = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

// mem_guard_events.py: class BackgroundNotifier
pub type Debug = Arc<dyn Fn(&str, &str) + Send + Sync>;

// mem_guard_events.py: class BackgroundNotifier
pub struct BackgroundNotifier {
    notifier: Notifier,
    debug: Debug,
    slots: Arc<Mutex<usize>>,
}

impl BackgroundNotifier {
    // mem_guard_events.py: def __init__(self, notifier: Callable[[str, str], Any]):
    pub fn new(notifier: Notifier, debug: Debug) -> Self {
        Self {
            notifier,
            debug,
            slots: Arc::new(Mutex::new(2)),
        }
    }

    // mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
    pub fn call(&self, title: &str, body: &str) -> bool {
        {
            let mut free = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if *free == 0 {
                return false;
            }
            *free -= 1;
        }

        let notifier = Arc::clone(&self.notifier);
        let debug = Arc::clone(&self.debug);
        let slots = Arc::clone(&self.slots);
        let title = title.to_owned();
        let body = body.to_owned();

        match thread::Builder::new()
            .name("mem-guard-notify".into())
            .spawn(move || {
                let _ = crate::catch_panic(|| {
                    if let Err(text) = notifier.as_ref()(&title, &body) {
                        debug.as_ref()("notify-worker", &text);
                    }
                });
                let mut free = slots.lock().unwrap_or_else(PoisonError::into_inner);
                *free += 1;
            }) {
            Ok(_handle) => true,
            Err(error) => {
                let text = error.to_string();
                self.debug.as_ref()("notify-thread", &text);
                let mut free = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
                *free += 1;
                false
            }
        }
    }
}
