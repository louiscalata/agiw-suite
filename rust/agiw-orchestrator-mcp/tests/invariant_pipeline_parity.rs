mod fuzz_support;
#[path = "l15/invariants.rs"]
mod invariants;
mod l15;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::invariant_pipeline as p;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Float, Null},
};
use fuzz_support::{soup, XorShift64Star};

const ORACLE: &str = include_str!("invariant_pipeline.pyfragment");

#[test]
// invariant_pipeline.py: def generate()
fn published_snapshots() {
    let root = l15::Temp::new();
    let expected = l15::oracle(ORACLE, r#""generate""#);
    assert_eq!(expected.lines().count(), 2977);
    invariants::compare(p::generate(&root.0), &expected);
}

// invariant_pipeline.py: def model_input(source, mode=None)
fn input(value: Result<Value, &'static str>) -> Value {
    value.unwrap_or_else(|code| Array(vec![s(code), s("")]))
}

#[test]
// invariant_pipeline.py: def collect(*, api=None, cli=None, peers=None)
fn fixture_functions() {
    let (seed, n) = l15::fuzz();
    let mut rng = XorShift64Star::new(seed);
    let mut clocks = vec![
        0.,
        -0.0000005,
        253402300800.,
        -62135596801.,
        1e20,
        -1e20,
        1e17,
        -1e17,
    ];
    clocks.extend((0..n).map(|_| (rng.next_u64() as i64) as f64 / 1e8));
    let mut expected = clocks
        .iter()
        .map(|&at| match p::try_iso(at) {
            Ok(stamp) => Value::String(stamp),
            Err((code, detail)) => Array(vec![s(code), Value::String(detail)]),
        })
        .collect::<Vec<_>>();
    for code in [
        "TIMEOUTERROR",
        "CONNECTIONREFUSEDERROR",
        "UNICODEERROR",
        "VALUEERROR",
        "OSERROR",
        "JSONDECODEERROR",
    ] {
        expected.push(p::collect_inputs(Err(code), Err(code), vec![]));
        expected.push(p::collect_inputs(Ok(p::api()), Err(code), vec![]));
    }
    for items in [
        vec![Null],
        vec![Value::object(vec![]), Null],
        vec![Value::object(vec![("key", s("present"))]), Null],
    ] {
        let payload = Value::object(vec![("models", Array(items))]);
        expected.push(p::collect(Some(payload), None, vec![]));
    }
    let mut modes = vec![None];
    modes.extend(p::MODES.map(Some));
    modes.extend(["partial-zero", "partial-success", "projection-cap"].map(Some));
    let mut cases = vec![];
    for index in 0..modes.len() + n {
        let root = l15::Temp::new();
        let mode = modes
            .get(index)
            .copied()
            .unwrap_or_else(|| *rng.choice(&modes));
        let platform = *rng.choice(&["windows", "linux", "mac", "macos", "unsupported"]);
        let api_mode = if index < modes.len() {
            mode
        } else {
            *rng.choice(&modes)
        };
        let cli_mode = if index < modes.len() {
            mode
        } else {
            *rng.choice(&modes)
        };
        let status = if index < modes.len() {
            Null
        } else {
            Value::String(soup(&mut rng, 5))
        };
        let models = if status == Null {
            None
        } else {
            Some(Array(vec![Value::object(vec![
                ("host", s("mac")),
                ("state", status.clone()),
            ])]))
        };
        cases.push(Array(vec![
            s(platform),
            mode.map_or(Null, s),
            api_mode.map_or(Null, s),
            cli_mode.map_or(Null, s),
            status,
        ]));
        let api = p::model_input("api", api_mode);
        let cli = p::model_input("cli", cli_mode);
        let peer = p::peer(platform, mode);
        expected.push(peer.clone());
        expected.push(input(api.clone()));
        expected.push(input(cli.clone()));
        expected.push(p::collect_inputs(api, cli, vec![peer]));
        let (rows, source) = p::callers(mode, models.as_ref());
        expected.push(Array(vec![rows, source]));
        let ((pipe, source), online) = p::router_fixture(&root.0, mode);
        expected.push(Array(vec![Array(vec![pipe, source]), online]));
        let (worker, source) = p::worker(mode, &root.0);
        expected.push(Array(vec![worker, source]));
        let (jobs, source) = p::jobs(mode);
        expected.push(Array(vec![jobs, source]));
        expected.push(p::activity_fixture(&root.0, mode));
    }
    expected.extend(p::matrix());
    let request = Array(vec![
        Array(clocks.into_iter().map(Float).collect()),
        Array(cases),
    ]);
    invariants::compare(
        expected,
        &l15::oracle(ORACLE, &json::dumps(&request, json::DUMPS_COMPACT)),
    );
}
