mod checkout;
pub mod l18;
use agiw_orchestrator_mcp::{
    fleet_jev as j,
    fleet_state::FleetError,
    json::{self, Value as V},
};

// fleet_jev.py: def preanalyze(program, judge)
fn result(v: Result<V, FleetError>) -> V {
    v.unwrap_or_else(|e| V::Array(vec![V::string(e.code), V::string(e.message)]))
}

#[test]
// fleet_jev.py: def preanalyze(program, judge)
fn judgment() {
    let (mut seed, n) = l18::fuzz();
    let mut cases = vec![];
    let mut expected = vec![];
    let s = |value: &str| V::string(value);
    let mut projected = 0;
    for i in 0..24 + n {
        let r = if i < 24 {
            i
        } else {
            l18::next(&mut seed) as usize
        };
        let mode = r % 24;
        let program = s([
            "nisi-smoke.mjs",
            "tiny-arithmetic.mjs",
            "tiny-extraction.mjs",
            "invalid",
        ][if mode == 3 { 3 } else { r % 3 }]);
        let number = match mode {
            4 => V::Bool(false),
            5 => V::Float(-0.001),
            6 => V::Float(1.001),
            7 => V::Float(0.5),
            8 => V::integer(1),
            _ => V::Float((r % 500) as f64 / 1000.0),
        };
        let model = match mode {
            9 => "bad model",
            10 => "other",
            11 => "jev-latest",
            _ => j::JEV_MODEL,
        };
        let mut plan = V::object(vec![(
            "choice",
            s(match mode {
                12 => "wrong",
                13 => "direct",
                _ => "reason",
            }),
        )]);
        if mode % 2 == 0 {
            plan.set(
                "confidence",
                if mode == 14 { V::Null } else { number.clone() },
            )
        }
        let answers = V::object(vec![
            ("plan", plan),
            ("underspecified", V::object(vec![("noul", number.clone())])),
        ]);
        let response = V::object(vec![
            ("model", s(j::JEV_MODEL)),
            ("answers", answers),
            ("usage", s(if mode == 15 { "synthetic" } else { "ok" })),
        ]);
        let raw = match mode {
            16 => "{".into(),
            17 => r#"{"a":3,"a":0}"#.into(),
            _ => json::dumps(&response, j::DUMPS),
        };
        let status = match mode {
            18 => 0,
            19 => 302,
            20 => 500,
            _ => 200u16,
        };
        let timeout = if mode == 21 { 0.0 } else { 60.0 };
        let fixture = if mode == 1 { "" } else { "synthetic" };
        let judge = j::JevJudge::new(fixture, model, timeout);
        let default_judge = j::JevJudge::new(fixture, j::JEV_MODEL, timeout);
        let mut trace = vec![];
        let mut open = |req: j::Request<'_>| {
            trace.push(V::Array(vec![
                s(req.endpoint),
                s(req.method),
                s(req.content_type),
                s(&req.body),
                V::Float(req.timeout_s),
            ]));
            if status == 200 {
                trace.push(V::integer(req.limit as i128))
            }
            (status != 0).then(|| (status, raw.as_bytes().to_vec()))
        };
        let questions = j::plan_questions();
        let state = result(j::task_state(checkout::root(), &program));
        let summary = result(j::summary(&response));
        let projection = if matches!(summary, V::Object(_)) {
            projected += 1;
            j::evidence_response(&summary)
        } else {
            V::Null
        };
        let decoded = result(judge.decode(raw.as_bytes()));
        let call = result(judge.call(&state, &questions, &mut open));
        let default_call = result(default_judge.call(&state, &questions, &mut open));
        let mut run = |a: &V, b: &V| judge.call(a, b, &mut open);
        let pre = result(j::preanalyze(
            checkout::root(),
            &program,
            if mode == 2 { None } else { Some(&mut run) },
        ));
        let mut evidence = match &mut pre.clone() {
            V::Object(fields) => {
                fields.retain(|(k, _)| k != "status");
                V::Object(std::mem::take(fields))
            }
            _ => V::Object(vec![]),
        };
        let valid = j::valid_evidence(checkout::root(), &evidence, &program);
        evidence.set("plan", s("bad"));
        let unique = result(j::unique(vec![
            ("a".into(), V::integer(0)),
            (if mode == 0 { "b" } else { "a" }.into(), V::integer(1)),
        ]));
        expected.push(V::Array(vec![
            questions,
            state,
            summary,
            projection,
            V::Bool(j::probability(&number)),
            decoded,
            call,
            default_call,
            pre,
            V::Bool(valid),
            V::Bool(j::valid_evidence(checkout::root(), &evidence, &program)),
            V::Array(trace),
            unique,
            j::redirect_request().map_or(V::Null, |()| V::Bool(true)),
        ]));
        cases.push(V::Array(vec![
            program,
            response,
            V::integer(status.into()),
            V::integer(mode as i128),
            number,
            V::string(raw),
            V::Float(timeout),
            s(model),
        ]));
    }
    assert!(projected > 0);
    for (i, (a, b)) in expected
        .iter()
        .zip(l18::oracle(include_str!("fleet_jev.pyfragment"), &cases))
        .enumerate()
    {
        assert_eq!(a, &b, "case {i}")
    }
}

