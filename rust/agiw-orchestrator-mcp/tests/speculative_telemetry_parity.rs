mod fuzz_support;
mod observer_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::speculative_telemetry as telemetry;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

const FIXED: [&str; 13] = [
    "[null,null,null,null,null]",
    r#"[false,[],1,"a",false]"#,
    r#"[true,[],{"speculative":[],"draft_n":2,"n_accepted":1},{"timings":[]},null]"#,
    r#"[0,{"draft_n":0,"n_draft":4},{"speculative":{"draft_n":0},"draft_n":2},{"draftAcceptanceRate":0.9},"disabled"]"#,
    r#"[1,{"draft_n":15,"draft_n_accepted":7},{"speculative":{"n_drafted":10},"n_accepted":2},{"fallbackReason":"missing_draft"},null]"#,
    r#"[0.5,{"n_accepted":2},{"draft_n":1,"n_accepted":2},{"timings":{"draft_n":4,"n_accepted":1},"draftN":5},"load_failure"]"#,
    r#"[1000000,{"predicted_per_second":1000000,"promptPerSecond":-0.0},{"draft_n":5,"speculative":{"n_accepted":0}},{"draftN":4,"draftAcceptanceRate":0.25},"vocab_mismatch"]"#,
    r#"[1000001,{"draft_n":-1,"n_draft":true,"n_drafted":7,"n_draft_accepted":6},{"draft_n":0},{"draftAcceptanceRate":1},"missing_draft"]"#,
    r#"[2147483647,{"draft_n":2147483647,"n_accepted":2147483647},{},{"fallbackReason":"load_failure"},"unknown"]"#,
    r#"[2147483648,{"draft_n":2147483648,"predicted_per_second":-1,"predictedPerSecond":17},{},{"draftAcceptanceRate":1},null]"#,
    r#"[NaN,{"prompt_per_second":NaN,"promptPerSecond":15},{},{"draftN":0,"draftAcceptanceRate":0.25},null]"#,
    r#"[Infinity,{"predicted_per_second":Infinity},{},{"timings":{"predictedPerSecond":123},"draftNAccepted":1,"draftN":0},null]"#,
    r#"[-0.0,{"draft_n":3,"n_accepted":4},{"speculative":{"draft_n":1.0},"n_draft":3},{"draftAcceptanceRate":0.75},null]"#,
];

// speculative_telemetry.py: def receipt_speculative_fields(*, timings=None, record=None, fallback_reason=None)
fn case(input: Value) -> (Value, Value) {
    let Array(values) = &input else {
        unreachable!()
    };
    let [number, timings, slot, record, reason] = values.as_slice() else {
        unreachable!()
    };
    let data = match timings {
        Value::Object(_) => timings,
        _ => &Value::Object(Vec::new()),
    };
    let counts = telemetry::draft_counts(data);
    let output = Array(vec![
        telemetry::bounded_number(number, 1.0),
        telemetry::speed(number),
        telemetry::count(number),
        telemetry::first_valid(data, telemetry::count, &["draft_n", "n_draft", "n_drafted"]),
        counts.clone(),
        telemetry::with_draft_rate(counts).expect("validated counts"),
        telemetry::parse_llama_timings(timings),
        telemetry::parse_slot_speculative(slot),
        telemetry::normalize_fallback_reason(reason),
        telemetry::receipt_speculative_fields(timings, record, reason),
    ]);
    (input, output)
}

// speculative_telemetry.py: def _bounded_number(value, maximum)
fn number(rng: &mut XorShift64Star) -> Value {
    match rng.below(12) {
        0 => Null,
        1 => Bool(true),
        2 => Value::String(soup(rng, 3)),
        3 => Float(f64::from_bits(rng.next_u64())),
        4 => Value::Integer("9".repeat(400)),
        5 => Float(rng.below(200) as f64 / 100.0),
        6 => Value::integer(*rng.choice(&[-1, 0, 1, 1_000_000, 2_147_483_647, 2_147_483_648])),
        _ => Value::integer(rng.below(64) as i128),
    }
}

// speculative_telemetry.py: def parse_llama_timings(timings)
fn row(rng: &mut XorShift64Star) -> Value {
    let mut object = Value::object(vec![]);
    for field in [
        "predicted_per_second",
        "predictedPerSecond",
        "prompt_per_second",
        "promptPerSecond",
        "draft_n",
        "n_draft",
        "n_drafted",
        "draft_n_accepted",
        "n_draft_accepted",
        "n_accepted",
        "draftN",
        "draftNAccepted",
        "draftAcceptanceRate",
    ] {
        if rng.below(3) == 0 {
            object.set(field, number(rng));
        }
    }
    object
}

// speculative_telemetry.py: def normalize_fallback_reason(value)
fn reason(rng: &mut XorShift64Star) -> Value {
    match rng.below(5) {
        0 | 1 => Null,
        2 => Value::String(soup(rng, 3)),
        3 => Array(vec![]),
        _ => s(rng.choice(&telemetry::FALLBACK_REASONS)),
    }
}

#[test]
// speculative_telemetry.py: def receipt_speculative_fields(*, timings=None, record=None, fallback_reason=None)
fn timings_slots_and_receipts_match_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_F00D, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse::<usize>().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    for text in FIXED {
        let Parsed::Value(fixture) = json::loads(text, json::LOADS) else {
            panic!("fixture")
        };
        cases.push(case(fixture));
    }
    for _ in 0..count {
        let mut record = row(&mut rng);
        let mut slot = row(&mut rng);
        record.set("timings", row(&mut rng));
        record.set("fallbackReason", reason(&mut rng));
        slot.set("speculative", row(&mut rng));
        cases.push(case(Array(vec![
            number(&mut rng),
            row(&mut rng),
            slot,
            record,
            reason(&mut rng),
        ])));
    }
    observer_oracle::compare(include_str!("speculative_telemetry.pyfragment"), &cases);
}

