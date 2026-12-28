use super::*;

// eci_tuning.py: def performance(rows, items, metric)
fn check_metric(oracle: &mut Oracle, rows: &Value, items: &Value, metric: &str) {
    let result = e::performance(rows, items, metric)
        .map(|(measured, unknown)| Value::Array(vec![measured, unknown]));
    oracle.check(
        "performance",
        vec![rows.clone(), items.clone(), s(metric)],
        result,
    );
}

// eci_tuning.py: def rank(data)
fn check_pair(
    oracle: &mut Oracle,
    left: &Value,
    right: &Value,
    observations: &Value,
    changed: &Value,
    metric: &str,
) {
    let rows = Value::Array(vec![left.clone(), right.clone()]);
    let items = Value::Array(
        array(observations)
            .iter()
            .chain(array(changed))
            .cloned()
            .collect(),
    );
    let data = Value::object(vec![
        ("runs", rows.clone()),
        ("items", items.clone()),
        ("fast_checks", Value::Array(Vec::new())),
    ]);
    let mut a = left.clone();
    let mut b = right.clone();
    a.set("item_evidence", e::item_evidence(observations).unwrap());
    let evidence = e::item_evidence(changed);
    oracle.check("item_evidence", vec![changed.clone()], evidence.clone());
    b.set("item_evidence", evidence.unwrap());
    oracle.check(
        "overlap",
        vec![left.clone(), right.clone()],
        e::overlap(left, right).map(Value::Bool),
    );
    let comparison = e::compare_runs(&a, &b);
    oracle.check("compare_runs", vec![a, b], comparison);
    check_metric(oracle, &rows, &items, metric);
    oracle.check("rank", vec![data.clone()], e::rank(&data));
    let policy = e::recommend(&data);
    oracle.check("recommend", vec![data], policy);
}

// eci_tuning.py: def compare_runs(a, b)
fn change_component(row: &mut Value, key: &str, value: Value) {
    let mut components = at(row, "components").clone();
    let mut component = at(&components, "choice").clone();
    component.set(key, value);
    components.set("choice", component);
    row.set("components", components);
}

#[test]
fn repeated_item_coverage_includes_epoch_and_count() {
    let mut oracle = Oracle::new();
    let mut left = oracle.fixture("left");
    let mut right = oracle.fixture("right");
    let evidence = |keys: [(&str, usize); 3]| {
        let items = keys.map(|(id, epoch)| {
            Value::object(vec![
                ("benchmark", s("choice")),
                ("item_id", s(id)),
                ("epoch", num(epoch)),
                ("truncated", Value::Bool(false)),
                ("parsed_answer", s("A")),
            ])
        });
        e::item_evidence(&Value::Array(items.into())).unwrap()
    };
    for row in [&mut left, &mut right] {
        change_component(row, "n", num(3));
    }
    for (first, second) in [
        (
            [("x", 1), ("x", 2), ("y", 1)],
            [("x", 1), ("x", 2), ("y", 2)],
        ),
        (
            [("x", 1), ("x", 2), ("y", 1)],
            [("x", 1), ("y", 1), ("y", 2)],
        ),
        (
            [("x", 1), ("x", 1), ("y", 1)],
            [("x", 1), ("y", 1), ("y", 1)],
        ),
    ] {
        left.set("item_evidence", evidence(first));
        right.set("item_evidence", evidence(second));
        let result = e::compare_runs(&left, &right);
        oracle.check(
            "compare_runs",
            vec![left.clone(), right.clone()],
            result.clone(),
        );
        assert!(array(at(&result.unwrap(), "reasons")).contains(&s("item set differs")));
    }
    oracle.finish(&[("compare_runs", 3)]);
}

