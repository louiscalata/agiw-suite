pub mod suite_oracle;
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::suite_monitor::{self as suite, Exception, Outcome, Runtime};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null, String as Text};

const SOURCE: &str = include_str!("suite_monitor.pyfragment");
const NOW: f64 = 1735689600.125;

// suite_monitor.py: def main(argv=None)
fn capture(result: Outcome<Value>) -> Value {
    match result {
        Ok(v) => Array(vec![s("ok"), v]),
        Err(e) => Array(vec![Text(e.code()), Text(e.message)]),
    }
}

// suite_monitor.py: def main(argv=None)
fn check(
    oracle: &mut Oracle,
    case: Vec<Value>,
    result: Outcome<Value>,
    stdout: &str,
    stderr: &str,
) {
    let case = Array(case);
    let expected = oracle.ask(&case);
    assert_eq!(
        Array(vec![capture(result), s(stdout), s(stderr)]),
        expected,
        "{case:?}"
    );
}

#[test]
// suite_monitor.py: def _iso(now)
fn helpers() {
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, cases) = corpus(128);
    let timestamps = [
        s("2025-01-01"),
        s("2025-02-01T00:05:06.08123+05:30"),
        s("bogus"),
        s("0000-01-01"),
        s("2001-02-29"),
        s("2027-13-01"),
        s("2025-10-10T24:00"),
        s("2026-01-31T22:60:01"),
        s("2023-10-02T05:15:60Z"),
        Value::Integer("1".repeat(360)),
        Float(1e18),
        Float(-0.0000006),
        Float(0.9999999),
        Bool(true),
        Null,
        s("2026-12-22T15:01:04Z"),
    ];
    let path = oracle.home.join("config");
    for i in 0..cases {
        let stamp = timestamps[i % timestamps.len()].clone();
        let sample = Value::object(vec![(
            "list",
            Array(vec![Text(soup(&mut rng, 12)), s("1.2.3.4"), num(2)]),
        )]);
        fs::write(&path, *rng.choice(&["invalid", "{}", "[]", "{\"a\":true}"])).unwrap();
        let seconds = rng.below(200000);
        let rate = Value::object(vec![
            ("limited", Bool(i % 3 == 0)),
            ("retry_after_s", num(seconds)),
            (
                "used_percent",
                Float(*rng.choice(&[0.0, -0.0, 1.234567, 1e-6, 1e6, 8.1, 4.56789])),
            ),
            ("resets_at", Float(NOW + seconds as f64)),
        ]);
        let result = Array(vec![
            capture(suite::iso(&stamp).map(Text)),
            suite::redact(&sample),
            Text(suite::human_duration(seconds as i128)),
            capture(suite::format_retry(&rate, NOW).map(Text)),
            suite::collector_errors(
                "example",
                &Exception {
                    class: "ValueError",
                    message: oracle.home.join("hidden").display().to_string(),
                },
                &oracle.home,
            ),
            suite::load_config_at(&path),
        ]);
        check(
            &mut oracle,
            vec![s("helpers"), stamp, sample, num(seconds), rate],
            Ok(result),
            "",
            "",
        );
    }
}

#[test]
// suite_monitor.py: def cached_suite()
fn cache_and_fallback() {
    let mut oracle = Oracle::new(SOURCE);
    let mut counter = 0;
    let mut results = vec![];
    let cache = suite::Cache::default();
    let start = Instant::now();
    for ms in [0, 1999, 2000] {
        let mut current = cache
            .cached_suite(
                || start + Duration::from_millis(ms),
                || {
                    counter += 1;
                    Ok(Value::object(vec![("n", num(counter))]))
                },
            )
            .unwrap();
        results.push(current.clone());
        current.set("n", Null);
    }
    check(&mut oracle, vec![s("cache")], Ok(Array(results)), "", "");
    let (a, b, c) = suite::missing(NOW, &Null).unwrap();
    check(
        &mut oracle,
        vec![s("missing")],
        Ok(Array(vec![Array(a), Array(b), Array(c)])),
        "",
        "",
    );
}