#[test]
#[should_panic(expected = "AttributeError: 'list' object has no attribute 'get'")]
// speculative_telemetry.py: def _first_valid(data, parse, *keys)
fn first_valid_rejects_list() {
    telemetry::first_valid(&Array(vec![]), telemetry::count, &["draft_n"]);
}

#[test]
#[should_panic(expected = "AttributeError: 'list' object has no attribute 'get'")]
// speculative_telemetry.py: def _draft_counts(data)
fn draft_counts_rejects_list() {
    telemetry::draft_counts(&Array(vec![]));
}

// speculative_telemetry.py: def _with_draft_rate(fields)
fn rate_case(drafted: Value, accepted: Value) -> (Value, Value) {
    let fields = Value::object(vec![("draftN", drafted), ("draftNAccepted", accepted)]);
    let result = telemetry::with_draft_rate(fields.clone()).expect("numeric operands");
    (fields, result)
}

// speculative_telemetry.py: def _with_draft_rate(fields)
fn rate_number(rng: &mut XorShift64Star) -> Value {
    let n = rng.below(32) as i128 - 8;
    match rng.below(4) {
        0 => Bool(n % 2 == 0),
        1 => Value::integer(n),
        2 => Float(n as f64),
        _ => Float(n as f64 / 2.0),
    }
}

#[test]
// speculative_telemetry.py: def _with_draft_rate(fields)
fn draft_helpers_match_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_F00D, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse::<usize>().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let list = Array(vec![]);
    let empty = telemetry::first_valid(&list, telemetry::count, &[]);
    let error = Array(vec![
        s("AttributeError"),
        s("'list' object has no attribute 'get'"),
    ]);
    let mut cases = vec![(list, Array(vec![empty, error.clone(), error]))];
    let numbers = [
        Null,
        Bool(false),
        Bool(true),
        Value::integer(0),
        Value::integer(1),
        Value::integer(2),
        Value::integer(-2),
        Float(-0.0),
        Float(0.5),
        Float(1.0),
        Float(2.0),
        Float(f64::NAN),
        Float(f64::INFINITY),
        Float(f64::NEG_INFINITY),
        Float((1_u64 << 53) as f64),
        Value::integer(1 << 53),
        Value::integer((1 << 53) + 1),
    ];
    for drafted in &numbers {
        for accepted in &numbers {
            cases.push(rate_case(drafted.clone(), accepted.clone()));
        }
    }
    for _ in 0..count {
        cases.push(rate_case(rate_number(&mut rng), rate_number(&mut rng)));
    }
    observer_oracle::compare(
        include_str!("speculative_telemetry_helpers.pyfragment"),
        &cases,
    );
}

// speculative_telemetry.py: def _with_draft_rate(fields)
fn rate_fields(drafted: Value, accepted: Value) -> Value {
    Value::object(vec![
        ("draftN", drafted),
        ("draftAcceptanceRate", s("old")),
        ("extra", Bool(true)),
        ("draftNAccepted", accepted),
    ])
}

#[test]
// speculative_telemetry.py: def _with_draft_rate(fields)
fn draft_rate_non_numbers_match_python() {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_F00D, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse::<usize>().unwrap());
    let mut rng = XorShift64Star::new(seed);
    let one = Value::integer(1);
    let huge = Value::Integer(format!("-{}", "9".repeat(400)));
    let mut inputs = vec![
        Null,
        Bool(false),
        one.clone(),
        Float(0.5),
        s(""),
        Array(vec![]),
        Value::object(vec![]),
        Value::object(vec![("draftN", Null)]),
        Value::object(vec![("draftNAccepted", Null)]),
        rate_fields(one.clone(), huge.clone()),
        rate_fields(Float(1.0), huge),
    ];
    let values = [
        Null,
        Bool(false),
        Bool(true),
        Value::integer(0),
        one.clone(),
        Float(0.5),
        Float(f64::NAN),
        Float(f64::INFINITY),
        Float(f64::NEG_INFINITY),
        s(""),
        s("10"),
        s("2"),
        s("é"),
        Array(vec![]),
        Array(vec![Null]),
        Array(vec![one.clone()]),
        Array(vec![Value::integer(2)]),
        Array(vec![Bool(true), s("a")]),
        Array(vec![one, Float(0.5)]),
        Array(vec![Array(vec![s("x")])]),
        Array(vec![Float(f64::NAN)]),
        Array(vec![Value::object(vec![("n", Float(f64::NAN))])]),
        Value::object(vec![]),
        Value::object(vec![("x", Bool(true))]),
    ];
    for drafted in &values {
        for accepted in &values {
            inputs.push(rate_fields(drafted.clone(), accepted.clone()));
        }
    }
    let mut operand = || match rng.below(4) {
        0 => Value::String(soup(&mut rng, 6)),
        1 => Array(vec![rng.choice(&values).clone(), rate_number(&mut rng)]),
        2 => rate_number(&mut rng),
        _ => rng.choice(&values).clone(),
    };
    for _ in 0..count {
        inputs.push(rate_fields(operand(), operand()));
    }
    let cases: Vec<_> = inputs
        .into_iter()
        .map(|fields| {
            let result = match telemetry::with_draft_rate(fields.clone()) {
                Ok(value) => value,
                Err(error) => Array(vec![s(error.class), s(&error.code()), s(&error.message)]),
            };
            (fields, result)
        })
        .collect();
    observer_oracle::compare(
        include_str!("speculative_telemetry_rates.pyfragment"),
        &cases,
    );
}
