pub mod l18;
use agiw_orchestrator_mcp::fleet_routing_plan::{plan, RoutePlan, WorkerEvidence, WORKERS};
use agiw_orchestrator_mcp::json::Value as V;
use std::collections::HashMap;

#[test]
// fleet_routing_plan.py: def plan(mode, workload, workers, hosted, *, now, source="agent", jev_preanalyzed=False)
fn planning() {
    let (mut seed, n) = l18::fuzz();
    let mut cases = vec![];
    let mut expected = vec![];
    let s = |value: &str| V::string(value);
    for i in 0..32 + n {
        let r = if i < 32 {
            i as u64
        } else {
            l18::next(&mut seed)
        };
        let mode = match r % 16 {
            0 => "other",
            1..=4 => "local",
            _ => "online",
        };
        let workload = match r % 13 {
            0 => "bad",
            1..=6 => "routine",
            _ => "gpu-heavy",
        };
        let source = match r % 15 {
            0 => "notion",
            1 => "other",
            _ => "agent",
        };
        let prior = r & 1 != 0;
        let mut workers = HashMap::new();
        let mut evidence = V::Object(vec![]);
        let mut eligible = vec![];
        for (j, name) in WORKERS.into_iter().enumerate() {
            let flags = if i < 32 { 0 } else { l18::next(&mut seed) };
            let at = if i == 4 {
                0.0
            } else {
                [100.0, 70.0, 69.99, 100.1][flags as usize % 4]
            };
            let row = V::object(vec![
                ("observed_at", V::Float(at)),
                (
                    "busy",
                    if flags % 5 == 1 {
                        V::integer(0)
                    } else {
                        V::Bool(false)
                    },
                ),
                ("authenticated", V::Bool(flags % 5 != 2)),
                ("local_model_ready", V::Bool(flags % 5 != 3)),
                ("lease_available", V::Bool(flags % 5 != 4 || j != 0)),
            ]);
            let worker = WorkerEvidence::from_value(&row);
            eligible.push(V::Bool(worker.eligible(100.0)));
            workers.insert(name, worker);
            evidence.set(name, row);
        }
        let hosted = V::object(vec![
            ("online_opt_in", V::Bool(r % 9 != 3)),
            ("summary_redacted", V::Bool(r % 7 != 3)),
            ("pool_key_verified", V::Bool(r % 11 != 0)),
            ("budget_approved", V::Bool(r % 11 != 1)),
            (
                "jev_ready",
                match r % 5 {
                    0 => V::Bool(true),
                    1 => V::Null,
                    _ => V::Bool(false),
                },
            ),
            (
                "tier",
                [s("general"), s("hard"), s("bad"), V::Bool(true)][(r % 4) as usize].clone(),
            ),
        ]);
        let route = match plan(mode, workload, &workers, &hosted, 100.0, source, prior) {
            Ok(p) => p.as_dict(),
            Err(e) => V::Array(vec![s(e.code), s(&e.message)]),
        };
        expected.push(V::Array(vec![
            V::Array(eligible),
            RoutePlan::for_local(WORKERS[0], prior).as_dict(),
            route,
        ]));
        cases.push(V::Array(vec![
            s(mode),
            s(workload),
            s(source),
            V::Bool(prior),
            evidence,
            hosted,
        ]));
    }
    for (i, (a, b)) in expected
        .iter()
        .zip(l18::oracle(
            include_str!("fleet_routing_plan.pyfragment"),
            &cases,
        ))
        .enumerate()
    {
        assert_eq!(a, &b, "case {i}")
    }
}