// suite_monitor.py: def collect_suite(now=None, config=None)
fn lane(id: &str, reason: Value) -> Value {
    Value::object(vec![
        ("id", s(id)),
        ("tier", num(55)),
        ("reason", reason),
        ("usage", Value::object(vec![("used_percent", Float(72.4))])),
        (
            "metrics",
            Value::object(vec![
                ("tok_s", Float(3.5)),
                ("slots_total", num(3)),
                ("slots_busy", num(1)),
            ]),
        ),
    ])
}

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn aggregation() {
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, cases) = corpus(64);
    let path = oracle.home.join("routes");
    let mut ledger = vec![0xff, b'\n', b'{', b'}', b'\n'];
    for i in 0..53 {
        ledger.extend(
            format!(
                "{{\"lane\":\"nisi\",\"task\":\"local\",\"outcome\":\"ok\",\"at\":\"{i:02}\"}}\n"
            )
            .bytes(),
        );
    }
    fs::write(&path, &ledger).unwrap();
    for i in 0..cases {
        let pipeline = Value::object(vec![
            (
                "order",
                rng.choice(&[
                    Null,
                    Array(vec![num(1)]),
                    Array(vec![Array(vec![s("astra"), s("nisi"), s("jev")])]),
                ])
                .clone(),
            ),
            (
                "tier_labels",
                Array(vec![s("t"), Null, s("p"), s(" a (Only if needed) b ")]),
            ),
        ]);
        let cfg = Value::object(vec![
            ("routes_ledger", s(path.to_str().unwrap())),
            ("pipeline", pipeline),
        ]);
        let lanes = vec![
            lane("mini-ollama", Text(soup(&mut rng, 6))),
            lane("jev", Null),
        ];
        let first = vec![lane("nisi", s("ready"))];
        let second = vec![lane("astra", s("test"))];
        let routes = vec![Value::object(vec![("at", s("99"))])];
        let fail = i % 3 == 0;
        let case = vec![
            s("collect"),
            cfg.clone(),
            Array(lanes.clone()),
            Array(vec![Array(first.clone()), Array(vec![]), Array(vec![])]),
            Array(vec![
                Array(second.clone()),
                Array(routes.clone()),
                Array(vec![]),
            ]),
            Bool(fail),
        ];
        let message = oracle.home.join("invalid").display().to_string();
        let result = suite::collect_suite_with(
            NOW,
            &cfg,
            &oracle.home,
            |_, _| Ok(lanes),
            [
                Arc::new(move |_, _| {
                    if fail {
                        Err(Exception {
                            class: "ValueError",
                            message: message.clone(),
                        })
                    } else {
                        Ok((first.clone(), vec![], vec![]))
                    }
                }),
                Arc::new(move |_, _| Ok((second.clone(), routes.clone(), vec![]))),
            ],
            Duration::from_secs(2),
        );
        check(&mut oracle, case, result.clone(), "", "");
        let data = result.unwrap();
        let output = suite::table(&data, NOW).unwrap();
        check(&mut oracle, vec![s("table"), data], Ok(Null), &output, "");
    }
}

// suite_monitor.py: def main(argv=None)
fn command(oracle: &mut Oracle, args: Vec<String>, fail: bool) {
    let data = Value::object(vec![("lanes", Array(vec![lane("nisi", s("test"))]))]);
    let cfg = oracle.home.join("config");
    let mut trace = Vec::new();
    let (mut out, mut err) = (vec![], vec![]);
    let mut failed = !fail;
    let expected = oracle.ask(&Array(vec![
        s("main"),
        Array(args.iter().cloned().map(Text).collect()),
        data.clone(),
        Bool(fail),
    ]));
    let result = suite::main_with(
        &args,
        &mut Runtime {
            home: &oracle.home,
            config_path: &cfg,
            columns: Some("80"),
            prog: "suite_monitor.py",
            clock: &|| NOW,
            collect: &mut || {
                if failed {
                    Ok(data.clone())
                } else {
                    failed = true;
                    Err(Exception {
                        class: "ValueError",
                        message: "unavailable".into(),
                    })
                }
            },
            sleep: &mut |n| trace.push(Float(n)),
            stdout: &mut out,
            stderr: &mut err,
        },
    );
    let rows = Array(
        ["routes", "record"]
            .iter()
            .map(|file| {
                let path = oracle.home.join(file);
                if !path.is_file() {
                    return Null;
                }
                let text = fs::read_to_string(&path).unwrap();
                fs::remove_file(path).unwrap();
                Text(text)
            })
            .collect(),
    );
    let answer = Array(vec![
        capture(result.map(|n| num(n.into()))),
        rows,
        Array(trace),
    ]);
    let actual = Array(vec![
        capture(Ok(answer)),
        Text(String::from_utf8(out).unwrap()),
        Text(String::from_utf8(err).unwrap()),
    ]);
    assert_eq!(actual, expected, "{args:?}");
}

