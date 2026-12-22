use super::*;
use std::cell::Cell;
use std::io::Write;

use crate::fleet_repo_patch_live::suite_oracle;

#[test]
// model_control.py: def _run_cli(action, model_id, *, operation=None)
fn cleanup_order() {
    if crate::process::rerun_pipe_test_alone() {
        return;
    }
    let mut oracle = suite_oracle::Oracle::new(include_str!("cleanup.pyfragment"));
    let mut cases = Vec::new();
    for deny in [false, true] {
        let op = Operation::new(super::super::journal::Identity {
            operation_id: "op",
            action: "unload",
            model_id: "m",
            model_key: "m",
        });
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        op.register(child.id());
        op.cancel();
        let deadline = Instant::now() + UNLOAD_TIMEOUT;
        while agiw_posix_sys::peek_exit_code(&child).unwrap().is_none() {
            assert!(Instant::now() < deadline, "fixture child did not exit");
            std::thread::yield_now();
        }
        let (reader, mut writer) = io::pipe().unwrap();
        let open = Cell::new(false);
        let signal = |_, _| {
            open.set((&writer).write_all(b"x").is_ok());
            if deny {
                Err(io::Error::from_raw_os_error(1))
            } else {
                Ok(())
            }
        };
        let leader = Leader {
            child: &mut child,
            operation: Some(&op),
            reaped: false,
            argv: vec![],
            signal: &signal,
        };
        let error = leader.run("unload", UNLOAD_TIMEOUT, reader).unwrap_err();
        let waited = agiw_posix_sys::peek_exit_code(&child).is_err();
        child.wait().unwrap();
        let actual = Value::Array(vec![
            s(error.class),
            Value::Bool(open.get()),
            Value::Bool(waited),
            Value::Bool(writer.write_all(b"x").is_err()),
            Value::Bool(op.cleanup_failed.load(Ordering::Acquire)),
            Value::Bool(op.process.load(Ordering::Acquire) == 0),
        ]);
        cases.push((actual, oracle.ask(&Value::Bool(deny))));
    }
    assert!(cases.iter().all(|(a, b)| a == b), "{cases:?}");
}
