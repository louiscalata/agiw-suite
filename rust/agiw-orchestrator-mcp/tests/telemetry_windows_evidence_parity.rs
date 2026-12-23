pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, count, get, num, s};
use agiw_orchestrator_mcp::inference_stats::StatsError;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null, Object},
};
use agiw_orchestrator_mcp::mem_guard_common::number;
use agiw_orchestrator_mcp::python_str::repr;
use agiw_orchestrator_mcp::telemetry_windows_evidence::{self as evidence, Classified};
use suite_oracle::{corpus, fuzz_support::sweep_seed, soup, Oracle, XorShift64Star};

const NOW: f64 = 1024.125;

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn capture(result: Result<Value, StatsError>) -> Value {
    match result {
        Ok(value) => Array(vec![value]),
        Err(error) => {
            let message = match &error {
                StatsError::KeyError(key) => repr(key),
                StatsError::UnexpectedKeyword(msg) => return Array(vec![s(error.code()), s(msg)]),
                StatsError::TypeError(msg)
                | StatsError::AttributeError(msg)
                | StatsError::ValueError(msg) => msg.clone(),
                StatsError::OverflowError => panic!("unexpected overflow"),
            };
            Array(vec![s(error.code()), s(&message)])
        }
    }
}

// telemetry_windows_evidence.py: def _windows_jobs_report(summary, source, read_complete, latest, now, classified)
fn report(case: &Value) -> (Value, Value) {
    let [active, recent, last, unsettled] = array(get(case, "classified")) else {
        unreachable!()
    };
    let mut classified = Classified {
        in_flight: array(active).to_vec(),
        recent: array(recent).to_vec(),
        last_success: last.clone(),
        unsettled: count(unsettled),
    };
    let result = evidence::windows_jobs_report(
        Value::object(vec![("keep", num(1))]),
        Value::object(vec![("id", s("jobs"))]),
        get(case, "complete").truthy(),
        number(case.get("latest")),
        NOW,
        &mut classified,
    );
    (
        capture(result.map(|(summary, source)| Array(vec![summary, source]))),
        Array(vec![
            Array(classified.in_flight),
            Array(classified.recent),
            classified.last_success,
            num(classified.unsettled),
        ]),
    )
}

// telemetry_windows_evidence.py: def _windows_job_evidence(job)
fn compare(oracle: &mut Oracle, case: &Value) {
    let expected = oracle.ask(case);
    let record = get(case, "record");
    let lines: Vec<&[u8]> = array(get(case, "lines"))
        .iter()
        .map(|line| match line {
            Value::String(raw) => raw.as_str().expect("UTF-8 fixture").as_bytes(),
            Null => &[0xff][..],
            _ => unreachable!(),
        })
        .collect();
    let folded = evidence::fold_windows_journal(&lines, NOW);
    let job = match &folded {
        Ok((Object(entries), _, _)) if !entries.is_empty() => &entries[0].1,
        _ => &Object(vec![]),
    };
    let mut job = job.clone();
    if let Some(flags) = case.get("flags") {
        job.set("flags", flags.clone());
    }
    let fields = evidence::windows_job_evidence(&job);
    let (report, classified) = report(case);
    let actual = [
        capture(Ok(
            evidence::windows_lanes(get(record, "lanes")).unwrap_or(Null)
        )),
        capture(Ok(evidence::windows_lane_detail(record).unwrap_or(Null))),
        capture(Ok(
            evidence::windows_gpus(get(record, "gpus")).map_or(Null, Array)
        )),
        capture(Ok(evidence::windows_hardware(record))),
        capture(folded.map(|(jobs, latest, complete)| {
            Array(vec![jobs, latest.map_or(Null, Float), Bool(complete)])
        })),
        capture(fields),
        report,
        classified,
    ];
    assert_eq!(actual.len(), array(&expected).len());
    for (i, (actual, expected)) in actual.iter().zip(array(&expected)).enumerate() {
        assert_eq!(actual, expected, "evidence {i}, {case:?}");
    }
}

