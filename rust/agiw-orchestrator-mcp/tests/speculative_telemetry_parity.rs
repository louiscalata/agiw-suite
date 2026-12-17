mod fuzz_support;
mod observer_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::speculative_telemetry as telemetry;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

const FIXED: [&str; 12] = [
    "[null,null,null,null,null]",
    r#"[false,[],1,"a",false]"#,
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
    let counts = telemetry::draft_counts(timings);
    let output = Array(vec![
        telemetry::bounded_number(number, 1.0),
        telemetry::speed(number),
        telemetry::count(number),
        telemetry::first_valid(
            timings,
            telemetry::count,
            &["draft_n", "n_draft", "n_drafted"],
        ),
        counts.clone(),
        telemetry::with_draft_rate(counts),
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
