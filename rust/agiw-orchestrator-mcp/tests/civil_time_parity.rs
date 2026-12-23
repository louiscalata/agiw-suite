pub mod l18;

use agiw_orchestrator_mcp::{civil_time, json::Value};
use std::time::{Duration, UNIX_EPOCH};

// eci_jobs.py: def _utc_now()
fn compare(nanos: &[i64]) {
    let cases = nanos
        .iter()
        .map(|n| Value::integer((*n).into()))
        .collect::<Vec<_>>();
    let expected = l18::oracle(include_str!("civil_time.pyfragment"), &cases);
    for (&n, want) in nanos.iter().zip(expected) {
        let delta = Duration::from_nanos(n.unsigned_abs());
        let time = if n < 0 {
            UNIX_EPOCH - delta
        } else {
            UNIX_EPOCH + delta
        };
        let actual = civil_time::at(time);
        assert_eq!(
            Value::Array(vec![
                Value::string(actual.iso()),
                Value::string(actual.imf_fixdate())
            ]),
            want,
            "{n}"
        );
    }
}

#[test]
// eci_jobs.py: def _utc_now()
fn before_epoch() {
    compare(&[0, -86_400_000_000_000, -1_250_000_000]);
}

#[test]
// CPython 3.13, Lib/email/utils.py: def formatdate(timeval=None, localtime=False, usegmt=False)
fn fractional_rollover() {
    compare(&[1_999_999_400, 1_999_999_900, 86_399_999_999_900, -100]);
}