// telemetry_windows_evidence.py: def _windows_lanes(value)
fn lanes(rng: &mut XorShift64Star) -> Value {
    let mut alias = Value::object(vec![
        ("alias", s("sample-1 (Q4)")),
        ("up", Bool(true)),
        ("kind", s("qwen")),
        (
            "slots",
            Value::object(vec![("busy", num(3)), ("total", num(64))]),
        ),
    ]);
    let first = alias.clone();
    match rng.below(12) {
        0 => return Null,
        1 => return Value::object(vec![("amd", alias)]),
        2 => alias.set("kind", s("other")),
        3 => alias.set("alias", s(soup(rng, 8))),
        4 => alias.set("up", num(1)),
        5 => alias.set("slots", Null),
        6 => alias.set(
            "slots",
            Value::object(vec![("busy", Bool(false)), ("total", num(1))]),
        ),
        7 => alias.set(
            "slots",
            Value::object(vec![("busy", num(2)), ("total", num(1))]),
        ),
        _ => alias.set("kind", s("gpt-oss")),
    }
    Value::object(vec![("amd", first), ("bionic", alias)])
}

// telemetry_windows_evidence.py: def _windows_gpus(value)
fn gpus(rng: &mut XorShift64Star) -> Value {
    let size = rng.below(6);
    let mut rows: Vec<_> = (0..size)
        .rev()
        .map(|i| {
            Value::object(vec![
                ("index", num(i)),
                ("name", s("Sample device")),
                ("utilizationPercent", Float(98.3)),
                ("memoryUsedMiB", num(10)),
                ("memoryTotalMiB", num(16)),
                ("temperatureC", num(150)),
                ("powerW", Float(2000.0)),
                ("extra", s("ignored")),
            ])
        })
        .collect();
    if let Some(row) = rows.first_mut() {
        match rng.below(14) {
            0 => row.set("index", num(0)),
            1 => row.set("name", s(soup(rng, 8))),
            2 => row.set("name", s(" ends ")),
            3 => row.set("powerW", Bool(false)),
            4 => row.set("temperatureC", num(151)),
            5 => row.set("index", num(64)),
            6 => row.set("memoryUsedMiB", Float(16.5)),
            7 => row.set("index", Float(0.0)),
            _ => {}
        }
    }
    Array(rows)
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn result(status: &str, unix: f64) -> Value {
    Value::object(vec![
        ("id", s("mac-0123456789ab")),
        ("v", num(1)),
        ("unix", Float(unix)),
        ("event", s("result")),
        ("status", s(status)),
        ("model", s("openai/gpt-oss-20b")),
        ("client", s("Cli-1")),
        ("pid", num(2)),
        ("timeout", num(42)),
        ("elapsedSeconds", Float(6.2)),
        ("completionTokens", num(24)),
        ("promptTokens", num(12)),
        ("predictedPerSecond", Float(15.0)),
        ("promptPerSecond", num(12)),
        ("draftN", num(10)),
        ("draftNAccepted", num(3)),
        ("fallbackReason", s("disabled")),
        (
            "flags",
            Array(vec![
                s("unknown"),
                s("hit-token-limit"),
                s("hit-token-limit"),
            ]),
        ),
    ])
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn serialized(value: &Value) -> Value {
    s(json::dumps(value, json::DUMPS_COMPACT))
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn event(rng: &mut XorShift64Star) -> Value {
    let kind = rng.choice(&[
        "enqueued",
        "cancel-requested",
        "result",
        "result",
        "invalid-result",
        "unresolved",
        "publish-uncertain",
        "result",
    ]);
    let unix = rng.below(1030) as f64;
    let mut row = result(
        rng.choice(&["invalid", "success", "success", "error", "cancelled"]),
        unix,
    );
    row.set("event", s(kind));
    row.set(
        "v",
        rng.choice(&[num(1), Bool(true), Float(1.0), num(1)])
            .clone(),
    );
    row.set(
        "id",
        s(rng.choice(&["mac-0123456789ab", "mac-abc-123-4567", "mac-ABCDEFGHIJKL"])),
    );
    row.set(
        "client",
        s(rng.choice(&["a", "ſKİı", "invalid", "x.y-Z", " bad", ".a", "abc:xyz"])),
    );
    row.set(
        "model",
        s(rng.choice(&[
            "qwen3.8-27b",
            "Qwen3.8-27B Q4_K_M",
            "unknown",
            "gpt-oss-20b",
            " x ",
        ])),
    );
    row.set(
        "lane",
        rng.choice(&[s("amd"), s("bionic"), Null, s("fast")])
            .clone(),
    );
    for key in [
        "promptTokens",
        "completionTokens",
        "pid",
        "timeout",
        "draftN",
        "draftNAccepted",
    ] {
        row.set(
            key,
            rng.choice(&[
                num(0),
                num(4),
                num(600),
                num(1 << 31),
                Bool(true),
                Float(1.0),
                Null,
            ])
            .clone(),
        );
    }
    row.set(
        "elapsedSeconds",
        rng.choice(&[num(0), num(7), num(86401), Null, Float(1.5)])
            .clone(),
    );
    row.set(
        "timings",
        Value::object(vec![
            ("draft_n", Null),
            ("n_drafted", rng.choice(&[num(6), Null, num(0)]).clone()),
            ("n_accepted", rng.choice(&[num(2), num(7), Null]).clone()),
        ]),
    );
    row.set("draftAcceptanceRate", Float(0.75));
    match rng.below(32) {
        0 => return Null,
        1 => return s(soup(rng, 10)),
        2 => row.set("id", s("mac-short")),
        3 => row.set("event", Object(vec![])),
        4 => row.set("event", s("unknown")),
        5 => row.set("v", num(2)),
        6 => row.set("client", s(soup(rng, 8))),
        _ => {}
    }
    serialized(&row)
}

// telemetry_windows_evidence.py: def _windows_jobs_report(summary, source, read_complete, latest, now, classified)
fn jobs(rng: &mut XorShift64Star) -> Value {
    Array(
        (0..rng.below(15))
            .map(|i| {
                Value::object(vec![
                    ("id", num(i)),
                    ("ageSeconds", num(rng.below(5))),
                    (
                        "client",
                        rng.choice(&[Null, s("agent"), s("peer"), s("")]).clone(),
                    ),
                ])
            })
            .collect(),
    )
}

// telemetry_windows_evidence.py: def _windows_hardware(record)
fn case(rng: &mut XorShift64Star, lines: Vec<Value>) -> Value {
    let record = Value::object(vec![
        (
            "worker_version",
            s(rng.choice(&["1.2-dev", "1.2+3", "1.2/+", "abc", "12345678901234567", ""])),
        ),
        ("gpus", gpus(rng)),
        ("lanes", lanes(rng)),
        (
            "lanesError",
            if rng.below(5) == 0 { Bool(false) } else { Null },
        ),
    ]);
    let classified = Array(vec![
        if rng.below(3) == 0 {
            Array(vec![])
        } else {
            jobs(rng)
        },
        jobs(rng),
        rng.choice(&[Object(vec![]), Null]).clone(),
        num(rng.below(3)),
    ]);
    Value::object(vec![
        ("lines", Array(lines)),
        ("record", record),
        ("now", Float(NOW)),
        ("classified", classified),
        ("complete", Bool(rng.below(4) != 0)),
        (
            "latest",
            rng.choice(&[Null, Float(NOW - 2.33333), Float(NOW + 1.0)])
                .clone(),
        ),
    ])
}

#[test]
// telemetry_windows_evidence.py: def _windows_jobs_report(summary, source, read_complete, latest, now, classified)
fn numeric_recent_clients() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_evidence.pyfragment"));
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        for clients in [
            vec![num(5)],
            vec![
                Float(5.0),
                num(5),
                Bool(true),
                num(1),
                Float(1.0),
                num(0),
                Bool(false),
                Null,
            ],
            vec![num(5), num(5), s("5")],
            vec![Float(1e20), Value::integer(10_i128.pow(20)), Float(-2.25)],
        ] {
            let rows = clients
                .into_iter()
                .enumerate()
                .map(|(age, client)| {
                    Value::object(vec![("ageSeconds", num(age)), ("client", client)])
                })
                .collect();
            let mut sample = case(&mut XorShift64Star::new(1 ^ sweep), vec![]);
            sample.set(
                "classified",
                Array(vec![Array(vec![]), Array(rows), Null, num(0)]),
            );
            compare(&mut oracle, &sample);
        }
    }
}

#[test]
// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn windows_evidence_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_evidence.pyfragment"));
    let (mut rng, count) = corpus(256);
    let success = serialized(&result("success", 100.0));
    let mut flagged = result("success", 100.0);
    let lone = json::loads_with_message(r#""a\ud800b\udfff""#).unwrap();
    flagged.set("client", lone.clone());
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        let mut sample = case(
            &mut XorShift64Star::new(1 ^ sweep),
            vec![serialized(&flagged)],
        );
        sample.set("flags", lone.clone());
        compare(&mut oracle, &sample);
    }
    let mut old = result("error", 99.0);
    old.set("client", s("old-client"));
    let mut enqueued = result("success", 50.0);
    enqueued.set("event", s("enqueued"));
    let mut cancelled = enqueued.clone();
    cancelled.set("event", s("cancel-requested"));
    let mut tail = vec![s("invalid")];
    tail.extend(vec![s(" "); 1999]);
    tail.push(success.clone());
    let mut late = result("success", 101.0);
    let mut flags = vec![s("unknown"); 16];
    flags.push(s("hit-token-limit"));
    late.set("flags", Array(flags));
    for lines in [
        vec![],
        vec![success.clone()],
        vec![success.clone(), serialized(&old)],
        vec![
            serialized(&result("cancelled", 100.0)),
            s(
                r#"{"v":1,"id":"mac-0123456789ab","event":"result","unix":101,"status":"bogus","model":"qwen3.8-27b"}"#,
            ),
        ],
        vec![
            serialized(&result("cancelled", 100.0)),
            s(
                r#"{"v":1,"id":"mac-0123456789ab","event":"result","unix":101,"status":"cancelled","model":"qwen3.8-27b"}"#,
            ),
        ],
        vec![
            serialized(&result("cancelled", 101.0)),
            serialized(&result("bogus", 100.0)),
        ],
        vec![success.clone(), serialized(&result("timeout", 0.0))],
        vec![success.clone(), serialized(&result("cancelled", 101.0))],
        vec![
            serialized(&enqueued),
            serialized(&cancelled),
            success.clone(),
        ],
        vec![serialized(&enqueued), serialized(&cancelled)],
        vec![serialized(&late)],
        vec![s(" \t\r\n"), s("x".repeat(4097)), success.clone()],
        vec![s(r#"{"v":1,"v":1}"#)],
        vec![s(r#"{"v":1,"event":[]}"#)],
        vec![s(r#"{"v":1,"unix":NaN}"#), Null],
        vec![serialized(&enqueued); 2001],
        tail,
    ] {
        compare(&mut oracle, &case(&mut rng, lines));
    }
    for complete in [true, false] {
        for (active, recent, pending, valid) in [
            (0, 0, 0, false),
            (0, 3, 1, false),
            (0, 3, 0, true),
            (1, 2, 1, true),
            (8, 10, 8, true),
            (9, 11, 9, false),
        ] {
            let items = |n| {
                Array(
                    (0..n)
                        .rev()
                        .map(|id| {
                            Value::object(vec![
                                ("id", num(id)),
                                ("ageSeconds", Float(id as f64 / 3.0)),
                                ("client", s("observer")),
                            ])
                        })
                        .collect(),
                )
            };
            let mut sample = case(&mut rng, vec![success.clone()]);
            sample.set("complete", Bool(complete));
            sample.set("latest", Null);
            sample.set(
                "classified",
                Array(vec![
                    items(active),
                    items(recent),
                    if valid { Object(vec![]) } else { Null },
                    num(pending),
                ]),
            );
            compare(&mut oracle, &sample);
        }
    }
    for _ in 0..count {
        let lines = (0..rng.below(10)).map(|_| event(&mut rng)).collect();
        compare(&mut oracle, &case(&mut rng, lines));
    }
}
