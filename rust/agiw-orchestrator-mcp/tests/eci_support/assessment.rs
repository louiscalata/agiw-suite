use super::*;

const CASES: usize = 640;
const LARGE_SAMPLES: [usize; 5] = [131, 200, 999, 1000, 1001];

// eci_fast_check.py: def wilson_exact(correct, n)
fn ratio(v: &Fraction) -> Value {
    Value::Array(vec![
        s(&v.numerator().lexeme()),
        s(&v.denominator().lexeme()),
    ])
}

#[test]
// eci_fast_check.py: def statistics(correct, n, chance)
fn statistics_integer_overflow() {
    let cases = [153, 154, 155, 308, 309].map(|power| {
        Value::Array(vec![
            num(1),
            Value::Integer(format!("1{}", "0".repeat(power))),
            Value::Null,
        ])
    });
    parity("statistics", &cases, |v| statistics(&v[0], &v[1], &v[2]));
}

#[test]
// eci_fast_check.py: def statistics(correct, n, chance)
fn probability_and_exact_intervals() {
    let mut rng = XorShift64Star::new(0xcafe901);
    let mut scales = Vec::new();
    let mut stats = Vec::new();
    let mut wilson = Vec::new();
    let mut tails = Vec::new();
    for i in 0..CASES {
        let mut n = num(1 + rng.below(10_000));
        let mut c = num(rng.below(count(&n) + 1));
        match i % 13 {
            0 => c = num(0),
            1 => c = n.clone(),
            2 => {
                n = Value::Integer("9007199254740993".into());
                c = num(rng.below(10_000));
            }
            3 => {
                n = Value::Integer(format!("1{}", "0".repeat(40)));
                c = n.clone();
            }
            _ => (),
        }
        let exact = if i % 37 == 0 {
            Value::Bool(rng.below(2) == 0)
        } else {
            c.clone()
        };
        wilson.push(Value::Array(vec![exact, n.clone()]));
        let chance = match i % 12 {
            0 => Value::Null,
            1 => s("0"),
            2 => s("0.25"),
            3 => s("0.50"),
            4 => s("0.999999999999999999999999999975"),
            5 => Value::Float(rng.below(10_000) as f64 / 10_000.0),
            6 => s("1"),
            7 => Value::Bool(false),
            8 => num(0),
            9 => s("01"),
            _ => s(&format!("0.{:019}", rng.next_u64())),
        };
        let p = match rng.below(12) {
            0 => Value::Null,
            1 => num(1),
            2 => Value::Bool(false),
            3 => Value::Float(-0.0),
            4 => Value::Float(1.5),
            5 => Value::Float(f64::from_bits(1)),
            _ => Value::Float(rng.next_u64() as f64 / u64::MAX as f64),
        };
        scales.push(Value::Array(vec![p, chance.clone()]));
        match rng.below(20) {
            0 => n = num(0),
            1 => c = Value::Float(0.0),
            2 => {
                n = num(0);
                c = num(0);
            }
            3 => n = Value::integer(-1),
            _ => (),
        }
        stats.push(Value::Array(vec![c, n, chance]));
        let planned = rng.below(31);
        tails.push(Value::Array(vec![
            num(rng.below(planned + 2)),
            num(planned),
            s(rng.choice(&["0", "0.5", "0.25", "1", "0.75", "0.01", "0.96"])),
        ]));
    }
    for n in LARGE_SAMPLES {
        for c in [0, 1, n / 2, n / 2 + 1, 3 * n / 5, n - 1, n] {
            stats.push(Value::Array(vec![num(c), num(n), s("0.5")]));
            wilson.push(Value::Array(vec![num(c), num(n)]));
            for chance in ["0.5", "0.25"] {
                tails.push(Value::Array(vec![num(c), num(n), s(chance)]));
            }
        }
    }
    parity("normalized", &scales, |v| normalized(&v[0], &v[1]));
    parity("statistics", &stats, |v| statistics(&v[0], &v[1], &v[2]));
    check_probabilities(&wilson, &tails);
}

// eci_fast_check.py: def wilson_exact(correct, n) and def binomial_upper_tail(correct, n, chance)
fn check_probabilities(wilson: &[Value], tails: &[Value]) {
    parity("wilson_exact", wilson, |v| {
        let (centre, half2) = wilson_exact(&v[0], &v[1]);
        Ok(Value::Array(vec![ratio(&centre), ratio(&half2)]))
    });
    parity_with(
        "def invoke(c, n, chance): return e.binomial_upper_tail(c, n, e.Fraction(chance))",
        tails,
        |v| {
            Ok(ratio(&binomial_upper_tail(
                count(&v[0]) as u64,
                count(&v[1]) as u64,
                &frac(&v[2]),
            )))
        },
    );
}

