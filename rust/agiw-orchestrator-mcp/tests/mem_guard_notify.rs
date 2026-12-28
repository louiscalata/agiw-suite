use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use agiw_orchestrator_mcp::mem_guard_notify::{BackgroundNotifier, Debug, Notifier};

// mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
fn poll_until_accepted(bg: &BackgroundNotifier, title: &str, body: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if bg.call(title, body) {
            return;
        }
        thread::yield_now();
    }
    panic!("call did not return true within 5s");
}

// mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
#[test]
fn two_in_flight_third_not_run_then_slot_released() {
    let (start_tx, start_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let calls = Arc::new(Mutex::new(0usize));

    let calls_worker = Arc::clone(&calls);
    let notifier: Notifier = Arc::new(move |_title: &str, _body: &str| {
        let seen = {
            let mut guard = calls_worker.lock().expect("calls");
            *guard += 1;
            *guard
        };
        if seen <= 2 {
            let _ = start_tx.send(());
            let _ = release_rx.lock().expect("release").recv();
            let _ = done_tx.send(());
        }
        Ok(())
    });
    let debug: Debug = Arc::new(|_key: &str, _text: &str| {});
    let bg = BackgroundNotifier::new(notifier, debug);

    assert!(bg.call("one", "alpha"));
    assert!(bg.call("two", "beta"));
    start_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first worker");
    start_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second worker");

    let before = *calls.lock().expect("calls");
    assert!(!bg.call("three", "gamma"));
    assert_eq!(*calls.lock().expect("calls"), before);
    assert_eq!(before, 2);

    release_tx.send(()).expect("release");
    release_tx.send(()).expect("release");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first done");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second done");

    poll_until_accepted(&bg, "four", "delta");
    poll_until_accepted(&bg, "five", "epsilon");
}

// mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
#[test]
fn notifier_receives_title_and_body() {
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let notifier: Notifier = Arc::new(move |title: &str, body: &str| {
        tx.send((title.to_owned(), body.to_owned())).expect("send");
        Ok(())
    });
    let debug: Debug = Arc::new(|_key: &str, _text: &str| {});
    let bg = BackgroundNotifier::new(notifier, debug);
    assert!(bg.call("Mem Guard", "rss high"));
    let (title, body) = rx.recv_timeout(Duration::from_secs(5)).expect("payload");
    assert_eq!(title, "Mem Guard");
    assert_eq!(body, "rss high");
}

// mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
#[test]
fn notifier_error_reports_debug_and_releases_slot() {
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let notifier: Notifier = Arc::new(|_title: &str, _body: &str| Err(String::from("boom")));
    let debug: Debug = Arc::new(move |key: &str, text: &str| {
        let _ = tx.send((key.to_owned(), text.to_owned()));
    });
    let bg = BackgroundNotifier::new(notifier, debug);
    assert!(bg.call("t", "b"));
    let (key, text) = rx.recv_timeout(Duration::from_secs(5)).expect("debug");
    assert_eq!(key, "notify-worker");
    assert_eq!(text, "boom");
    poll_until_accepted(&bg, "later", "body");
    poll_until_accepted(&bg, "again", "body");
}

// mem_guard_events.py: def __call__(self, title: str, body: str) -> bool:
#[test]
fn ok_notifier_does_not_call_debug() {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (debug_tx, debug_rx) = mpsc::channel::<(String, String)>();
    let notifier: Notifier = Arc::new(move |_title: &str, _body: &str| {
        let _ = done_tx.send(());
        Ok(())
    });
    let debug: Debug = Arc::new(move |key: &str, text: &str| {
        let _ = debug_tx.send((key.to_owned(), text.to_owned()));
    });
    let bg = BackgroundNotifier::new(notifier, debug);
    assert!(bg.call("quiet", "ok"));
    done_rx.recv_timeout(Duration::from_secs(5)).expect("done");
    assert!(debug_rx.try_recv().is_err());
}

#[test]
fn panicking_notifier_and_debug_release_slots() {
    let (tx, rx) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let bg = BackgroundNotifier::new(
        Arc::new(move |title, _| match title {
            "notify" => panic!("notifier"),
            "debug" => Err("failed".into()),
            _ => {
                tx.send(()).unwrap();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                Ok(())
            }
        }),
        Arc::new(|_, _| panic!("debug")),
    );
    assert!(bg.call("notify", ""));
    assert!(bg.call("debug", ""));
    for _ in 0..2 {
        poll_until_accepted(&bg, "retry", "");
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    release.send(()).unwrap();
    release.send(()).unwrap();
}
