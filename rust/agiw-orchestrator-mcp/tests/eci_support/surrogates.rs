use super::*;

#[test]
// eci_fast_check.py: def validate_observation(o)
fn surrogate_answer_keys() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5a11ce, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(64, |s| s.parse().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut observations = Vec::new();
    let mut summaries = Vec::new();
    let mut benches = Vec::new();
    let mut chances = Vec::new();
    for i in 0..count + 4 {
        let point = match i {
            0 => 0xd800,
            1 => 0xdc80,
            2 => 0xdcff,
            3 => 0xdfff,
            _ => 0xd800 + rng.below(2048) as u32,
        };
        let lone: json::PyStr = [point].into_iter().collect();
        let id = s(json::PyStr::from("item:") + &lone);
        let answer = lone.repeat(1 + rng.below(128));
        let row = Value::object(vec![
            ("item_id", id.clone()),
            ("outcome", s("correct")),
            ("parsed", Value::Bool(true)),
            ("correct", Value::Bool(true)),
            ("answer_value", s(&answer)),
            ("finish_reason", s("stop")),
            ("error", Value::Null),
            ("cut_off", Value::Bool(false)),
            ("prompt_tokens", num(1)),
            ("completion_tokens", num(1)),
            ("seconds", num(1)),
        ]);
        let spec = Value::object(vec![
            ("benchmark", s(&lone)),
            ("item_ids", Value::Array(vec![id])),
            ("chance", Value::Null),
        ]);
        let rows = Value::Array(vec![row.clone()]);
        observations.push(Value::Array(vec![row]));
        benches.push(Value::Array(vec![Value::object(vec![(
            "observations",
            rows.clone(),
        )])]));
        summaries.push(Value::Array(vec![spec, rows, num(1), s("complete")]));
        chances.push(Value::Array(vec![
            num(1),
            s(json::PyStr::from("0.1") + &lone),
        ]));
    }
    parity("validate_observation", &observations, |v| {
        validate_observation(&v[0]).map(|_| Value::Null)
    });
    parity("summarize", &summaries, |v| {
        summarize(&v[0], &v[1], &v[2], &v[3])
    });
    parity("_summarize_v1", &summaries, |v| {
        _summarize_v1(&v[0], &v[1], &v[2], &v[3])
    });
    parity("outcomes", &benches, |v| Ok(outcomes(&v[0])));
    parity("_outcomes_v1", &benches, |v| Ok(_outcomes_v1(&v[0])));
    parity("normalized", &chances, |v| normalized(&v[0], &v[1]));
}
