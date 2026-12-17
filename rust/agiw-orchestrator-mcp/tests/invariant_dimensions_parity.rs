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
    let result = l15::oracle(
        include_str!("invariant_dimensions.pyfragment"),
        &json::dumps(&Array(inputs), json::DUMPS_COMPACT),
    );
    invariants::compare(expected, &result);
}