#[test]
// suite_monitor.py: def main(argv=None)
fn cli() {
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, cases) = corpus(96);
    let cfg = oracle.home.join("config");
    fs::write(
        &cfg,
        r#"{"routes_ledger":"routes","ledgers":{"astra":"record"}}"#,
    )
    .unwrap();
    for line in [
        "",
        "--json",
        "--once",
        "--help",
        "route -h",
        "record --help",
        "--bad",
        "route --task t",
        "route --task t --lane bad",
        "route --task t --lane jev --from bad",
        "route --lane nisi --task t --outcome success --from jev",
        "record --lane bad",
        "record --lane astra --duration nan",
        "record --lane astra --exit-code invalid",
        "record --lane astra --duration 1.25 --task task",
        "--watch invalid",
        "--once --watch -1",
    ] {
        command(
            &mut oracle,
            line.split_whitespace().map(String::from).collect(),
            line == "--once --watch -1",
        );
    }
    let stderr = oracle.home.join("stderr");
    for i in 0..cases {
        let fixture = rng.choice(&[
            "429 retry after 2.4s",
            "14291 Retry-After: 91",
            "RESOURCE_EXHAUSTED",
            "429 \"retryDelay\" : \"3s\"",
            "retry after 9 s Retry-After:4",
            "empty",
        ]);
        fs::write(&stderr, format!("{fixture} {}", soup(&mut rng, 4))).unwrap();
        let args = if i % 3 == 0 {
            vec![
                "route".into(),
                "--lane".into(),
                "nisi".into(),
                format!("--task={}", soup(&mut rng, 12)),
            ]
        } else {
            vec![
                "record".into(),
                "--lane".into(),
                "astra".into(),
                "--exit-code".into(),
                rng.choice(&[0, 1, 5, -1]).to_string(),
                "--stderr-file".into(),
                stderr.display().to_string(),
                format!("--model={}", soup(&mut rng, 7)),
            ]
        };
        command(&mut oracle, args, false);
    }
    fs::remove_file(stderr).unwrap();
    let missing = oracle.home.join("missing").display().to_string();
    command(
        &mut oracle,
        vec![
            "record".into(),
            "--lane".into(),
            "astra".into(),
            "--stderr-file".into(),
            missing,
        ],
        false,
    );
    fs::write(
        &cfg,
        r#"{"routes_ledger":"config/path","ledgers":{"astra":"config/path"}}"#,
    )
    .unwrap();
    for line in ["route --lane nisi --task t", "record --lane astra"] {
        command(
            &mut oracle,
            line.split_whitespace().map(String::from).collect(),
            false,
        );
    }
    for cfg_text in [
        r#"{"routes_ledger":null,"ledgers":{"astra":true}}"#,
        r#"{"routes_ledger":".","ledgers":{"astra":"."}}"#,
        r#"{"home":true,"routes_ledger":"relative","ledgers":{"astra":"record"}}"#,
    ] {
        fs::write(&cfg, cfg_text).unwrap();
        for line in ["route --lane nisi --task t", "record --lane astra"] {
            command(
                &mut oracle,
                line.split_whitespace().map(String::from).collect(),
                false,
            );
        }
    }
}

#[test]
// suite_monitor.py: def run_collector(index, collector)
fn timeout() {
    let mut oracle = Oracle::new(SOURCE);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let lock = barrier.clone();
    let blocked: suite::Collector = Arc::new(move |_, _| {
        lock.wait();
        Ok((vec![], vec![], vec![]))
    });
    let result = suite::collect_suite_with(
        NOW,
        &Value::Object(vec![]),
        &oracle.home,
        |_, _| Ok(vec![]),
        [blocked.clone(), blocked],
        Duration::ZERO,
    );
    barrier.wait();
    check(&mut oracle, vec![s("timeout")], result, "", "");
}
