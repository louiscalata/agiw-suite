pub mod suite_oracle;
use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::suite_monitor::{self as suite, Exception, Outcome, Runtime};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};
use suite_oracle::{corpus, soup, Oracle};
use Value::{Array, Bool, Float, Null};

const SOURCE: &str = include_str!("suite_monitor.pyfragment");
const NOW: f64 = 1735689600.125;

// suite_monitor.py: def main(argv=None)
fn capture(result: Outcome<Value>) -> Value {
    match result {
        Ok(v) => Array(vec![s("ok"), v]),
        Err(e) => Array(vec![Value::string(e.code()), Value::string(e.message)]),
    }
}

// suite_monitor.py: def main(argv=None)
fn check(
    oracle: &mut Oracle,
    case: Vec<Value>,
    result: Outcome<Value>,
    stdout: impl Into<json::PyStr>,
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
    let data = json::loads_with_message(r#"{"lanes":[{"id":"x\udcff"}]}"#).unwrap();
    let output = suite::table(&data, NOW).unwrap();
    let answer = oracle.ask(&Array(vec![s("table"), data]));
    assert_eq!(Array(vec![capture(Ok(Null)), s(output), s("")]), answer);
    let path = oracle.home.join("config");
    for i in 0..cases {
        let stamp = timestamps[i % timestamps.len()].clone();
        let sample = Value::object(vec![(
            "list",
            Array(vec![
                Value::string(soup(&mut rng, 12)),
                s("1.2.3.4"),
                num(2),
            ]),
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
            capture(suite::iso(&stamp).map(Value::string)),
            suite::redact(&sample).unwrap(),
            Value::string(suite::human_duration(seconds as i128)),
            capture(suite::format_retry(&rate, NOW).map(Value::string)),
            suite::collector_errors(
                "example",
                &Exception {
                    class: "ValueError",
                    message: oracle.home.join("hidden").display().to_string(),
                },
                &oracle.home,
            ),
            suite::load_config_at(&path).unwrap(),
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
// suite_monitor.py: def _iso(now)
fn timezone_offsets() {
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, count) = corpus(64);
    let directed = [
        "+00:60",
        "-00:60",
        "+0060",
        "+00:00:60",
        "+00:60:60.5",
        "+23:59:59.999999",
        "-23:59:59",
        "+23:60",
        "-23:60",
        "+23:59:60",
        "+24",
        "-24:00",
        "+2399",
        "-25:00:00.000003",
        "+24::00",
        "+24:",
        "+999",
    ];
    let generated = (0..count).map(|_| {
        format!(
            "{}{:02}:{:02}:{:02}.{:06}",
            rng.choice(&["+", "-"]),
            rng.below(100),
            rng.below(100),
            rng.below(100),
            rng.below(1_000_000)
        )
    });
    let stamp = json::loads_with_message(r#""2025-01-01\ud80025:00:00Z""#).unwrap();
    check(
        &mut oracle,
        vec![s("iso"), stamp.clone()],
        suite::iso(&stamp).map(Value::string),
        "",
        "",
    );
    for zone in directed.into_iter().map(String::from).chain(generated) {
        let stamp = Value::string(format!("2025-01-01T00:00{zone}"));
        check(
            &mut oracle,
            vec![s("iso"), stamp.clone()],
            suite::iso(&stamp).map(Value::string),
            "",
            "",
        );
    }
}

#[test]
// suite_monitor.py: def _format_retry(rate)
fn retry_durations() {
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, count) = corpus(64);
    let directed = [
        Float(1e40),
        Float(-1e40),
        Float(f64::MAX),
        Float(59.999),
        Float(86399.999),
        Float(86400.9),
        Bool(true),
        Value::integer(9_007_199_254_745_999),
        Value::Integer(format!("1{}", "0".repeat(400))),
        Value::Integer(format!("-1{}", "0".repeat(400))),
    ];
    let generated = std::iter::repeat_with(|| f64::from_bits(rng.next_u64()))
        .filter(|n| n.is_finite())
        .take(count)
        .map(Float);
    for seconds in directed.into_iter().chain(generated) {
        let rate = Value::object(vec![("limited", Bool(true)), ("retry_after_s", seconds)]);
        check(
            &mut oracle,
            vec![s("retry"), rate.clone()],
            suite::format_retry(&rate, NOW).map(Value::string),
            "",
            "",
        );
    }
}

#[test]
fn rate_limit_without_retry_is_displayed() {
    let rate = Value::object(vec![
        ("limited", Bool(true)),
        ("retry_after_s", Null),
        ("used_percent", num(100)),
    ]);
    assert_eq!(suite::format_retry(&rate, NOW).unwrap(), "429");
}

#[test]
// suite_monitor.py: def _format_retry(rate)
fn used_percent_overflow() {
    let mut oracle = Oracle::new(SOURCE);
    let rate = Value::object(vec![(
        "used_percent",
        Value::Integer(format!("1{}", "0".repeat(400))),
    )]);
    check(
        &mut oracle,
        vec![s("retry"), rate.clone()],
        suite::format_retry(&rate, NOW).map(Value::string),
        "",
        "",
    );
}

#[test]
#[should_panic(expected = "AttributeError: 'list' object has no attribute 'get'")]
// suite_monitor.py: def _format_retry(rate)
fn retry_requires_mapping() {
    let mut oracle = Oracle::new(SOURCE);
    let rate = Array(vec![]);
    check(
        &mut oracle,
        vec![s("retry"), rate.clone()],
        Err(Exception {
            class: "AttributeError",
            message: "'list' object has no attribute 'get'".into(),
        }),
        "",
        "",
    );
    drop(oracle);
    let _ = suite::format_retry(&rate, NOW);
}

#[test]
// suite_monitor.py: def cached_suite()
fn cache_and_fallback() {
    use std::sync::Mutex;
    let mut oracle = Oracle::new(SOURCE);
    let counter = Arc::new(Mutex::new(0));
    let mut results = vec![];
    let cache = suite::Cache::default();
    let start = Instant::now();
    // The first collection outlasts the TTL. Poll at completion, then
    // 1.999 and 2 seconds later. Only misses consume a second clock tick.
    let ticks = Arc::new(Mutex::new(
        [10_000, 13_000, 13_000, 14_999, 15_000, 18_000].into_iter(),
    ));
    for _ in 0..4 {
        let ticks = ticks.clone();
        let counter = counter.clone();
        let mut current = cache
            .cached_suite(
                &oracle.home,
                move || start + Duration::from_millis(ticks.lock().unwrap().next().unwrap()),
                move || {
                    let mut counter = counter.lock().unwrap();
                    *counter += 1;
                    Ok(Value::object(vec![("n", num(*counter))]))
                },
            )
            .unwrap();
        results.push(current.clone());
        current.set("n", Null);
    }
    assert_eq!(ticks.lock().unwrap().next(), None);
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

#[test]
// suite_monitor.py: def cached_suite()
fn waiter_rejects_result_ready_just_after_its_deadline() {
    let root = std::path::Path::new("late-suite");
    let cache = suite::Cache::default();
    let start = Instant::now();
    // The waiter has its full budget before waiting and resumes 1 ms late.
    let mut ticks = [start, start, start + Duration::from_millis(6601)].into_iter();
    let result = cache.cached_suite_with_wait_clock(
        root,
        move || start,
        || Ok(s("published")),
        || ticks.next().unwrap(),
    );
    assert_eq!(
        result.unwrap_err(),
        Exception {
            class: "OSError",
            message: "collector failed".into(),
        }
    );
    let cached = cache
        .cached_suite(root, move || start, || panic!("unexpected retry"))
        .unwrap();
    assert_eq!(cached, s("published"));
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

// suite_monitor.py: def collect_suite(now=None, config=None)
fn collect_tiers(tiers: Vec<Value>, error: Option<Exception>) {
    let mut oracle = Oracle::new(SOURCE);
    let mut lanes = vec![];
    for (i, tier) in tiers.into_iter().enumerate() {
        let mut item = lane(&format!("custom-{i}"), Null);
        item.set("tier", tier);
        lanes.push(item);
    }
    let cfg = Value::object(vec![("routes_ledger", s("unused"))]);
    let case = vec![
        s("collect"),
        cfg.clone(),
        Array(lanes.clone()),
        Null,
        Null,
        Bool(false),
    ];
    let expected = oracle.ask(&Array(case));
    let home = oracle.home.clone();
    if let Some(e) = error {
        assert_eq!(expected, Array(vec![capture(Err(e)), s(""), s("")]));
        drop(oracle);
    }
    let empty: suite::Collector = Arc::new(|_, _| Ok((vec![], vec![], vec![])));
    let result = suite::collect_suite_with(
        NOW,
        &cfg,
        &home,
        |_, _| Ok(lanes),
        [empty.clone(), empty],
        Duration::from_secs(2),
    );
    assert_eq!(Array(vec![capture(result), s(""), s("")]), expected);
}

#[test]
#[should_panic(expected = "TypeError: '<' not supported between instances of 'int' and 'str'")]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn incomparable_tiers() {
    collect_tiers(
        vec![s("bad"), num(1)],
        Some(Exception {
            class: "TypeError",
            message: "'<' not supported between instances of 'int' and 'str'".into(),
        }),
    );
}

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn comparable_tiers() {
    collect_tiers(vec![s("z"), s("a"), s("a")], None);
    collect_tiers(vec![num(2), Bool(true), Float(0.5), num(1)], None);
    collect_tiers(vec![Array(vec![num(2)]), Array(vec![num(1)])], None);
    collect_tiers(
        vec![
            Value::integer(9_007_199_254_740_993),
            Float(9_007_199_254_740_992.0),
        ],
        None,
    );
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
    for i in 0..=cases {
        let label = if i == cases {
            json::loads_with_message(r#""\ud800\ud7ff (Only if needed) \udbfe\udc00""#).unwrap()
        } else {
            s(" a (Only if needed) b ")
        };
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
            ("tier_labels", Array(vec![s("t"), Null, s("p"), label])),
        ]);
        let cfg = Value::object(vec![
            ("routes_ledger", s(path.to_str().unwrap())),
            ("pipeline", pipeline),
        ]);
        let lanes = vec![
            lane("mini-ollama", Value::string(soup(&mut rng, 6))),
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
        Array(args.iter().cloned().map(Value::string).collect()),
        data.clone(),
        Bool(fail),
    ]));
    let result = suite::main_with(
        &args,
        &mut Runtime {
            paths: &|| Ok((oracle.home.clone(), cfg.clone())),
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
                Value::string(text)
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
        Value::string(String::from_utf8(out).unwrap()),
        Value::string(String::from_utf8(err).unwrap()),
    ]);
    assert_eq!(actual, expected, "{args:?}");
}

// suite_monitor.py: def main(argv=None)
fn cli_error(oracle: &mut Oracle, op: &str, line: &str) {
    let args: Vec<_> = line.split_whitespace().map(String::from).collect();
    let (mut out, mut err) = (vec![], vec![]);
    let result = suite::main_with(
        &args,
        &mut Runtime {
            paths: &|| {
                if op == "no_home" {
                    Err(Exception {
                        class: "RuntimeError",
                        message: "Could not determine home directory.".into(),
                    })
                } else {
                    Ok((oracle.home.clone(), oracle.home.join("config")))
                }
            },
            columns: Some("80"),
            prog: "suite_monitor.py",
            clock: &|| NOW,
            collect: &mut || {
                Err(Exception {
                    class: "ValueError",
                    message: "unavailable".into(),
                })
            },
            sleep: &mut |_| panic!("unexpected sleep"),
            stdout: &mut out,
            stderr: &mut err,
        },
    );
    check(
        oracle,
        std::iter::once(s(op)).chain(args.iter().map(s)).collect(),
        result.map(|n| num(n.into())),
        std::str::from_utf8(&out).unwrap(),
        std::str::from_utf8(&err).unwrap(),
    );
}

#[test]
// suite_monitor.py: def main(argv=None)
fn missing_home_after_parsing() {
    let mut oracle = Oracle::new(SOURCE);
    command(&mut oracle, vec!["--help".into()], false);
    for line in [
        "--help",
        "record --lane mythos",
        "record --lane bad",
        "record --lane mythos --stderr-file missing",
        "route --task t --lane bad",
        "route --task t --lane nisi",
    ] {
        cli_error(&mut oracle, "no_home", line);
    }
}

#[test]
// suite_monitor.py: def main(argv=None)
fn watch_sleep_overflow() {
    let mut oracle = Oracle::new(SOURCE);
    for interval in ["0", "1e20", "inf"] {
        cli_error(&mut oracle, "watch", &format!("--watch {interval}"));
    }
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

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn occupied_collector_slots() {
    for occupied in [Some(0), Some(1), None] {
        let mut oracle = Oracle::new(SOURCE);
        let mut case = vec![s("occupied")];
        let empty: suite::Collector = Arc::new(|_, _| Ok((vec![], vec![], vec![])));
        let collect = |collectors, timeout| {
            suite::collect_suite_with(
                NOW,
                &Value::Object(vec![]),
                &oracle.home,
                |_, _| Ok(vec![]),
                collectors,
                timeout,
            )
        };
        let (release, wait) = std::sync::mpsc::channel::<()>();
        if let Some(index) = occupied {
            case.push(num(index));
            let wait = std::sync::Mutex::new(wait);
            let mut first = [empty.clone(), empty.clone()];
            first[index] = Arc::new(move |_, _| {
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok((vec![], vec![], vec![]))
            });
            collect(first, Duration::from_millis(250)).unwrap();
        }
        let result = collect([empty.clone(), empty], Duration::from_secs(2));
        drop(release);
        check(&mut oracle, case, result, "", "");
    }
}

#[test]
// suite_monitor.py: def main(argv=None)
fn surrogate_home_on_route_failure() {
    use agiw_orchestrator_mcp::python_str::{fsdecode, fsencode};
    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, cases) = corpus(32);
    let config = oracle.home.join("config");
    let ledger = Value::object(vec![(
        "routes_ledger",
        Value::string(fsdecode(oracle.home.as_os_str())),
    )]);
    fs::write(&config, json::dumps(&ledger, json::DUMPS_COMPACT)).unwrap();
    let args = ["route", "--lane", "nisi", "--task", "test"].map(String::from);
    for i in 0..cases + 2 {
        let mut home = fsdecode(oracle.home.as_os_str()) + "/home-";
        home.push_codepoint(match i {
            0 => 0xdc80,
            1 => 0xdcff,
            _ => 0xdc80 + rng.below(128) as u32,
        });
        let path = std::path::PathBuf::from(fsencode(&home).unwrap());
        let error = suite::collector_errors(
            "nisi",
            &Exception {
                class: "ValueError",
                message: "invalid".into(),
            },
            &path,
        );
        let (mut out, mut err) = (vec![], vec![]);
        let result = suite::main_with(
            &args,
            &mut Runtime {
                paths: &|| Ok((path.clone(), config.clone())),
                columns: Some("80"),
                prog: "suite_monitor.py",
                clock: &|| NOW,
                collect: &mut || unreachable!(),
                sleep: &mut |_| unreachable!(),
                stdout: &mut out,
                stderr: &mut err,
            },
        );
        check(
            &mut oracle,
            vec![
                s("surrogate_home"),
                Value::string(home),
                Array(args.iter().map(Value::string).collect()),
            ],
            Ok(Array(vec![error, capture(result.map(|n| num(n.into())))])),
            std::str::from_utf8(&out).unwrap(),
            std::str::from_utf8(&err).unwrap(),
        );
    }
}

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn surrogate_route_paths_and_labels() {
    use agiw_orchestrator_mcp::eci_fast_check::values::{array, get};
    use agiw_orchestrator_mcp::python_str::fsencode;

    let mut oracle = Oracle::new(SOURCE);
    let (mut rng, cases) = corpus(32);
    let root = agiw_orchestrator_mcp::python_str::fsdecode(oracle.home.as_os_str());
    let empty = Array(vec![]);
    let batch = Array(vec![empty.clone(); 3]);
    for i in 0..cases + 2 {
        let mut name = json::PyStr::from("task-");
        name.push_codepoint(match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let row = Value::object(vec![
            ("lane", s("nisi")),
            ("task", s(&name)),
            ("outcome", s(&name)),
            ("at", s(&name)),
        ]);
        fs::write(
            oracle.home.join("routes"),
            json::dumps(&row, json::DUMPS_COMPACT),
        )
        .unwrap();
        for (home, ledger) in [
            (root.clone(), name.clone()),
            (root.clone() + "/" + &name, "routes".into()),
            (root.clone(), "routes".into()),
        ] {
            let unencodable = fsencode(&home).is_err() || fsencode(&ledger).is_err();
            let cfg = Value::object(vec![
                ("home", s(home)),
                ("routes_ledger", s(ledger)),
                (
                    "pipeline",
                    Value::object(vec![(
                        "order",
                        Array(vec![Array(vec![s(&name), s("other")])]),
                    )]),
                ),
            ]);
            let lanes = vec![
                Value::object(vec![("id", s("other"))]),
                Value::object(vec![("id", s(&name))]),
            ];
            let case = vec![
                s("collect"),
                cfg.clone(),
                Array(lanes.clone()),
                batch.clone(),
                batch.clone(),
                Bool(false),
            ];
            let result = suite::collect_suite_with(
                NOW,
                &cfg,
                &oracle.home,
                |_, _| Ok(lanes),
                [
                    Arc::new(|_, _| Ok((vec![], vec![], vec![]))),
                    Arc::new(|_, _| Ok((vec![], vec![], vec![]))),
                ],
                Duration::from_secs(2),
            );
            if unencodable {
                let snapshot = result.as_ref().unwrap();
                assert_eq!(array(get(snapshot, "lanes")).len(), 2);
                let errors = array(get(snapshot, "errors"));
                assert_eq!(errors.len(), 1);
                assert_eq!(get(&errors[0], "lane"), &s("routes"));
                assert_eq!(
                    get(&errors[0], "error"),
                    &s("UnicodeEncodeError: cannot encode route ledger path")
                );
            }
            check(&mut oracle, case, result, "", "");
        }
    }
}

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn repeated_timeouts_bound_workers() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let mut oracle = Oracle::new(SOURCE);
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let blocked: suite::Collector = {
        let calls = calls.clone();
        let release = release.clone();
        Arc::new(move |_, _| {
            calls.fetch_add(1, SeqCst);
            let end = Instant::now() + Duration::from_secs(5);
            while !release.load(SeqCst) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok((vec![], vec![], vec![]))
        })
    };
    let mut results = vec![];
    for _ in 0..3 {
        let report = suite::collect_suite_with(
            NOW,
            &Value::Object(vec![]),
            &oracle.home,
            |_, _| Ok(vec![]),
            [blocked.clone(), blocked.clone()],
            Duration::from_millis(100),
        )
        .unwrap();
        results.push(Array(vec![
            report.get("lanes").unwrap().clone(),
            report.get("errors").unwrap().clone(),
            num(calls.load(SeqCst)),
        ]));
    }
    release.store(true, SeqCst);
    check(
        &mut oracle,
        vec![s("repeat_timeout")],
        Ok(Array(results)),
        "",
        "",
    );
    assert_eq!(calls.load(SeqCst), 2);
}

#[test]
fn monitor_bounds_ledger_rows_and_errors() {
    use agiw_orchestrator_mcp::eci_fast_check::values::{array, get};
    let oracle = Oracle::new(SOURCE);
    let cfg = Value::object(vec![("routes_ledger", s("routes"))]);
    let row = |task: &str| format!(r#"{{"at":"99","lane":"jev","task":"{task}","outcome":"ok"}}"#);
    let ledger = format!(
        "{}{}\n{}",
        "{}\n".repeat(100),
        row(&"x".repeat(65536)),
        row("last")
    );
    fs::write(oracle.home.join("routes"), ledger).unwrap();
    let c: suite::Collector = Arc::new(|_, _| Ok(Default::default()));
    let result = suite::collect_suite_with(
        NOW,
        &cfg,
        &oracle.home,
        |_, _| Ok(vec![]),
        [c.clone(), c],
        Duration::from_secs(2),
    )
    .unwrap();
    let errors = array(get(&result, "errors"));
    assert_eq!(errors.len(), 1);
    assert_eq!(get(&errors[0], "count"), &num(101));
    let routes = array(get(get(&result, "pipeline"), "routes"));
    assert_eq!(routes.len(), 1);
    assert_eq!(get(&routes[0], "task"), &s("last"));
}

#[test]
// suite_monitor.py: def collect_suite(now=None, config=None)
fn cancelled_collector_releases_its_slot() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let cooperative: suite::Collector = {
        let calls = Arc::clone(&calls);
        Arc::new(move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            while !agiw_orchestrator_mcp::suite_lanes_frontier::collect_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok((vec![], vec![], vec![]))
        })
    };
    let oracle = suite_oracle::Oracle::new(SOURCE);
    let home = oracle.home.clone();
    let first = suite::collect_suite_with(
        NOW,
        &Value::Object(vec![]),
        &home,
        |_, _| Ok(vec![]),
        [cooperative.clone(), cooperative.clone()],
        Duration::from_millis(40),
    )
    .unwrap();
    assert!(matches!(first.get("errors"), Some(Array(errors)) if errors.len() >= 2));
    let started = Instant::now();
    while calls.load(Ordering::SeqCst) < 2 && started.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(calls.load(Ordering::SeqCst), before);
    suite::collect_suite_with(
        NOW,
        &Value::Object(vec![]),
        &home,
        |_, _| Ok(vec![]),
        [cooperative.clone(), cooperative],
        Duration::from_millis(40),
    )
    .unwrap();
    assert!(calls.load(Ordering::SeqCst) > before);
}
