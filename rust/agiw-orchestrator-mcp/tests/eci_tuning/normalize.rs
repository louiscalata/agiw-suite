use super::*;

#[test]
fn nested_lenient_scorer_excludes_baseline() {
    let row = parse(
        r#"{"run_id":"r","model":"A","components":{"arc":{"scorer_id":"lenient_v1","score":0.9,"status":"OK"}}}"#,
    );
    assert!(e::normalize_run(&row, Some("baseline_protocol"), None).is_err());
    let run = e::normalize_run(&row, None, None).unwrap();
    assert_eq!(at(&run, "comparability_class"), &s("pipeline_configured"));
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn score_maps(rng: &mut XorShift64Star, row: &mut Value) {
    let names: Vec<_> = (0..rng.below(30))
        .map(|i| format!("{i}-{}", soup(rng, 4)))
        .collect();
    for key in ["components", "component_raw_scores", "normalized_scores"] {
        let mut scores = Value::object(vec![]);
        for name in &names {
            if rng.below(3) != 0 {
                scores.set(name, Value::Float(rng.below(101) as f64 / 100.0));
            }
        }
        row.set(key, scores);
    }
}

// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn run_row(rng: &mut XorShift64Star, base: &Value, i: usize, value: &Value) -> Value {
    let mut row = base.clone();
    match i {
        0 => {}
        1 => row = Value::Null,
        2 => row = without(&row, "run_id"),
        3 => row.set("status", s("PARTIAL")),
        4 => row.set("source_status", s("NOT_RUN")),
        5 => row.set("eci_p05", num(101)),
        6 => row.set("eci_p95", Value::Null),
        7 => row.set("protocol", s("another")),
        8 => row.set("kind", s(" AGIW-FAST-CHECK-v1 ")),
        9 => row.set("protocol_id", num(1)),
        10 => row.set("scorer_id", s("lenient_v1")),
        11 => row.set("comparability_class", s("epoch-comparable")),
        12 => row.set("comparability_class", s("pipeline-configured")),
        13 => row.set("settings", s("invalid")),
        14 => row.set("stop", Value::Array(vec![s("stop"), num(0)])),
        15 => row.set("n_gpu_layers", Value::integer(-1)),
        16 => row.set(
            "eci_associations",
            Value::Array(vec![Value::object(vec![
                ("fit_id", s("full")),
                ("eci", num(1)),
            ])]),
        ),
        17 => row.set("component_raw_scores", Value::Bool(true)),
        18 => row.set(
            "components",
            Value::object(vec![("a", Value::object(vec![("admitted", num(1))]))]),
        ),
        19 => row.set(
            "components",
            Value::object(vec![(
                "a",
                Value::object(vec![("scorer_id", s("unknown"))]),
            )]),
        ),
        20 => row.set("components", Value::object(vec![("a", num(2))])),
        21 => row.set("diagnostics", num(1)),
        22 => row.set("model", s("LENIENT")),
        23 => row.set(
            "metadata",
            Value::Array(vec![Value::object(vec![("protocol", s("foreign"))])]),
        ),
        24 => row.set(
            "metadata",
            Value::object(vec![("agiw_fast_check", Value::Null)]),
        ),
        25 => row.set("comparability_class", Value::Array(vec![num(2)])),
        26 => row.set("status", Value::object(vec![])),
        27 => {
            row = without(&row, "eci_posterior_mean");
            row.set("eci", num(99));
        }
        28 => {
            row = without(&row, "machine comparability_class model");
            row.set("model_id", s("model"));
            row.set("configuration_label", s("pipeline-configured experiment"));
            row.set("host", s("PC"));
            row.set("mem_bytes", num(5));
            row.set("gpu_mem_bytes", num(10));
        }
        29 => {
            row = Value::object(vec![
                ("run_id", s("raw")),
                ("model", s("m")),
                ("status", s("OK")),
                ("benchmark", s("a")),
                ("admitted_score", num(0)),
                ("score", num(0)),
                ("n_items", num(1)),
            ]);
        }
        30 => row.set("reason", s("AGIW_FAST_CHECK")),
        31 => row.set("scoring", s("pipecfg")),
        32 => row.set("settings", Value::Array(vec![])),
        33 => row.set("settings", Value::Array(vec![num(1)])),
        _ => {
            score_maps(rng, &mut row);
            let key = match rng.below(5) {
                0 => rng.choice(&e::PROTOCOL_FIELDS),
                1 => rng.choice(&e::SETTINGS),
                2 => rng.choice(&e::METRICS),
                3 => rng.choice(&[
                    "model",
                    "partial",
                    "status",
                    "eci_associations",
                    "source_status",
                    "admitted_score",
                    "comparability_class",
                    "components",
                ]),
                _ => &"unused",
            };
            row.set(key, value.clone());
        }
    }
    row
}

