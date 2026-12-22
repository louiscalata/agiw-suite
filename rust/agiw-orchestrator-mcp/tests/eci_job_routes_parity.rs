mod eci_job_support;
mod fuzz_support;

use agiw_orchestrator_mcp::civil_time::from_unix_seconds;
use agiw_orchestrator_mcp::eci_fast_check::values::{array, at, num, s, text};
use agiw_orchestrator_mcp::eci_job_routes::{
    self as routes, ReadOnlyRoutes, PREVIEW_PATH, STATUS_PATH,
};
use agiw_orchestrator_mcp::eci_jobs::{Engine, EngineOptions, Policy, Refused};
use agiw_orchestrator_mcp::json::{
    self, Value,
    Value::{Array, Bool, Null},
};
use eci_job_support::{oracle, Temp};
use fuzz_support::{soup, XorShift64Star};
use std::fs;
use std::sync::Arc;

const SCRIPT: &str = include_str!("eci_job_routes.pyfragment");
const SEED_QUERY: &str = "submission_id=check-01&target=registry%3Afixture%3Afast&model_id=synthetic%2Fsmall&sample_set=screen&count=1";

// eci_job_routes.py: def request_from_query(query)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |s| s.parse().unwrap());
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(100, |s| s.parse().unwrap());
    (XorShift64Star::new(seed), count)
}

// eci_job_routes.py: def _bad_query()
fn refused(error: Refused) -> Value {
    Array(vec![s(error.wire_code()), s(error.message), s(error.code)])
}

// eci_job_routes.py: def request_from_query(query)
fn fuzz_query(rng: &mut XorShift64Star) -> String {
    let mut fields = Vec::new();
    for _ in 0..=rng.below(4) {
        let name = rng.choice(&[
            "submission_id",
            "model_id",
            "target",
            "sample_set",
            "wall_budget_s",
            "count",
            "max_tokens",
            "request_timeout_s",
            "disable_thinking",
            "facts.quantization",
            "facts.cpu",
            "facts.memory_bytes",
            "facts.file_size_bytes",
            "%63ount",
            "other",
        ]);
        let value = match rng.below(4) {
            0 => rng.below(100_000).to_string(),
            1 => soup(rng, 5),
            _ => (*rng.choice(&[
                "",
                "0",
                "00",
                "true",
                "false",
                "a%2Bb",
                "foo=bar",
                "%f0%9F%98%80",
                "%C3",
                "%FF",
                "x%0+",
                "A+B",
                "%26",
                "%3D",
            ]))
            .to_owned(),
        };
        fields.push(format!("{name}={value}"));
    }
    fields.join("&")
}