#[test]
// fleet_jev.py: def task_state(program)
fn task_manifest_keys() {
    let tmp = l18::Temp(agiw_orchestrator_mcp::urandom::mkdtemp("manifest-").expect("mkdtemp"));
    let path = tmp.0.join("fixture.json");
    let manifest = r#"{"schemaVersion":1,"tasks":{"\ud800":{"taskId":"\ud800","mode":"m","language":"t","allowedFiles":["a\udcff"],"acceptanceCriteria":["a"]},"\\ud800":{"taskId":"literal","mode":"m","language":"t","allowedFiles":["a"],"acceptanceCriteria":["a"]}}}"#;
    std::fs::write(&path, manifest).unwrap();
    let V::Array(keys) = &json::loads_with_message(r#"["\ud800","\\ud800"]"#).unwrap() else {
        unreachable!()
    };
    let cases = keys
        .iter()
        .map(|k| V::Array(vec![V::string(path.to_str().unwrap()), k.clone()]))
        .collect::<Vec<_>>();
    let values = keys
        .iter()
        .map(|k| result(j::task_state_at(k, &path)))
        .collect::<Vec<_>>();
    assert_eq!(
        l18::oracle(include_str!("fleet_manifest.pyfragment"), &cases),
        values
    );
}

#[test]
// fleet_jev.py: def preanalyze(program, judge)
fn nested_pairs_hook() {
    let tmp = l18::Temp(agiw_orchestrator_mcp::urandom::mkdtemp("jev-").unwrap());
    let path = tmp.0.join(j::TASKS);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let manifest = std::fs::read_to_string(checkout::root().join(j::TASKS)).unwrap();
    let reply = r#"{"model":"jev-1.16.0","answers":{"plan":{"choice":"direct"},"underspecified":{"noul":0}}}"#;
    let pad = format!(r#""pad":{}{{}}{},"#, "[".repeat(9995), "]".repeat(9995));
    let mut cases = Vec::new();
    let mut results = Vec::new();
    for side in ["manifest", "reply"] {
        let padded = |name, text: &str| {
            text.replacen(
                '{',
                &format!("{{{}", if name == side { &pad } else { "" }),
                1,
            )
        };
        let raw = padded("reply", reply);
        let task = padded("manifest", &manifest);
        std::fs::write(&path, &task).unwrap();
        let mut calls = 0;
        let mut judge = |s: &V, q: &V| {
            j::JevJudge::new("fixture", j::JEV_MODEL, 60.).call(s, q, |_| {
                calls += 1;
                Some((200, raw.as_bytes().to_vec()))
            })
        };
        let pre = j::preanalyze(&tmp.0, &V::string("nisi-smoke.mjs"), Some(&mut judge));
        results.push(V::Array(vec![result(pre), V::integer(calls)]));
        cases.push(V::Array(vec![V::string(task), V::string(raw)]));
    }
    assert_eq!(
        results,
        l18::oracle(include_str!("fleet_jev.pyfragment"), &cases)
    );
}
