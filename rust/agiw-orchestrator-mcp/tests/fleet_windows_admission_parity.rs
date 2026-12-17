pub mod l18;
use agiw_orchestrator_mcp::fleet_windows_admission::{assess, bind_evidence, evidence_problem};
use agiw_orchestrator_mcp::json::{self, Value as V};
use agiw_orchestrator_mcp::{process, urandom};
use std::time::Duration;

#[test]
// fleet_windows_admission.py: def BoundEvidence.__init__(self, transport_bound, share_present, observed_at, served_model, model_verified, reservation_valid, reservation_job, reservation_model, reservation_expires_at)
fn unknown_evidence_keywords() {
    const INPUT: &str = "AGIW_BOUND_PROOF";
    if let Ok(input) = std::env::var(INPUT) {
        let json::Parsed::Value(proof) = json::loads(&input, json::LOADS) else {
            panic!("invalid proof")
        };
        bind_evidence(&proof);
        return;
    }
    let (mut seed, n) = l18::fuzz();
    let mut cases = vec![
        V::object(vec![("unknown", V::Null)]),
        V::object(vec![("self", V::Null), ("bad", V::Null)]),
        V::object(vec![("z", V::Null), ("a", V::Null), ("self", V::Null)]),
        V::object(vec![
            ("share_present", V::Bool(true)),
            ("share_presen", V::Null),
        ]),
        V::object(vec![("reservaTion", V::Null)]),
        V::object(vec![("sélf", V::Null)]),
        V::object(vec![("se🦆lf", V::Null)]),
        V::object(vec![("'\n\0", V::Null)]),
    ];
    for _ in 0..n {
        let names = [
            "observed_at",
            "reservation_job",
            "reservation_model",
            "model_verified",
        ];
        let mut name = names[l18::next(&mut seed) as usize % names.len()].to_owned();
        let index = l18::next(&mut seed) as usize % (name.len() + 1);
        let extras = ["X", "é", "_", "💛", "extra", "xyzxyzxyz"];
        name.insert_str(index, extras[l18::next(&mut seed) as usize % extras.len()]);
        cases.push(V::object(vec![(&name, V::Null)]));
    }
    let oracle = l18::oracle(
        include_str!("fleet_windows_admission_bind.pyfragment"),
        &cases,
    );
    let dir = l18::Temp(urandom::mkdtemp("agiw-binding-"));
    let runner = std::env::current_exe().expect("test binary");
    for (case, expected) in cases.iter().zip(oracle) {
        let V::String(message) = expected else {
            panic!("Python accepted {case:?}")
        };
        let result = process::run(
            &[
                runner.to_str().expect("test path").into(),
                "--exact".into(),
                "unknown_evidence_keywords".into(),
                "--nocapture".into(),
            ],
            Some(&dir.0),
            &[
                ("HOME".into(), dir.0.to_str().expect("temp path").into()),
                (INPUT.into(), json::dumps(case, json::DUMPS_COMPACT)),
                ("RUST_BACKTRACE".into(), "0".into()),
            ],
            Duration::from_secs(5),
        );
        let process::Outcome::Exited { code, stderr, .. } = result else {
            panic!("runner failed: {result:?}")
        };
        assert_eq!(code, Some(101), "{case:?}");
        assert!(
            stderr.contains(&format!("\n{}\n", message.as_str().unwrap())),
            "{message:?} vs {stderr:?}"
        );
    }
}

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
        let bindings: &[bool] = match (&proof, i) {
            (V::Object(_), 29) => &[true, false],
            (V::Object(_), _) => &[true],
            _ => &[false],
        };
        for &bound in bindings {
            let evidence = if bound { bind_evidence(&proof) } else { None };
            let issue = evidence_problem(evidence.as_ref(), &now)
                .err()
                .map_or(V::Null, s);
            let assessment = assess(&status, evidence.as_ref(), &model, &job, &name, &now);
            if i == 29 {
                assert_eq!(
                    assessment.reason,
                    if bound {
                        "offline-candidate-only"
                    } else {
                        "evidence-unknown"
                    }
                );
            }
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
            cases.push(V::Array(vec![
                status.clone(),
                proof.clone(),
                model.clone(),
                job.clone(),
                name.clone(),
                now.clone(),
                V::Bool(bound),
            ]));
        }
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
