mod fuzz_support;
#[path = "l15/invariants.rs"]
mod invariants;
mod l15;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::invariant_two_sided as t;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float},
};
use agiw_orchestrator_mcp::telemetry_records;
use fuzz_support::{soup, XorShift64Star};
use std::os::unix::fs::DirBuilderExt;
use std::time::UNIX_EPOCH;

#[test]
// invariant_two_sided.py: def generate()
fn two_sided_matches_python() {
    let root = l15::Temp::new();
    let (seed, n) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut inputs = vec![];
    let mut expected = t::generate(&root.0);
    assert_eq!(expected.len(), 347);
    for i in 0..n {
        let dir = root.0.join(format!("extra-{i}"));
        let count = 1 + rng.below(4);
        let age = *rng.choice(&[0.0, 1.0, 3.125, 90.0, 299.999, 301.0, 1800.0, 86400.0]);
        let success = rng.below(2) == 1;
        let value = num(rng.below(1 << 16));
        let label = soup(&mut rng, 4);
        let lane_age = Float(rng.below(3000) as f64 / 1000.0);
        let cache_age = rng.below(11000) as f64 / 1000.0;
        inputs.push(Array(vec![
            num(count),
            Float(age),
            Bool(success),
            value.clone(),
            s(&label),
            lane_age.clone(),
            Float(cache_age),
        ]));
        t::archive(&dir, age);
        let path = dir.join(".local/state/codemode-router/archive/done.json");
        let doc = telemetry_records::json_object(&std::fs::read(&path).unwrap(), 4096).unwrap();
        let mtime = path
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        expected.push(Array(vec![doc, Float(mtime)]));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join(".local/state/inference-monitor/receipts"))
            .unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.join(".local/state/codemode-router/active"))
            .unwrap();
        expected.push(t::read_activity(&dir));
        let (jobs, src) = t::journal(count, age, success);
        expected.push(Array(vec![jobs, src]));
        let metric = Value::object(vec![
            ("kind", s("local")),
            ("stage", s(&format!("draft{label}"))),
            ("endpoint", s("http://127.0.0.1:1234")),
            ("model", s("fixture/model")),
            ("tok", value.clone()),
            ("sec", num(2)),
            ("finish", s("stop")),
        ]);
        let (jobs, src) = t::manifest(
            &dir,
            &Value::object(vec![("metrics", Array(vec![metric]))]),
            age,
        );
        expected.push(Array(vec![jobs, src]));
        let (snap, expected_data, now) = t::healthy(&dir, "alias-queued", &value);
        expected.push(Array(vec![snap, expected_data, Float(now)]));
        expected.push(t::windows_healthy(
            &dir,
            1 + count % 2,
            success,
            &lane_age,
            cache_age,
        ));
        expected.push(t::emit(
            "test",
            s(&label),
            Value::object(vec![]),
            value,
            vec![("success", Bool(success))],
        ));
    }
    let result = l15::oracle(
        include_str!("invariant_two_sided.pyfragment"),
        &json::dumps(&Array(inputs), json::DUMPS_COMPACT),
    );
    invariants::compare(expected, &result);
}
