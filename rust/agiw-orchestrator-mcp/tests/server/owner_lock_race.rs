use super::owner_cases::{request, run};
use super::{
    decode, oracle_child::Process, oracle_io, runner, suite_oracle::corpus, Temp, XorShift64Star,
};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::process::ChildGuard;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Launch {
    Observer,
    Reset,
    NewSession,
}

// CPython 3.13, Lib/subprocess.py: def _wait(self, timeout)
fn finish(child: &mut Child, deadline: Instant) {
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            return;
        }
        assert!(Instant::now() < deadline, "oracle timed out");
        std::thread::park_timeout(Duration::from_micros(250));
    }
}

// CPython 3.13, Lib/subprocess.py: def __init__(self, args, ...)
fn reset_command(home: &Path, script: &str) -> Command {
    let mut command = Command::new(oracle_io::python());
    command
        .args([
            "-I",
            "-B",
            "-c",
            script,
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ])
        .arg(home)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .current_dir(home);
    command
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn reference(home: &Path, case: &Value, deadline: Instant) -> Value {
    let mut process = Process::spawn(&mut reset_command(
        home,
        include_str!("../server_control.pyfragment"),
    ));
    let child = &mut process.child.0;
    let mut input = child.stdin.take().unwrap();
    agiw_posix_sys::set_nonblocking(&input).unwrap();
    writeln!(input, "{}", json::dumps(case, json::DUMPS_COMPACT)).unwrap();
    drop(input);
    finish(child, deadline);
    let output = child.stdout.take().unwrap();
    agiw_posix_sys::set_nonblocking(&output).unwrap();
    decode(&io::read_to_string(output).unwrap())
}

// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn trial(
    mode: Launch,
    rng: &mut XorShift64Star,
    home: &Path,
    case: &Value,
    deadline: Instant,
) -> (Value, bool, bool) {
    let mut command = match mode {
        Launch::Reset => reset_command(home, ""),
        _ => runner::command("", home),
    };
    if mode == Launch::NewSession {
        agiw_posix_sys::start_new_session(&mut command).unwrap();
    }
    let mut pipes = (0..32)
        .map(|_| {
            let (reader, writer) = io::pipe().unwrap();
            agiw_posix_sys::set_nonblocking(&reader).unwrap();
            (reader, Some(writer))
        })
        .collect::<Vec<_>>();
    let spacing =
        Duration::from_micros(1 + rng.below(if mode == Launch::Reset { 64 } else { 16 }) as u64);
    let (started, ready) = mpsc::channel();
    let returned = AtomicBool::new(false);
    let mut inherited = false;
    std::thread::scope(|scope| {
        let trace = run(home, case, || {
            scope.spawn(|| {
                started.send(Instant::now()).unwrap();
                if mode == Launch::Reset {
                    let mut process = Process::spawn(&mut command);
                    returned.store(true, Ordering::Release);
                    finish(&mut process.child.0, deadline);
                } else {
                    let mut child = ChildGuard(command.spawn().unwrap());
                    returned.store(true, Ordering::Release);
                    finish(&mut child.0, deadline);
                }
            });
            let mut probe_at = ready
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            for (reader, writer) in &mut pipes {
                probe_at += spacing;
                while Instant::now() < probe_at.min(deadline) && !returned.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                drop(writer.take());
                match reader.read(&mut [0]) {
                    Ok(0) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        inherited = true;
                        break;
                    }
                    other => panic!("unexpected pipe result {other:?}"),
                }
                if returned.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        (trace, !returned.load(Ordering::Acquire), inherited)
    })
}

#[test]
#[ignore = "diagnose concurrent oracle launches in the original shared binary"]
// server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
fn concurrent_oracle_exit() {
    let (mut rng, count) = corpus(1024);
    let home = Temp::new();
    let case = request(&mut rng, 28, &home.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    let expected = reference(&home.0, &case, deadline);
    assert_eq!(run(&home.0, &case, || {}), expected);
    let mut delayed = expected.clone();
    let Value::Array(parts) = &mut delayed else {
        panic!("guard result")
    };
    let Value::Array(events) = &mut parts[2] else {
        panic!("guard events")
    };
    let exit = events.last_mut().unwrap();
    assert_eq!(*exit, decode(r#"["exit",false,false]"#));
    *exit = decode(r#"["exit",false,true]"#);
    std::fs::File::create(home.0.join("input")).unwrap();
    let mut control = false;
    let mut overlaps = [0usize; 2];
    'rounds: for attempt in 0..count.max(1) {
        for mode in [Launch::Observer, Launch::Reset, Launch::NewSession] {
            if Instant::now() + Duration::from_millis(500) >= deadline {
                break 'rounds;
            }
            if mode == Launch::NewSession && control {
                continue;
            }
            let (actual, overlap, inherited) = trial(mode, &mut rng, &home.0, &case, deadline);
            if mode == Launch::NewSession && actual == delayed {
                assert_eq!(run(&home.0, &case, || {}), expected);
                control = true;
                continue;
            }
            assert_eq!(
                actual, expected,
                "{mode:?} attempt {attempt}, pipe writer retained {inherited}, spawn pending after exit {overlap}"
            );
            if mode != Launch::NewSession && overlap {
                overlaps[usize::from(mode == Launch::Reset)] += 1;
            }
        }
    }
    assert!(
        !overlaps.contains(&0),
        "inconclusive observer/reset overlaps {overlaps:?}"
    );
    assert!(
        control,
        "inconclusive: new-session fork control missed the window"
    );
}
