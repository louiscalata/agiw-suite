mod fuzz_support;
#[path = "l15/invariants.rs"]
mod invariants;
mod l15;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::invariant_dimensions as d;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{Array, Bool, Float, Null},
};
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
#[should_panic(expected = "TYPEERROR: dict() got multiple values for keyword argument 'now'")]
// invariant_dimensions.py: def case(dimension, inputs, snapshot, expected, **extra)
fn duplicate_now() {
    d::case("test", Null, Null, Null, vec![("now", num(1))]);
}

#[test]
#[should_panic(expected = "FILENOTFOUNDERROR: [Errno 2] No such file or directory")]
// invariant_dimensions.py: def active_projection(root, count, state, history, *, age=1)
fn active_projection_missing_root() {
    let root = l15::Temp::new();
    d::active_projection(&root.0.join("missing"), 1, "running", true, 1.);
}

#[test]
#[should_panic(expected = "FILENOTFOUNDERROR: [Errno 2] No such file or directory")]
// invariant_dimensions.py: def windows_snapshot(root, mode, queue_mode)
fn windows_snapshot_missing_root() {
    let root = l15::Temp::new();
    d::windows_snapshot(&root.0.join("missing"), "missing", "missing");
}

#[test]
// invariant_dimensions.py: def generate()
fn dimensions_match_python() {
    let root = l15::Temp::new();
    let (seed, n) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut inputs = vec![];
    let mut expected = vec![d::base()];
    expected.extend(d::generate(&root.0));
    assert_eq!(expected.len(), 2575);
    for i in 0..n {
        let dir = root.0.join(i.to_string());
        fs::create_dir(&dir).unwrap();
        let running = rng.below(18);
        let queued = rng.below(18);
        let age = *rng.choice(&[-3.0, -2.0, 0.0, 0.125, 299.999, 300.001, 900.0, 86400.0]);
        let verified = rng.below(2) == 1;
        let state = *rng.choice(&["running", "waiting", "admitting"]);
        let history = rng.below(2) == 1;
        let label = s(&soup(&mut rng, 5));
        let mode = *rng.choice(&[
            "empty",
            "missing",
            "unreadable",
            "bad",
            "partial",
            "cap40",
            "metricscap",
            "guard",
            "scan-cap",
            "recent-cap",
            "metrics8",
            "invalid-metric",
        ]);
        let queue = *rng.choice(&["empty", "missing", "capped", "guard", "one"]);
        inputs.push(Array(vec![
            num(running),
            num(queued),
            Float(age),
            Bool(verified),
            s(state),
            Bool(history),
            label.clone(),
            s(mode),
            s(queue),
        ]));
        let (pipe, counts) = d::projection(&dir, running, queued, age, verified);
        expected.push(Array(vec![pipe, counts]));
        expected.push(d::active_projection(&dir, running, state, history, age));
        expected.push(d::windows_snapshot(&dir, mode, queue));
        expected.push(d::case(
            "test",
            label,
            Null,
            Bool(verified),
            vec![("count", num(running))],
        ));
    }
    let mut markers = vec![];
    let legacy = format!(
        r#""kind":"codemode.nisi.pending.v1","started_unix":1799999998.5,"input_sha256":"{}""#,
        "a".repeat(64)
    );
    let router = |id| format!(r#"{{{legacy},"operation":"draft","runId":"{id}"}}"#);
    for (running, queued, body, mode) in [
        (1, 1, "{bad".to_owned(), 0o600),
        (0, 0, "{}".to_owned(), 0o600),
        (0, 1, format!("{{{legacy}}}"), 0o600),
        (1, 0, router("route-0.draft"), 0o600),
        (1, 2, router("route-2.draft"), 0o600),
        (1, 0, router("route-10.draft"), 0o600),
        (1, 0, router("route-0.draft"), 0o644),
        (1, 0, " ".repeat(4096) + "{}", 0o600),
    ] {
        let path = root.0.join("no-marker");
        fs::write(&path, &body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        markers.push(Array(vec![
            num(running),
            num(queued),
            s(&body),
            num(mode as usize),
        ]));
        let (pipe, counts) = d::projection(&root.0, running, queued, 1., false);
        expected.push(Array(vec![pipe, counts]));
    }
    expected.push(Array(vec![
        s("TYPEERROR"),
        s("dict() got multiple values for keyword argument 'now'"),
    ]));
    for name in ["active-1-running-True-1.0", "win-missing-missing"] {
        expected.push(Array(vec![
            s("FILENOTFOUNDERROR"),
            s(&format!(
                "[Errno 2] No such file or directory: 'missing/{name}'"
            )),
        ]));
    }
    let result = l15::oracle(
        include_str!("invariant_dimensions.pyfragment"),
        &json::dumps(
            &Array(vec![Array(inputs), Array(markers)]),
            json::DUMPS_COMPACT,
        ),
    );
    invariants::compare(expected, &result);
}