#[test]
// eci_job_routes.py: def request_from_query(query)
fn shaping_and_refusals_match_python() {
    let (mut rng, count) = corpus();
    let mut cases = vec![Array(vec![s("bad"), Null]), Array(vec![s("invalid"), Null])];
    let integers: [&str; 16] = [
        "0",
        "00",
        "01",
        "1",
        "9999999999",
        "10000000000",
        "+1",
        "-1",
        " 0",
        "1 ",
        "1.0",
        "1e3",
        "４",
        "1\n",
        "",
        "0x1",
    ];
    let queries: [Value; 33] = [
        Null, Bool(true), num(1), s(""), s("count"), s("model_id="), s("=foo"), s("count=0&"), s("&count=1"),
        s("count=1&%63ount=2"), s("%6dodel_id=a+b%2bc"), s("model_id=é%C3%A9"),
        s("sample_set=foo%2"), s("target=foo%FF"), s("facts.cpu=x&facts.%63pu=y"),
        s("facts.machine_label=a&facts.gpu=GPU&facts.runtime_build_id=release&facts.model_sha256=00"),
        s("facts.file_size_bytes=4&facts.available_memory_bytes=0&facts.memory_bytes=9999999999"),
        s("facts.model_label=abc&facts.quantization=Q4_K_M&facts.cpu=CPU"),
        s("facts.file_size_bytes=4.0"), s("facts.bad=0"), s("facts="), s("disable_thinking=false"),
        s("disable_thinking=True"), s("disable_thinking=true"), s("count=０"), s("model_id=%gg%20=hi"),
        s("request_timeout_s=99&max_tokens=16384&count=7&wall_budget_s=0.05"),
        s(SEED_QUERY), s("submission_id=one%26two%3Dthree"), s("model_id=%00"),
        s(format!("target={}", "é".repeat(4089))), s(format!("target={}", "é".repeat(4090))),
        json::loads_with_message(&format!(r#""target={}""#, r"\ud800".repeat(4089))).unwrap(),
    ];
    cases.extend(
        integers
            .into_iter()
            .map(|v| Array(vec![s("integer"), s(v)])),
    );
    cases.extend(queries.into_iter().map(|v| Array(vec![s("query"), v])));
    for i in 0..count {
        let digits = match i % 3 {
            0 => rng.below(10_000_000_000).to_string(),
            1 => format!("0{}", rng.below(100_000)),
            _ => soup(&mut rng, 4),
        };
        cases.push(Array(vec![s("integer"), s(&digits)]));
        cases.push(Array(vec![s("query"), s(fuzz_query(&mut rng))]));
    }
    for (input, expected) in cases.iter().zip(oracle(SCRIPT, &cases)) {
        let case = array(input);
        let actual = match text(&case[0]) {
            "bad" => refused(routes::bad_query()),
            "integer" => routes::integer(text(&case[1])).unwrap_or_else(refused),
            "query" => routes::request_from_query(&case[1]).unwrap_or_else(refused),
            "invalid" => {
                let error = ReadOnlyRoutes::new(None).err().unwrap();
                Array(vec![s(error.code()), s(&error.message), Null])
            }
            _ => unreachable!(),
        };
        assert_eq!(actual, expected, "{case:?}");
    }
}

// eci_job_routes.py: def __call__(self, path, query)
fn calls() -> Vec<Value> {
    let unknown = format!("/api/eci-jobs/jobs/{}", "0".repeat(32));
    let mut requests = Vec::new();
    for blocked in [false, true] {
        for path in [STATUS_PATH, "known", &unknown, PREVIEW_PATH] {
            requests.push(Array(vec![Bool(blocked), s(path), s(SEED_QUERY)]));
        }
    }
    for path in [
        s("/"),
        s("/api/eci-jobs/submit"),
        s("/api/eci-jobs/jobs/"),
        s(&unknown[..unknown.len() - 1]),
        s(format!("{unknown}/")),
        s(format!("/api/eci-jobs/jobs/{}", "A".repeat(32))),
        Null,
        num(1),
    ] {
        requests.push(Array(vec![Bool(false), path, s("")]));
    }
    for value in [
        Null,
        s(""),
        s("count=4"),
        s("count=0&count=0"),
        s(format!("{SEED_QUERY}&wall_budget_s=121")),
        s(format!("{SEED_QUERY}&max_tokens=32768")),
        s(format!(
            "{SEED_QUERY}&disable_thinking=true&facts.cpu=Mock+CPU"
        )),
        s(SEED_QUERY.replace("fast", "absent")),
    ] {
        requests.push(Array(vec![Bool(false), s(PREVIEW_PATH), value]));
    }
    assert_eq!(requests.len(), 24);
    for path in [
        r#""/api/eci-jobs/preview\ud800""#,
        r#""/api/eci-jobs/jobs/0123456789abcdef0123456789abcde\udcff""#,
    ] {
        requests.push(Array(vec![
            Bool(false),
            json::loads_with_message(path).unwrap(),
            s(SEED_QUERY),
        ]));
    }
    let (mut rng, count) = corpus();
    for i in 0..count {
        let query = fuzz_query(&mut rng);
        let (path, value) = match i % 3 {
            0 => (s(PREVIEW_PATH), s(&query)),
            1 => (s(PREVIEW_PATH), s(format!("{SEED_QUERY}&{query}"))),
            _ => (
                s(format!("/api/eci-jobs/jobs/{}", soup(&mut rng, 3))),
                s(&query),
            ),
        };
        requests.push(Array(vec![Bool(rng.below(4) == 0), path, value]));
    }
    for _ in 0..count {
        let point = 0xd800 + rng.below(2048);
        let path = json::loads_with_message(&format!(r#""/api/eci-jobs/\u{point:04x}""#)).unwrap();
        requests.push(Array(vec![Bool(false), path, s(SEED_QUERY)]));
    }
    requests
}

#[test]
// eci_job_routes.py: def __call__(self, path, query)
fn real_engine_reads_match_python() {
    let dir = Temp::new();
    let samples = dir.0.join("samples.json");
    let lane = Value::object(vec![
        ("id", s("registry:fixture:fast")),
        ("base", s("http://127.0.0.1:25017")),
        ("contextTokens", num(16384)),
    ]);
    let row = Value::object(vec![
        ("id", s("1")),
        ("question", s("synthetic")),
        ("answer", s("A")),
    ]);
    let dataset = Value::object(vec![(
        "arc",
        Value::object(vec![("items", Array(vec![row])), ("revision", Null)]),
    )]);
    fs::write(&samples, json::dumps(&dataset, json::DUMPS_COMPACT)).unwrap();
    let requests = calls();
    let batch = Value::object(vec![
        ("lane", lane.clone()),
        ("samples", dataset),
        ("seed", s(SEED_QUERY)),
        ("calls", Array(requests.clone())),
    ]);
    let expected = oracle(SCRIPT, &[Array(vec![s("batch"), batch])])
        .pop()
        .unwrap();
    let policy = Policy::new(&Array(vec![at(&lane, "id").clone()]), &s("120"), &s("60")).unwrap();
    let options = EngineOptions {
        policy: Policy {
            gate: Arc::new(|| Ok(true)),
            ..policy
        },
        targets: Some(Arc::new(move || Ok(Array(vec![lane.clone()])))),
        sample_sets: Value::object(vec![("screen", Array(vec![s(samples.to_str().unwrap())]))]),
        runner: Some(Arc::new(|_, _, _| unreachable!())),
        sink: Some(Arc::new(|_| unreachable!())),
        now: Arc::new(|| from_unix_seconds(0)),
        ..EngineOptions::default()
    };
    let engine = Engine::new(&dir.0, options).unwrap();
    let other = Engine::new(&dir.0, EngineOptions::default()).unwrap();
    let request = routes::request_from_query(&s(SEED_QUERY)).unwrap();
    let preview = engine.preview(&request).unwrap();
    let review = Value::object(vec![
        ("reviewed", Bool(true)),
        ("review_sha256", at(&preview, "review_sha256").clone()),
    ]);
    let job = engine.submit(&request, &review).unwrap();
    let known = s(format!("/api/eci-jobs/jobs/{}", text(at(&job, "job_id"))));
    let first = ReadOnlyRoutes::new(engine).unwrap();
    let second = ReadOnlyRoutes::new(other).unwrap();
    let journal = dir.0.join("jobs.jsonl");
    let before = fs::read(&journal).unwrap();
    assert_eq!(requests.len(), array(&expected).len());
    for (call, want) in requests.iter().zip(array(&expected)) {
        let args = array(call);
        let routes = if args[0].truthy() { &second } else { &first };
        let path = if args[1] == s("known") {
            &known
        } else {
            &args[1]
        };
        let (code, body) = routes.call(path, &args[2]).unwrap();
        let actual = Array(vec![num(usize::from(code)), body]);
        assert_eq!(
            json::dumps(&actual, json::DUMPS_COMPACT_SORTED),
            json::dumps(want, json::DUMPS_COMPACT_SORTED),
            "{call:?}"
        );
    }
    assert_eq!(fs::read(journal).unwrap(), before);
}