#[test]
// eci_tuning.py: def rank(data)
fn ranking_and_item_evidence() {
    let mut oracle = Oracle::new();
    let mut rng = rng(1);
    let left = oracle.fixture("left");
    let right = oracle.fixture("right");
    let observations = oracle.fixture("left_items");
    let others = oracle.fixture("right_items");
    let fixed = 26;
    for i in 0..fixed + cases() {
        let mut row = right.clone();
        let mut items = array(&others).to_vec();
        let metric = *rng.choice(&["latency_s", "cost_usd"]);
        match i {
            0 => {}
            1 => row.set("eci_p05", num(110)),
            2 | 3 => {
                row.set("eci_p05", num(120));
                row.set("eci_posterior_mean", num(130));
                row.set("eci_p95", num(140));
                if i == 3 {
                    row.set("comparability_class", s("pipeline_configured"));
                }
            }
            4 => row.set("eci_p05", Value::Null),
            5 => row.set("model_artifact_id", s("different-artifact")),
            6 => row.set("partial", Value::Bool(true)),
            7 => row.set("diagnostics", Value::object(vec![("status", s("FAIL"))])),
            8 => row.set("components", Value::object(vec![])),
            9 => row.set("status", s("NOT_RUN")),
            10 => row.set("settings", Value::Null),
            11 => row = without(&row, "comparability_class"),
            12 => change_component(&mut row, "n", Value::Float(1.5)),
            13 => change_component(&mut row, "n", Value::Bool(true)),
            14 => change_component(&mut row, "admitted", Value::Bool(false)),
            15 => change_component(&mut row, "score", Value::Null),
            16 => items.clear(),
            17 => items.reverse(),
            18 => items[1].set("item_id", s("different")),
            19 => items[0].set("truncated", Value::Bool(true)),
            20 => items[0].set("truncated", Value::Null),
            21 => items[0].set("parsed_answer", s("")),
            22 => items.push(items[0].clone()),
            23 => row.set("metadata", s("AGIW_FAST_CHECK")),
            24 => row.set("eci_p95", s("invalid")),
            25 => items[1] = without(&items[1], metric),
            _ => {
                let class = *rng.choice(&e::CLASSES);
                row.set("comparability_class", s(class));
                let changed = Value::string(soup(&mut rng, 5));
                match rng.below(7) {
                    0 => {
                        let key = *rng.choice(&[
                            "quant",
                            "backend",
                            "protocol_id",
                            "model",
                            "machine",
                            "hardware_profile_id",
                            "backend_version",
                            "dataset_artifact_id",
                            "settings_id",
                        ]);
                        row.set(key, changed);
                    }
                    1 => {
                        let mut settings = at(&row, "settings").clone();
                        settings.set(rng.choice(&e::SETTINGS), changed);
                        row.set("settings", settings);
                    }
                    2 => change_component(
                        &mut row,
                        rng.choice(&["scorer_id", "prompt_template_id", "n", "normalized_score"]),
                        changed,
                    ),
                    3 => items[0].set(
                        rng.choice(&["item_id", "benchmark", "parsed_answer"]),
                        changed,
                    ),
                    4 => row.set(metric, Value::Float(rng.next_u64() as f64 / 1e9)),
                    5 => items.truncate(rng.below(3)),
                    _ => row.set("eci_posterior_mean", Value::Null),
                }
                for item in &mut items {
                    let sample = f64::from_bits(rng.next_u64());
                    if sample.is_finite() {
                        item.set(metric, Value::Float(sample));
                    }
                }
            }
        }
        check_pair(
            &mut oracle,
            &left,
            &row,
            &observations,
            &Value::Array(items),
            metric,
        );
    }
    let empty = Value::Object(Vec::new());
    let rows = Value::Array(vec![left.clone()]);
    let sums = [
        vec![Value::Float(1e16), num(1), Value::Float(-1e16)],
        vec![Value::Float(f64::MAX); 2],
        vec![Value::Float(f64::from_bits(1)); 3],
        vec![Value::Integer("9".repeat(350))],
        vec![Value::Bool(false), Value::Bool(true), Value::Null],
        vec![s("unmeasured")],
    ];
    let extra = sums.len();
    for values in sums {
        let items = Value::Array(
            values
                .into_iter()
                .map(|v| Value::object(vec![("run_id", s("left")), ("latency_s", v)]))
                .collect(),
        );
        check_metric(&mut oracle, &rows, &items, "latency_s");
    }
    for (a, b) in [(&left, &right), (&empty, &right)] {
        oracle.check(
            "compare_runs",
            vec![a.clone(), b.clone()],
            e::compare_runs(a, b),
        );
    }
    for invalid in [
        Value::Null,
        Value::Array(vec![Value::object(vec![("benchmark", empty)])]),
    ] {
        oracle.check(
            "item_evidence",
            vec![invalid.clone()],
            e::item_evidence(&invalid),
        );
    }
    let n = fixed + cases();
    oracle.finish(&[
        ("overlap", n),
        ("item_evidence", n + 2),
        ("compare_runs", n + 2),
        ("performance", n + extra),
        ("rank", n),
        ("recommend", n),
    ]);
}