#[test]
// eci_tuning.py: def normalize_item(row)
fn normalization_and_provenance() {
    let mut oracle = Oracle::new();
    let mut rng = rng(2);
    let run = oracle.fixture("left");
    let mut item = oracle.fixture("item");
    item.set("model", s("model"));
    item.set("scorer_id", s("strict_choice"));
    let values = [
        Value::Null,
        s(""),
        Value::Bool(true),
        Value::Bool(false),
        num(0),
        num(1),
        Value::integer(-1),
        s("NaN"),
        s("+Infinity"),
        s("1e400"),
        s("１_２.３"),
        s(" 0.5 "),
        s("0_1"),
        s("1__2"),
        Value::Float(0.9),
        Value::Float(-0.0),
        Value::Float(f64::MAX),
        Value::Integer("9".repeat(350)),
        Value::Array(vec![]),
        Value::Array(vec![num(1)]),
        Value::object(vec![("ci_level", num(1))]),
        s("AGIW_FAST_CHECK"),
        s(" xagiw-fast-check-V1 "),
        s("ordinary"),
        s("agiw-fast-check"),
        Value::Array(vec![Value::Array(vec![s("run_id"), s("x")])]),
        s("1\u{0}2"),
        Value::Float(1.0),
        s("strict_choice"),
        s("lenient_v1"),
        s("bad"),
        s("🚀"),
    ];
    let n = values.len() + cases();
    for i in 0..n {
        let value = values
            .get(i)
            .cloned()
            .unwrap_or_else(|| match rng.below(4) {
                0 => rng.choice(&values).clone(),
                1 => Value::string(soup(&mut rng, 5)),
                2 => Value::Float(rng.below(301) as f64 / 100.0 - 1.0),
                _ => s(format!(
                    "{}.{}e-{}",
                    rng.below(10),
                    rng.next_u64(),
                    rng.below(320)
                )),
            });
        let required = i % 2 == 0;
        oracle.check(
            "number",
            vec![value.clone(), s("score"), num(0), num(1)],
            e::number(&value, "score", Some(0.0), Some(1.0)),
        );
        oracle.check(
            "text",
            vec![value.clone(), s("model"), Value::Bool(required)],
            e::text(&value, "model", required),
        );
        oracle.check(
            "reject_fast_marker",
            vec![value.clone()],
            e::reject_fast_marker(&value).map(|()| Value::Null),
        );
        let manifest = Value::object(vec![
            (
                "status",
                if i % 5 == 0 {
                    value.clone()
                } else {
                    s(rng.choice(&e::STATUSES))
                },
            ),
            (
                "sampling",
                if i % 3 == 0 {
                    value.clone()
                } else {
                    Value::object(vec![("ci_level", value.clone())])
                },
            ),
        ]);
        oracle.check(
            "validate_manifest",
            vec![manifest.clone()],
            e::validate_manifest(&manifest).map(|()| Value::Null),
        );
        let row = run_row(&mut rng, &run, i, &value);
        let hint = *rng.choice(&e::CLASSES);
        oracle.check(
            "comparability",
            vec![row.clone(), s(hint)],
            e::comparability(&row, Some(hint)),
        );
        oracle.check("eci_protocol", vec![row.clone()], e::eci_protocol(&row));
        let envelope = Value::object(vec![
            ("schema_version", num(1)),
            ("runs", Value::Array(vec![row.clone()])),
            ("items", Value::Array(vec![])),
            (
                "fast_checks",
                if i % 4 == 0 {
                    value.clone()
                } else {
                    Value::Array(vec![s("agiw_fast_check")])
                },
            ),
        ]);
        let inherited = if i % 7 == 0 { Some("other") } else { None };
        oracle.check(
            "validate_eci_provenance",
            vec![
                envelope.clone(),
                inherited.map_or(Value::Null, s),
                Value::Bool(required),
            ],
            e::validate_eci_provenance(&envelope, inherited, required).map(|()| Value::Null),
        );
        oracle.check(
            "normalize_run",
            vec![row.clone(), s(hint), s("default")],
            e::normalize_run(&row, Some(hint), Some("default")),
        );
        let mut changed = item.clone();
        match i {
            0 => {}
            1 => changed.set("truncated", num(1)),
            2 => changed.set("correct", Value::Float(1.0)),
            3 => changed.set("correct", num(0)),
            4 => changed.set("tokens_in", Value::integer(-1)),
            5 => changed.set("scorer_id", s("lenient_v1")),
            6 => changed = without(&item, "benchmark"),
            7 => changed = without(&item, "scorer_id"),
            8 | 9 | 18 | 19 | 25 => changed = value,
            _ => changed.set(
                rng.choice(&[
                    "truncated",
                    "correct",
                    "tokens_in",
                    "tokens_out",
                    "epoch",
                    "item_id",
                    "benchmark",
                    "inference_id",
                    "split",
                    "scorer_id",
                    "gold",
                    "parsed_answer",
                    "finish_reason",
                ]),
                value,
            ),
        }
        oracle.check(
            "normalize_item",
            vec![changed.clone()],
            e::normalize_item(&changed),
        );
    }
    oracle.finish(&[
        ("number", n),
        ("text", n),
        ("reject_fast_marker", n),
        ("validate_manifest", n),
        ("comparability", n),
        ("eci_protocol", n),
        ("validate_eci_provenance", n),
        ("normalize_run", n),
        ("normalize_item", n),
    ]);
}