// eci_fast_check.py: def mcnemar(candidate, baseline, alpha="0.05", expected_ids=None) and def fit_gate(model, pre, provenance)
fn large_sample_cases<const N: usize>(script: &str, groups: [&str; N]) -> [Vec<Value>; N] {
    let cases = oracle(script, &LARGE_SAMPLES.map(num));
    groups.map(|key| {
        cases
            .iter()
            .flat_map(|v| array(at(v, key)).iter().cloned())
            .collect()
    })
}

#[test]
// eci_fast_check.py: def mcnemar(candidate, baseline, alpha="0.05", expected_ids=None) and def post_check(evidence, **thresholds)
fn exact_large_sample_boundaries() {
    let [paired, post, edges] = large_sample_cases(
        r#"
def check(n):
    def outcomes(wins):
        candidate = {str(i): i < wins for i in range(n)}
        return candidate, {k: not v for k, v in candidate.items()}

    correct = 3 * n // 5
    candidate, baseline = outcomes(correct)
    row = dict(planned=n, attempted=n, correct=correct, parsed=n, errors=0, truncations=0,
               chance="0.5", answer_options=2, top_answer_count=correct, unknown_finish=0)
    paired = [[candidate, baseline, "0.05"], [*outcomes(n), "0.05"], [*outcomes(n // 2), "0.05"]]
    post = [[[row], {}, "0.05"]]
    scaled = e.binomial_upper_tail(correct, n, e.Fraction(1, 2)) * 10**n
    assert scaled.denominator == 1
    for delta in (-1, 0, 1):
        alpha = f"0.{scaled.numerator + delta:0{n}d}"
        two_sided = f"0.{2 * scaled.numerator + delta:0{n}d}"
        paired.extend([[candidate, baseline, two_sided], [baseline, candidate, two_sided]])
        post.append([[row], {}, alpha])

    def first_passing(options, paired=False):
        denominator = options**n
        tail = 0
        for wins in range(n, -1, -1):
            tail += e.math.comb(n, wins) * (options - 1)**(n - wins)
            outside = 40 * tail >= denominator if paired else 20 * tail > denominator
            if outside:
                return wins + 1

    paired_edge = first_passing(2, paired=True)
    for wins in (paired_edge - 1, paired_edge):
        a, b = outcomes(wins)
        paired.extend([[a, b, "0.05", list(a)], [b, a, "0.05", list(a)]])
    edges = []
    for options, chance in ((2, "0.5"), (4, "0.25")):
        edge = first_passing(options)
        for wins in (edge - 1, edge):
            edges.append([wins, n, chance])
            evidence = dict(row, correct=wins, chance=chance, answer_options=options)
            post.append([[evidence], {}, "0.05"])

    _, half_squared = e.wilson_exact(correct, n)
    width = e.math.isqrt(4 * half_squared.numerator * 10**80 // half_squared.denominator)
    for edge in (width, width + 1):
        post.append([[row], dict(max_interval_width=f"0.{edge:040d}"), "0.05"])
    for delta in (0, 1):
        for key, divisor in (("errors", 100), ("truncations", 20)):
            evidence = dict(row, parsed=n - n // 10)
            evidence[key] = n // divisor + delta
            post.append([[evidence], {}, "0.05"])
        post.append([[dict(row, parsed=n - n // 10 - delta)], {}, "0.05"])
        post.append([[dict(row, attempted=n - delta, parsed=n - delta, chance="0")], {}, "0.05"])
        post.append([[dict(row, top_answer_count=(9 * n + 9) // 10 - delta, chance="0")], {}, "0.05"])
    return dict(paired=paired, post=post, edges=edges)
"#,
        ["paired", "post", "edges"],
    );
    assert_eq!(edges.len(), 4 * LARGE_SAMPLES.len());
    let intervals = edges
        .iter()
        .map(|v| Value::Array(array(v)[..2].to_vec()))
        .collect::<Vec<_>>();
    check_probabilities(&intervals, &edges);
    assert_eq!(paired.len(), 13 * LARGE_SAMPLES.len());
    assert_eq!(post.len(), 20 * LARGE_SAMPLES.len());
    parity("mcnemar", &paired, |v| {
        mcnemar(&v[0], &v[1], &v[2], v.get(3).unwrap_or(&Value::Null))
    });
    parity_with(
        "def invoke(evidence, options, alpha): return e.post_check(evidence, alpha=alpha, **options)",
        &post,
        |v| post_check(&v[0], &v[1], &v[2], &Value::Null),
    );
    parity_with(
        "def invoke(evidence, options, alpha): return e._post_check_v1(evidence, alpha=alpha, **options)",
        &post,
        |v| _post_check_v1(&v[0], &v[1], &v[2], &Value::Null),
    );
}

#[test]
// eci_fast_check.py: def run_check(plan, datasets, answer, **kwargs) and def validate_record(record, _seen=())
fn large_sample_time_boundaries() {
    let cases = oracle(
        r#"
import test_eci_fast_check_run_check_golden as g
template = json.loads(g.CORPUS.read_text(encoding="utf-8"))["cases"][0]
def check(n):
    dataset = dict(arc=dict(items=[dict(id=str(i), question="fixture", answer="A") for i in range(n)]))
    results = []
    for delta in (-1, 0, 1):
        budget = f"0.{3 * 10**(n - 1) + delta:0{n}d}"
        plan = e.make_plan(dataset, count=n, wall_budget_s=budget)
        inputs = dict(template["input"], plan=plan, datasets=dataset, created_at="2026-11-12T12:00:00+00:00")
        evidence = template["runs"][0]["default_answer"]["return"]
        clock = iter([0, 0, 0.3])
        record = e.run_check(answer=lambda row: evidence, clock=lambda: next(clock, 1), **inputs)
        assert record["benchmarks"][0]["attempted"] == (delta > 0)
        wall = e.math.nextafter(0.999999, delta) if delta else 0.999999
        results.append([inputs, evidence, record, wall])
    return results
"#,
        &LARGE_SAMPLES.map(num),
    );
    let mut records = Vec::new();
    for case in &cases {
        for entry in array(case).iter().map(array) {
            let inputs = &entry[0];
            let mut ticks = [num(0), num(0), Value::Float(0.3)].into_iter();
            let mut clock = || ticks.next().unwrap_or_else(|| num(1));
            let mut answer = |_: &mut [Value], _: Value| Ok(entry[1].clone());
            let callbacks = RunCallbacks {
                answer: Adapter {
                    signature: AdapterSignature::Legacy,
                    callback: &mut answer,
                },
                score: None,
                clock: Some(&mut clock),
                checkpoint: None,
            };
            let mut record = run_check(
                at(inputs, "plan"),
                at(inputs, "datasets"),
                inputs,
                callbacks,
            )
            .unwrap();
            assert_eq!(canonical(&record), canonical(&entry[2]));
            record.set("wall_time_s", entry[3].clone());
            record.set("record_id", s(&digest(&without(&record, "record_id"))));
            records.push(Value::Array(vec![record]));
        }
    }
    assert_eq!(records.len(), 3 * LARGE_SAMPLES.len());
    parity("validate_record", &records, |args| {
        validate_record(&args[0]).cloned()
    });
}

#[test]
// eci_fast_check.py: def mcnemar(candidate, baseline, alpha="0.05", expected_ids=None)
fn paired_tests() {
    let mut rng = XorShift64Star::new(0x3c218226);
    let mut cases = Vec::new();
    for i in 0..CASES {
        let mut a = Value::object(vec![]);
        let mut b = Value::object(vec![]);
        let mut planned = Vec::new();
        let mut alpha = s(rng.choice(&["0.05", "0.01", "0.5", "0.001"]));
        let n = if i % 20 == 0 {
            alpha = s("0.03125");
            6
        } else {
            rng.below(70)
        };
        for j in 0..n {
            let id = format!("row😀{j}");
            let yes = i % 4 == 0 || rng.below(2) == 0;
            let other = i % 4 != 0 && rng.below(2) == 0;
            a.set(&id, Value::Bool(yes));
            b.set(&id, Value::Bool(other));
            planned.push(s(&id));
        }
        if i % 20 != 0 {
            match rng.below(14) {
                0 => a.set("stray", Value::Bool(true)),
                1 => b.set("row😀0", Value::Null),
                2 => a.set("bad", num(0)),
                3 => a.set(" ", Value::Bool(false)),
                4 => alpha = s("1"),
                5 => planned.extend([num(1), Value::Float(1.0), Value::Bool(true), Value::Null]),
                6 => planned.push(s("new")),
                7 => b = Value::Array(vec![]),
                _ => (),
            }
        }
        let expected = if rng.below(4) == 0 {
            Value::Null
        } else {
            Value::Array(planned)
        };
        cases.push(Value::Array(vec![a, b, alpha, expected]));
    }
    parity("mcnemar", &cases, |v| mcnemar(&v[0], &v[1], &v[2], &v[3]));
}

#[test]
// eci_fast_check.py: def mcnemar(candidate, baseline, alpha="0.05", expected_ids=None)
fn nonfinite_expected_ids() {
    let inf = f64::INFINITY;
    let nan = f64::NAN;
    let cases = [
        vec![inf],
        vec![-inf],
        vec![nan],
        vec![nan, nan],
        vec![inf, inf, -inf, -inf, nan, nan],
    ]
    .into_iter()
    .map(|ids| {
        Value::Array(vec![Value::Array(
            ids.into_iter().map(Value::Float).collect(),
        )])
    })
    .collect::<Vec<_>>();
    parity_with(
        r#"
def invoke(ids):
    distinct = [float("nan") if e.math.isnan(x) else x for x in ids]
    return e.mcnemar({}, {}, expected_ids=distinct)
"#,
        &cases,
        |v| {
            mcnemar(
                &Value::object(vec![]),
                &Value::object(vec![]),
                &s("0.05"),
                &v[0],
            )
        },
    );
}

// eci_fast_check.py: def decision(base, reasons, inputs, advisory, order)
fn advisory(rng: &mut XorShift64Star, order: &[&str]) -> Value {
    let mut value = Value::object(vec![
        ("decision", s(rng.choice(order))),
        ("reasons", Value::Array(vec![s("caution")])),
    ]);
    match rng.below(16) {
        0 => value.set("decision", s("invalid")),
        1 => value.set("reasons", Value::Null),
        2 => value.set("reasons", Value::Array(vec![s(" ")])),
        3 => value.set("extra", num(1)),
        4..=9 => value = Value::Null,
        _ => (),
    }
    value
}

#[test]
// eci_fast_check.py: def pre_check(file_size_bytes, quantization, available_memory_bytes, safety_margin, advisory)
fn fit_and_advice() {
    let mut rng = XorShift64Star::new(0x31a173);
    let mut pre = Vec::new();
    let mut decisions = Vec::new();
    let mut gates = Vec::new();
    let order = ["CHECK", "UNKNOWN", "SKIP"];
    for i in 0..CASES {
        let bytes = num(1 + rng.below(10_000));
        let mut inputs = Value::object(vec![
            ("file_size_bytes", bytes.clone()),
            ("quantization", s("Q4")),
            ("available_memory_bytes", Value::Null),
        ]);
        let model = Value::object(vec![("name", s("model"))]);
        let mut evidence = Value::object(vec![
            ("statement", s(ALREADY_LOADED_STATEMENT)),
            ("served_model", s("model")),
            (
                "served_model_source",
                s(rng.choice(&["/props model.id", "/props model_alias"])),
            ),
            ("advertised_models", num(1)),
            ("n_ctx", num(1 + rng.below(4096))),
            ("total_slots", num(1 + rng.below(10))),
            ("slots_idle", Value::Bool(true)),
            (
                "is_sleeping",
                if i % 2 == 0 {
                    Value::Null
                } else {
                    Value::Bool(false)
                },
            ),
            (
                "evidence_sources",
                Value::Array(vec![s("/props"), s("/slots"), s("/v1/models")]),
            ),
            ("file_size_bytes", bytes.clone()),
            ("file_size_source", s("operator-stated")),
            ("file_sha256_source", s("server-reported")),
            ("quantization_source", s("operator-stated")),
        ]);
        if i % 2 == 0 {
            let key = rng.choice(pairs(&evidence)).0.clone();
            evidence.set(&key, Value::Bool(false));
        }
        let mut proof = Value::object(vec![
            ("fit_gate", s("already_loaded")),
            ("already_loaded", evidence),
        ]);
        let mut local = Value::object(vec![
            ("decision", s("UNKNOWN")),
            ("local_decision", s("UNKNOWN")),
            ("inputs", inputs.clone()),
        ]);
        match rng.below(14) {
            0 => proof.set("available_memory_source", s("known")),
            1 => proof.set("fit_gate", s("unrecognized")),
            2 => proof = Value::Null,
            3 => proof.set("already_loaded", Value::Null),
            4 => local.set("decision", s("CHECK")),
            5 => local.set("local_decision", s("SKIP")),
            _ => (),
        }
        gates.push(Value::Array(vec![model, local, proof]));
        inputs.set("available_memory_bytes", num(rng.below(20_000)));
        match rng.below(16) {
            0 => inputs.set("file_size_bytes", num(0)),
            1 => inputs.set("available_memory_bytes", Value::Null),
            2 => inputs.set("quantization", s(" ")),
            3 => inputs.set("safety_margin", s("1")),
            4 => inputs.set("safety_margin", s("0")),
            5 => inputs.set("file_size_bytes", Value::Null),
            6 => {
                inputs.set("file_size_bytes", num(3));
                inputs.set("available_memory_bytes", num(4));
            }
            7 => inputs.set("safety_margin", s("0.99999999999999999999")),
            _ => (),
        }
        let advice = advisory(&mut rng, &order);
        pre.push(Value::Array(vec![inputs.clone(), advice.clone()]));
        decisions.push(Value::Array(vec![
            s(rng.choice(&order)),
            Value::Array(vec![s("estimate")]),
            inputs,
            advice,
            Value::Array(order.map(s).to_vec()),
        ]));
    }
    parity("decision", &decisions, |v| {
        decision(&v[0], &v[1], &v[2], &v[3], &v[4])
    });
    parity_with(
        "def invoke(inputs, advisory): return e.pre_check(**inputs, advisory=advisory)",
        &pre,
        |v| pre_check(&v[0], &v[1]),
    );
    parity("fit_gate", &gates, |v| fit_gate(&v[0], &v[1], &v[2]).map(s));
}

#[test]
// eci_fast_check.py: def fit_gate(model, pre, provenance)
fn large_fit_gate_boundaries() {
    let [gates, estimates] = large_sample_cases(
        r#"
def check(n):
    size = 3 * 2**n
    pre = e.pre_check(size, "Q4", None)
    evidence = dict(statement=e.ALREADY_LOADED_STATEMENT, served_model="model",
                    served_model_source="/props model.id", advertised_models=1,
                    n_ctx=n, total_slots=n, slots_idle=True, is_sleeping=False,
                    evidence_sources=e.ALREADY_LOADED_SOURCES, file_size_source="operator-stated",
                    file_sha256_source="server-reported", quantization_source="operator-stated")
    gate, estimates = [], []
    for delta in (-1, 0, 1):
        stated = dict(evidence, file_size_bytes=size + delta)
        gate.append([dict(name="model"), pre, dict(fit_gate="already_loaded", already_loaded=stated)])
        estimates.append([dict(file_size_bytes=size + delta, quantization="Q4", available_memory_bytes=4 * 2**n)])
    return dict(gate=gate, estimates=estimates)
"#,
        ["gate", "estimates"],
    );
    assert_eq!(gates.len(), 3 * LARGE_SAMPLES.len());
    assert_eq!(estimates.len(), 3 * LARGE_SAMPLES.len());
    parity("fit_gate", &gates, |v| fit_gate(&v[0], &v[1], &v[2]).map(s));
    parity_with(
        "def invoke(inputs): return e.pre_check(**inputs)",
        &estimates,
        |v| pre_check(&v[0], &Value::Null),
    );
}

#[test]
// eci_fast_check.py: def identity(model, hardware, settings)
fn manifests_and_hardware() {
    let mut rng = XorShift64Star::new(0x6677_38bc);
    let mut identity_cases = Vec::new();
    let mut settings_cases = Vec::new();
    let mut hardware_cases = Vec::new();
    for i in 0..CASES {
        let hex = s(&format!("{:064x}", rng.next_u64()));
        let mut model = Value::object(vec![
            ("name", s("model")),
            ("quantization", s("Q4")),
            ("file_sha256", hex.clone()),
            ("file_size_bytes", num(1 + rng.below(500))),
        ]);
        let mut hardware = Value::object(vec![
            ("machine_label", s(&format!("test-{}", rng.next_u64()))),
            ("cpu", s("cpu")),
            ("gpu", Value::object(vec![("name", s("GPU"))])),
            ("memory", s("shared")),
            ("runtime_build_id", s("1")),
        ]);
        let mut settings = Value::object(vec![
            ("scorer_id", s("score")),
            ("prompt_template_id", s("template")),
            ("backend", s("local")),
            ("backend_version", s("1")),
            ("temperature", Value::Float(0.15)),
            ("max_tokens", num(200)),
            ("ctx", num(256)),
            ("seed", num(rng.below(100_000))),
            ("stop", Value::Array(vec![s("end")])),
            ("system_message", s("")),
            ("n_epochs", num(1)),
        ]);
        let bad = rng
            .choice(&[
                Value::Null,
                num(0),
                Value::Bool(false),
                s(" "),
                Value::Array(vec![num(0)]),
            ])
            .clone();
        match i % 12 {
            0 => {
                let key = rng.choice(pairs(&model)).0.clone();
                model.set(&key, bad);
            }
            1 => {
                let key = rng.choice(pairs(&hardware)).0.clone();
                hardware.set(&key, bad);
            }
            2 | 3 => {
                let key = rng.choice(pairs(&settings)).0.clone();
                settings.set(&key, bad);
            }
            4 => hardware.set("memory_bytes", bad),
            5 => settings.set("n_epochs", num(2)),
            6 => settings = Value::Null,
            7 => hardware = without(&hardware, "memory"),
            8 => {
                settings.set("prompt_template", model.clone());
                settings.set("prompt_template_sha256", s(&digest(&model)));
            }
            9 => {
                settings.set("prompt_template", model.clone());
                settings.set("prompt_template_sha256", hex);
            }
            _ => (),
        }
        settings_cases.push(Value::Array(vec![settings.clone()]));
        hardware_cases.push(Value::Array(vec![hardware.clone()]));
        identity_cases.push(Value::Array(vec![model, hardware, settings]));
    }
    parity("hardware_known", &hardware_cases, |v| {
        Ok(Value::Bool(hardware_known(&v[0])))
    });
    parity("settings_known", &settings_cases, |v| {
        Ok(Value::Bool(settings_known(&v[0])))
    });
    parity("identity", &identity_cases, |v| {
        identity(&v[0], &v[1], &v[2]).map(|_| Value::Null)
    });
}

// eci_fast_check.py: def validate_observation(o)
fn observation(rng: &mut XorShift64Star, id: usize) -> Value {
    let kind = *rng.choice(&["correct", "wrong", "truncated_empty", "unparsed", "error"]);
    let parsed = matches!(kind, "correct" | "wrong") || kind == "error" && rng.below(3) == 0;
    let cut = kind == "truncated_empty" || parsed && rng.below(3) == 0;
    let finish = if cut {
        s("length")
    } else if rng.below(3) == 0 {
        Value::Null
    } else {
        s("stop")
    };
    let error = if kind == "error" {
        s(rng.choice(&["TimeoutError", "ValueError"]))
    } else {
        Value::Null
    };
    let answer = if parsed {
        s(rng.choice(&["A", "B", "答", "😀"]))
    } else {
        Value::Null
    };
    let seconds = match rng.below(12) {
        0 => Value::Null,
        1 => num(0),
        2 => num(rng.below(100)),
        3 => Value::Float(1e17),
        _ => Value::Float(rng.below(1000) as f64 / 13.0),
    };
    let tokens = if rng.below(12) == 0 {
        Value::Null
    } else {
        num(rng.below(1024))
    };
    let mut value = Value::object(vec![
        ("item_id", s(&format!("i{id}"))),
        ("outcome", s(kind)),
        ("parsed", Value::Bool(parsed)),
        ("correct", Value::Bool(kind == "correct")),
        ("answer_value", answer),
        ("error", error),
        ("finish_reason", finish),
        ("cut_off", Value::Bool(cut)),
        ("prompt_tokens", num(rng.below(2048))),
        ("completion_tokens", tokens),
        ("seconds", seconds),
    ]);
    if rng.below(2) == 0 {
        value.set("attempts", num(1 + rng.below(3)));
    }
    if rng.below(2) == 0 {
        value.set("parse_rule", if parsed { s("rule") } else { Value::Null });
    }
    if rng.below(2) == 0 {
        value.set("parsed_unit", s("unit"));
    }
    value
}

#[test]
// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn observations_and_summaries() {
    let mut rng = XorShift64Star::new(0x2345_abc0);
    let mut observations = Vec::new();
    let mut summaries = Vec::new();
    let mut pairs_cases = Vec::new();
    for i in 0..CASES {
        let mut value = observation(&mut rng, i);
        match rng.below(12) {
            0..=4 => {
                let key = rng.choice(pairs(&value)).0.clone();
                value.set(
                    &key,
                    rng.choice(&[s(" "), Value::Null, num(0), Value::Bool(false)])
                        .clone(),
                );
            }
            5 => value.set("answer_value", s(&"😀".repeat(129))),
            6 => value.set("answer_value", s("ab\tcd")),
            7 => value.set("finish_reason", s("sample.limit")),
            8 => value.set("attempts", num(0)),
            9 => value = without(&value, "correct"),
            _ => (),
        }
        observations.push(Value::Array(vec![value]));
        let n = 1 + rng.below(14);
        let rows = Value::Array(
            (0..rng.below(n + 1))
                .map(|j| observation(&mut rng, j))
                .collect(),
        );
        let chance = rng
            .choice(&[s("0.25"), s("0"), Value::Null, s("0.50"), s("1")])
            .clone();
        let spec = Value::object(vec![
            ("benchmark", s("bench")),
            (
                "item_ids",
                Value::Array((0..n).map(|j| s(&format!("i{j}"))).collect()),
            ),
            ("chance", chance),
        ]);
        pairs_cases.push(Value::Array(vec![Value::object(vec![(
            "observations",
            rows.clone(),
        )])]));
        summaries.push(Value::Array(vec![
            spec,
            rows,
            num(rng.below(1_000)),
            s(rng.choice(&["complete", "budget", "pre", "errors"])),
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
    parity("outcomes", &pairs_cases, |v| Ok(outcomes(&v[0])));
    parity("_outcomes_v1", &pairs_cases, |v| Ok(_outcomes_v1(&v[0])));
}

// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn summary_inputs(seconds: Vec<Value>, tokens: Value, attempts: Value) -> Value {
    let mut ids = Vec::new();
    let mut rows = Vec::new();
    for (i, time) in seconds.into_iter().enumerate() {
        let id = s(&i.to_string());
        ids.push(id.clone());
        rows.push(Value::object(vec![
            ("item_id", id),
            ("outcome", s("correct")),
            ("correct", Value::Bool(true)),
            ("parsed", Value::Bool(true)),
            ("answer_value", s("A")),
            ("error", Value::Null),
            ("finish_reason", s("stop")),
            ("cut_off", Value::Bool(false)),
            ("prompt_tokens", num(0)),
            ("completion_tokens", tokens.clone()),
            ("seconds", time),
            ("attempts", attempts.clone()),
        ]));
    }
    let spec = Value::object(vec![
        ("benchmark", s("bench")),
        ("item_ids", Value::Array(ids)),
        ("chance", Value::Null),
    ]);
    Value::Array(vec![spec, Value::Array(rows), num(1), s("complete")])
}

#[test]
// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn summary_large_integer_seconds() {
    let big = Value::integer(10_i128.pow(20));
    let step = Value::Float(5000.0);
    let cases = [
        summary_inputs(
            vec![big.clone(), step.clone(), step.clone(), step.clone()],
            num(1),
            num(1),
        ),
        summary_inputs(
            vec![Value::Float(1.0), big, step.clone(), step],
            num(1),
            num(1),
        ),
    ];
    parity("summarize", &cases, |v| {
        summarize(&v[0], &v[1], &v[2], &v[3])
    });
    parity("_summarize_v1", &cases, |v| {
        _summarize_v1(&v[0], &v[1], &v[2], &v[3])
    });
}

#[test]
// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn summary_integer_overflow() {
    let n = Value::Integer(format!("1{}", "0".repeat(308)));
    let cases = [
        summary_inputs(
            vec![Value::Float(1.0), Value::Float(1.0)],
            n.clone(),
            num(1),
        ),
        summary_inputs(
            vec![n.clone(), n.clone(), Value::Float(1.0)],
            num(1),
            num(1),
        ),
        summary_inputs(vec![num(1), num(1)], n.clone(), num(1)),
        summary_inputs(vec![num(0), num(1)], n, num(1)),
    ];
    parity("summarize", &cases, |v| {
        summarize(&v[0], &v[1], &v[2], &v[3])
    });
    parity("_summarize_v1", &cases, |v| {
        _summarize_v1(&v[0], &v[1], &v[2], &v[3])
    });
}

#[test]
// eci_fast_check.py: def summarize(spec, observations, wall_time_s, stop_reason)
fn summary_boolean_attempts() {
    let cases = [summary_inputs(vec![num(1)], num(1), Value::Bool(true))];
    parity("summarize", &cases, |v| {
        summarize(&v[0], &v[1], &v[2], &v[3])
    });
    parity(
        "validate_observation",
        &[array(&cases[0])[1].clone()],
        |v| validate_observation(&v[0]).map(|()| Value::Null),
    );
}

#[test]
// eci_fast_check.py: def post_check(evidence, min_coverage, max_interval_width, max_error_rate, max_truncation_rate, max_unparsed_rate, alpha, advisory)
fn admission_policies() {
    let mut rng = XorShift64Star::new(0x5678_bac0);
    let mut tests = Vec::new();
    for i in 0..CASES {
        let mut evidence = Vec::new();
        if i % 16 == 0 {
            let errors = rng.below(3);
            let truncations = 4 + rng.below(3);
            evidence.push(Value::object(vec![
                ("planned", num(100)),
                ("attempted", num(100)),
                ("correct", num(70 + rng.below(15))),
                ("parsed", num(90)),
                ("errors", num(errors)),
                ("truncations", num(truncations)),
                ("chance", s("0.25")),
                ("answer_options", num(4)),
                ("top_answer_count", num(64)),
                ("unknown_finish", num(0)),
            ]));
            tests.push(Value::Array(vec![
                Value::Array(evidence),
                Value::object(vec![]),
                s("0.05"),
                Value::Null,
            ]));
            continue;
        }
        for _ in 0..rng.below(4) {
            let n = 1 + rng.below(40);
            let planned = if i % 11 == 0 { 100 } else { n };
            let attempted = if rng.below(4) == 0 {
                rng.below(planned)
            } else {
                planned
            };
            let parsed = if i % 5 == 0 {
                attempted
            } else {
                rng.below(attempted + 1)
            };
            let correct = if i % 5 == 0 {
                parsed
            } else {
                rng.below(parsed + 1)
            };
            let errors = if rng.below(3) == 0 {
                rng.below(attempted - parsed + 1)
            } else {
                0
            };
            let top = if parsed > 0 { 1 + rng.below(parsed) } else { 0 };
            let chance = rng
                .choice(&[Value::Null, s("0"), s("0.5"), s("0.25")])
                .clone();
            let mut row = Value::object(vec![
                ("planned", num(planned)),
                ("attempted", num(attempted)),
                ("correct", num(correct)),
                ("parsed", num(parsed)),
                ("errors", num(errors)),
                ("truncations", num(rng.below(attempted - parsed + 1))),
                ("chance", chance),
                ("answer_options", num(4)),
                ("top_answer_count", num(top)),
                ("unknown_finish", num(rng.below(2).min(attempted))),
            ]);
            match rng.below(15) {
                0 => row.set("planned", num(0)),
                1 => row.set("chance", s("1")),
                2 => row.set("errors", num(attempted)),
                3 => row.set("correct", Value::Bool(false)),
                4 => row.set("answer_options", Value::Null),
                _ => (),
            }
            evidence.push(row);
        }
        let mut options = Value::object(vec![]);
        if rng.below(2) == 0 {
            let (key, _) = rng.choice(STANDARD_POST);
            options.set(
                key,
                s(rng.choice(&["0.5", "0.01", "0", "1", "0.10", "0.999999999999999999999"])),
            );
        }
        let alpha = s(rng.choice(&["0.05", "0.05", "0.01", "0.5", "0.001", "1"]));
        let advice = advisory(&mut rng, &["ADMIT", "UNKNOWN", "REJECT"]);
        tests.push(Value::Array(vec![
            Value::Array(evidence),
            options,
            alpha,
            advice,
        ]));
    }
    parity_with(
        "def invoke(evidence, options, alpha, advisory): return e.post_check(evidence, alpha=alpha, advisory=advisory, **options)",
        &tests, |v|post_check(&v[0],&v[1],&v[2],&v[3]),
    );
    parity_with(
        "def invoke(evidence, options, alpha, advisory): return e._post_check_v1(evidence, alpha=alpha, advisory=advisory, **options)",
        &tests, |v|_post_check_v1(&v[0],&v[1],&v[2],&v[3]),
    );
}