#[test]
// eci_tuning.py: def rank(data)
fn complete_ranking_matches_one_seed() {
    let mut oracle = Oracle::new();
    let mut rng = rng(10);
    for i in 0..=cases() {
        let mut rows = Vec::new();
        for n in 0..2 + rng.below(4) {
            let mut row =
                parse(r#"{"model":"m","status":"COMPUTED","components":{"beta":0,"alpha":1}}"#);
            row.set("run_id", s(format!("run-{n}")));
            if i > 0 {
                row.set("model", s(format!("model-{}", rng.below(10))));
                row.set(
                    "components",
                    Value::object(vec![
                        ("beta", Value::Float(rng.below(101) as f64 / 100.0)),
                        ("alpha", Value::Float(rng.below(101) as f64 / 100.0)),
                    ]),
                );
            }
            rows.push(row);
        }
        let runs = rows
            .iter()
            .map(|row| e::normalize_run(row, None, None).unwrap())
            .collect();
        let data = Value::object(vec![
            ("runs", Value::Array(runs)),
            ("items", Value::Array(Vec::new())),
        ]);
        let ranking = e::rank(&data);
        if i == 0 {
            let replies = oracle.request("rank_normalized", &rows);
            assert_eq!(replies[0], replies[1]);
            assert_eq!(replies[1], replies[2]);
        }
        oracle.check("rank_normalized", rows, ranking.clone());
        oracle.check("rank", vec![data], ranking);
    }
    oracle.finish(&[("rank_normalized", cases() + 1), ("rank", cases() + 1)]);
}

#[test]
// eci_tuning.py: def rank(data)
fn rankings_preserve_each_supplied_component_order() {
    let mut oracle = Oracle::new();
    let row = parse(
        r#"{"run_id":"r","model":"m","status":"COMPUTED","components":{"alpha":1,"beta":1,"gamma":1,"delta":1,"epsilon":1,"zeta":1,"eta":1}}"#,
    );
    let raw_runs = oracle.request("normalize_run", std::slice::from_ref(&row));
    let raw_ranks = oracle.request("rank_normalized", &[row]);
    for (run, expected) in raw_runs.iter().zip(&raw_ranks) {
        let data = Value::object(vec![
            ("runs", Value::Array(vec![array(&parse(run))[1].clone()])),
            ("items", Value::Array(Vec::new())),
        ]);
        let rank = e::rank(&data).unwrap();
        let full = Value::Array(vec![s("ok"), rank.clone(), s(""), s("")]);
        assert_eq!(json::dumps(&full, json::DUMPS_COMPACT), *expected);
        oracle.check("rank", vec![data], Ok(rank));
    }
    oracle.finish(&[("rank", SEEDS.len())]);
}

#[test]
// eci_tuning.py: def compare_runs(a, b)
fn distinct_component_reasons() {
    let mut oracle = Oracle::new();
    let row = parse(r#"{"run_id":"r","components":{"\ud800":{},"\\ud800":{}}}"#);
    oracle.check(
        "compare_runs",
        vec![row.clone(), row.clone()],
        e::compare_runs(&row, &row),
    );
    oracle.finish(&[("compare_runs", 1)]);
}

#[test]
// eci_tuning.py: def item_evidence(items)
fn benchmark_codepoints() {
    let mut oracle = Oracle::new();
    let mut random = rng(13);
    for round in 0..=cases() {
        let high = if round == 0 {
            0xd800
        } else {
            0xd800 + random.below(1024) as u32
        };
        let low = if round == 0 {
            0xdc00
        } else {
            0xdc00 + random.below(1024) as u32
        };
        let scalar = 0x10000 + ((high - 0xd800) << 10) + low - 0xdc00;
        let points = [
            vec![high],
            format!("\\u{high:04x}").chars().map(u32::from).collect(),
            vec![high, low],
            vec![scalar],
            vec![0xfffd],
            vec![0xd7ff],
            vec![0xe000],
        ];
        let ords = |key: &json::PyStr| {
            Value::Array(key.codepoints().map(|c| Value::integer(c.into())).collect())
        };
        let keys = points.map(|v| v.into_iter().collect::<json::PyStr>());
        let items = keys
            .iter()
            .map(|k| Value::object(vec![("benchmark", s(k)), ("item_id", s("x"))]))
            .collect::<Vec<_>>();
        let mut evidence = e::item_evidence(&Value::Array(items.clone())).unwrap();
        let counts = pairs(at(&evidence, "by_benchmark"))
            .iter()
            .map(|(k, n)| Value::Array(vec![ords(k), n.clone()]))
            .collect();
        evidence.set("by_benchmark", Value::Array(counts));
        let tuples = array(at(&evidence, "item_keys"))
            .iter()
            .map(|pair| {
                Value::Array(vec![
                    ords(array(pair)[0].as_pystr().unwrap()),
                    array(pair)[1].clone(),
                ])
            })
            .collect();
        evidence.set("item_keys", Value::Array(tuples));
        let run = |i: usize| {
            Value::object(vec![
                ("run_id", s("r")),
                (
                    "item_evidence",
                    e::item_evidence(&Value::Array(vec![items[i].clone()])).unwrap(),
                ),
            ])
        };
        let comparison = e::compare_runs(&run(2), &run(3)).unwrap();
        oracle.check(
            "benchmark_codepoints",
            vec![Value::Array(keys.iter().map(ords).collect())],
            Ok(Value::Array(vec![evidence, comparison])),
        );
    }
    oracle.finish(&[("benchmark_codepoints", cases() + 1)]);
}