#[test]
// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn explicit_benchmark_component() {
    let mut oracle = Oracle::new();
    let base =
        r#""run_id":"r","model":"m","benchmark":"arc","aggregate_score":0.5,"n":8,"stderr":0.1"#;
    let maps = [
        r#""normalized_scores":{"arc":0.9}"#,
        r#""component_raw_scores":{"arc":0.5}"#,
        r#""component_raw_scores":{"arc":0.7}"#,
        r#""components":{"arc":0.9}"#,
        r#""components":{"arc":{"normalized_score":0.9,"admitted":true}}"#,
        r#""components":{"arc":{"score":0.5,"admitted":false}}"#,
        r#""components":{"arc":{"score":0.9,"admitted":false}}"#,
        r#""components":{"arc":{"score":0.9,"n":100,"admitted":true,"scorer_id":"strict_choice"}}"#,
        r#""components":{"arc":{"score":0.9,"status":"OK","prompt_template_id":"q"}}"#,
        r#""components":{"arc":{"stderr":0.2,"scorer_id":"lenient_v1"}}"#,
    ];
    let states = [
        r#""status":"OK","admitted_score":0.5"#,
        r#""status":"OK""#,
        r#""status":"COMPUTED","admitted_score":0.5"#,
        r#""status":"FAILED","admitted_score":0.5"#,
        r#""status":"FAILED","source_status":"OK","admitted_score":0.5"#,
        r#""status":"NOT_COMPUTED","source_status":"FAILED""#,
        r#""status":"OK","partial":true,"admitted_score":0.5"#,
    ];
    for map in maps {
        for state in states {
            let input = parse(&format!("{{{base},{map},{state}}}"));
            oracle.check(
                "normalize_run",
                vec![input.clone()],
                e::normalize_run(&input, None, None),
            );
        }
    }
    oracle.finish(&[("normalize_run", 70)]);
}

#[test]
// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn disagreeing_component_keeps_admitted_aggregate() {
    let mut oracle = Oracle::new();
    for (name, fields) in [
        (
            "mmlu",
            r#""status":"COMPUTED","n":1000,"stderr":0.1,"component_raw_scores":{"mmlu":0.1}"#,
        ),
        (
            "arc",
            r#""status":"OK","component_raw_scores":{"arc":0.7},"normalized_scores":{"arc":0.99}"#,
        ),
    ] {
        let input = parse(&format!(
            r#"{{"run_id":"a","model":"m","source_status":"OK","aggregate_score":0.5,"admitted_score":0.5,"benchmark":"{name}",{fields}}}"#
        ));
        let run = e::normalize_run(&input, None, None).unwrap();
        let component = run.get("components").and_then(|v| v.get(name)).unwrap();
        for (key, source) in [
            ("score", "aggregate_score"),
            ("n", "n"),
            ("stderr", "stderr"),
        ] {
            assert_eq!(component.get(key), run.get(source), "{name} {key}");
        }
        assert_eq!(component.get("normalized_score"), Some(&Value::Null));
        assert_eq!(component.get("admitted"), Some(&Value::Bool(true)));
        oracle.check("normalize_run", vec![input], Ok(run));
    }
    oracle.finish(&[("normalize_run", 2)]);
}

