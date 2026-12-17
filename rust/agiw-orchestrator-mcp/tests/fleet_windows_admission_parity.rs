pub mod l18;
use agiw_orchestrator_mcp::fleet_windows_admission::{assess, evidence_problem};
use agiw_orchestrator_mcp::json::Value as V;

#[test]
// fleet_windows_admission.py: def assess(status, evidence, *, requested_model, job_id, lane, now)
fn admission() {
    let (mut seed, n) = l18::fuzz();
    let mut cases = vec![];
    let mut expected = vec![];
    let s = V::string;
    let one = V::integer(1);
    let yes = V::Bool(true);
    for i in 0..30 + n {
        let mut proof = V::object(vec![
            ("transport_bound", yes.clone()),
            ("share_present", yes.clone()),
            ("observed_at", V::Float(95.0)),
            ("served_model", s("demo")),
            ("model_verified", yes.clone()),
            ("reservation_valid", yes.clone()),
            ("reservation_job", s("job")),
            ("reservation_model", s("demo")),
            ("reservation_expires_at", V::Float(101.0)),
        ]);
        let mut lane = V::object(vec![
            ("up", yes.clone()),
            ("model", s("demo")),
            ("outstandingJobs", V::integer(0)),
            ("macSlotsInUse", V::integer(0)),
            ("macSlotsUnsafe", V::integer(0)),
            ("slotsPerLane", one.clone()),
        ]);
        let mut slots = V::object(vec![("busy", V::integer(0)), ("total", one.clone())]);
        let mut worker = V::object(vec![
            ("ok", yes.clone()),
            ("heartbeatAgeSeconds", V::Float(25.0)),
        ]);
        let mut status = V::object(vec![
            ("schemaVersion", one.clone()),
            ("usable", yes.clone()),
            ("switch", V::object(vec![("state", s("on"))])),
        ]);
        let mut now = V::Float(100.0);
        let mut name = s("lane");
        let mut model = s("demo");
        let mut job = s("job");
        let bad = if i < 30 {
            V::Null
        } else {
            [
                V::Null,
                V::Bool(false),
                s("on"),
                V::Float(0.0),
                yes.clone(),
                V::integer(0),
                V::integer(65),
                V::integer(-1),
            ][(l18::next(&mut seed) % 8) as usize]
                .clone()
        };
        match if i < 30 {
            i
        } else {
            l18::next(&mut seed) as usize % 30
        } {
            0 => proof = bad,
            1 => now = bad,
            2 => name = bad,
            3 => model = bad,
            4 => job = bad,
            5..=13 => {
                let k = if let V::Object(fields) = &proof {
                    fields[(i + 4) % 9].0.clone()
                } else {
                    unreachable!()
                };
                proof.set(&k, bad)
            }
            14 => status.set("schemaVersion", bad),
            15 => status.set("switch", bad),
            16 => status.set("usable", bad),
            17 => worker.set("ok", bad),
            18 => worker.set("heartbeatAgeSeconds", bad),
            19..=24 => {
                let k = if let V::Object(fields) = &lane {
                    fields[(i + 5) % 6].0.clone()
                } else {
                    unreachable!()
                };
                lane.set(&k, bad)
            }
            25 => slots.set("busy", bad),
            26 => slots.set("total", bad),
            27 => slots = bad,
            28 => proof.set("reservation_expires_at", now.clone()),
            _ => {}
        }
        lane.set("pcSlots", slots);
        status.set("worker", worker);
        status.set("lanes", V::object(vec![("lane", lane)]));
        let issue = evidence_problem(&proof, &now).err().map_or(V::Null, s);
        let assessment = assess(&status, &proof, &model, &job, &name, &now);
        expected.push(V::Array(vec![
            issue,
            V::object(vec![
                ("reason", s(assessment.reason)),
                (
                    "candidate",
                    assessment.candidate.map_or(V::Null, |c| c.as_dict()),
                ),
            ]),
        ]));
        cases.push(V::Array(vec![status, proof, model, job, name, now]));
    }
    for (i, (a, b)) in expected
        .iter()
        .zip(l18::oracle(
            include_str!("fleet_windows_admission.pyfragment"),
            &cases,
        ))
        .enumerate()
    {
        assert_eq!(a, &b, "case {i}")
    }
}