#[test]
// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn component_name_order_and_error_precedence() {
    let mut oracle = Oracle::new();
    let mut row = parse(
        r#"{"run_id":"r","model":"m","components":{"alpha":1,"beta":1,"gamma":1,"delta":1,"epsilon":1,"zeta":1,"eta":1}}"#,
    );
    let run = e::normalize_run(&row, None, None).unwrap();
    oracle.check("normalize_run", vec![row.clone()], Ok(run.clone()));
    let names = |run: &Value| {
        pairs(at(run, "components"))
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    let orders = oracle
        .request("normalize_run", std::slice::from_ref(&row))
        .map(|raw| names(&array(&parse(&raw))[1]));
    for order in &orders {
        assert_eq!(order, &names(&run));
    }
    assert_eq!(
        names(&run),
        ["alpha", "beta", "delta", "epsilon", "eta", "gamma", "zeta"]
    );
    let mut components = at(&row, "components").clone();
    components.set("alpha", parse(r#"{"admitted":1}"#));
    components.set("beta", parse(r#"{"scorer_id":"bad"}"#));
    row.set("components", components);
    let error = e::normalize_run(&row, None, None).unwrap_err();
    assert_eq!(
        error,
        e::Error::validation("component admitted must be boolean")
    );
    let errors = oracle.request("normalize_run", std::slice::from_ref(&row));
    for (reply, message) in errors.iter().zip([
        "component admitted must be boolean",
        "component admitted must be boolean",
        "component admitted must be boolean",
    ]) {
        assert_eq!(
            array(&parse(reply)),
            &[
                s("ValidationError"),
                s("VALIDATIONERROR"),
                s(message),
                s(""),
                s("")
            ]
        );
    }
    oracle.check("normalize_run", vec![row], Err(error));
    let mixed = parse(
        r#"{"run_id":"r","model":"m","components":{"z":1},"normalized_scores":{"y":2},"component_raw_scores":{"z":0,"x":1},"benchmark":"a","aggregate_score":0.5}"#,
    );
    let combined = e::normalize_run(&mixed, None, None).unwrap();
    for reply in oracle.request("normalize_run", std::slice::from_ref(&mixed)) {
        assert_eq!(names(&combined), names(&array(&parse(&reply))[1]));
    }
    oracle.check("normalize_run", vec![mixed], Ok(combined.clone()));
    assert_eq!(names(&combined), ["x", "y", "z", "a"]);
    oracle.finish(&[("normalize_run", 3)]);
}

#[test]
// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn coincident_hash_orders_sort_by_name() {
    let mut oracle = Oracle::new();
    let row = parse(r#"{"run_id":"r","model":"m","components":{"d":1,"a":0}}"#);
    let replies = oracle.request("normalize_run", std::slice::from_ref(&row));
    assert!(replies.iter().all(|r| r == &replies[0]));
    let response = parse(&replies[0]);
    let python = pairs(at(&array(&response)[1], "components"));
    let run = e::normalize_run(&row, None, None).unwrap();
    let rust = pairs(at(&run, "components"));
    assert_eq!(rust[0].0, "a");
    assert_eq!(rust, python);
    oracle.check("normalize_run", vec![row], Ok(run));
    oracle.finish(&[("normalize_run", 1)]);
}

#[test]
// eci_tuning.py: def comparability(row, hint=None)
fn surrogate_labels_and_protocols() {
    let mut oracle = Oracle::new();
    let mut rng = rng(13);
    let n = cases() + 2;
    for index in 0..n {
        let mut name = json::PyStr::from("baseline_protocol");
        name.push_codepoint(match index {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let mut row = Value::object(vec![
            ("comparability_class", s(&name)),
            ("protocol", s(&name)),
        ]);
        if index % 2 == 1 {
            row.set("scoring", s(name.clone() + "lenient"));
        }
        oracle.check(
            "comparability",
            vec![row.clone()],
            e::comparability(&row, None),
        );
        if index % 3 == 1 {
            row.set("protocol_id", s("other"));
        }
        oracle.check("eci_protocol", vec![row.clone()], e::eci_protocol(&row));
        let mut parent = Value::object(vec![("record", row)]);
        parent.set(
            "protocol",
            if index % 3 == 2 {
                s("conflict")
            } else {
                s(&name)
            },
        );
        oracle.check(
            "validate_eci_provenance",
            vec![parent.clone()],
            e::validate_eci_provenance(&parent, None, false).map(|()| Value::Null),
        );
    }
    oracle.finish(&[
        ("comparability", n),
        ("eci_protocol", n),
        ("validate_eci_provenance", n),
    ]);
}

#[test]
// eci_tuning.py: def normalize_run(row, hint=None, run_id=None)
fn machine_lowercase_unicode_version() {
    let mut oracle = Oracle::new();
    let row = parse(r#"{"run_id":"r","model":"m","machine":"\u1c89\ud800"}"#);
    oracle.check(
        "normalize_run",
        vec![row.clone()],
        e::normalize_run(&row, None, None),
    );
    oracle.finish(&[("normalize_run", 1)]);
}
