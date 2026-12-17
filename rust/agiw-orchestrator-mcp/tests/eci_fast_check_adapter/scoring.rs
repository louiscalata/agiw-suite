use super::eci_job_support::oracle;
use super::fuzz_support::{soup, XorShift64Star};
use agiw_orchestrator_mcp::eci_fast_check::values::*;
use agiw_orchestrator_mcp::eci_fast_check_adapter::*;
use agiw_orchestrator_mcp::json::{self, Value};
use Value::{Array, Bool, Float, Null, String as Text};

#[derive(Default)]
struct Cases {
    calls: Vec<Value>,
    actual: Vec<Value>,
}

impl Cases {
    // eci_fast_check_adapter.py: def parse_answer(content, row, benchmark)
    fn add(&mut self, name: &str, args: &[&Value], result: AdapterResult<Value>) {
        let mut call = vec![s(name)];
        call.extend(args.iter().copied().cloned());
        self.calls.push(Array(call));
        self.actual.push(Array(match result {
            Ok(value) => vec![s("ok"), value],
            Err(error) => vec![s(error.class), s(error.code()), s(error.message)],
        }));
    }

    // eci_fast_check_adapter.py: def parse_answer(content, row, benchmark)
    fn verify(self) {
        let expected = oracle(
            include_str!("../eci_fast_check_adapter_scoring.pyfragment"),
            &self.calls,
        );
        for ((call, want), got) in self.calls.iter().zip(expected).zip(self.actual) {
            assert_eq!(got, want, "{call:?}");
        }
    }
}

// eci_fast_check_adapter.py: def validate_base_url(url)
fn fuzz() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(384, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

#[test]
// eci_fast_check_adapter.py: def validate_base_url(url)
fn endpoint_and_public_facts() {
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let ports = [
        "1", "65535", "0", "65536", "0009", "-1", "a", "", ":", "1?", "1#", "1/other", "1/v1",
        "1/v1/", "1/", "1\n",
    ];
    let names = [
        "Q4_K - Medium",
        "q3_k - SMALL",
        "q5_k - large",
        "IQ4_XS - 4.25 bpw",
        "a - 1 bpw ternary",
        "Q4-K",
        "Q_7 - 2. bpw",
        "  vendor/model-8:tag",
        "vendor/model-8:tag",
        "serial",
        "with_uUid",
        "device-id",
        "deviceid",
        "DeviceXID",
        "deviceXXID",
        "Hostname",
        "a1.2.30.4z",
        "1234.2.3",
        "file.local.",
        "unit.LAN",
        "test.home",
        "::",
        "0123456789abcdef",
        "A_B",
        ".",
        "unit..name",
        "unit 4 (CPU), 3.5",
        "abc+123",
        "unit@address",
        "  ",
        "🦀",
        "\u{1c}word\u{85}",
    ];
    for index in 0..64 + count {
        let (url, value) = if index < 64 {
            let url = match index {
                0..=15 => format!("http://127.0.0.1:{}", ports[index]),
                16..=23 => format!("http://127.0.0.1:{}", PROTECTED_PORTS[index - 16]),
                24..=31 => format!(
                    "{}:99",
                    [
                        "http://user@127.0.0.1",
                        "https://127.0.0.1",
                        "http://127.1",
                        "http://[::1]",
                        "http://[",
                        "HTTP://127.0.0.1",
                        " http://127.0.0.1",
                        "http://127.0.0.1\u{FF1A}"
                    ][index - 24]
                ),
                32 | 33 => format!("http://127.0.0.1:{}", "0".repeat(4300 + index - 32)),
                _ => format!("http://127.0.0.1:{}/v1", index),
            };
            let value = match index {
                0..=31 => s(names[index]),
                32 => Null,
                33 => Bool(false),
                34 => num(10),
                35 => Array(vec![]),
                36..=41 => s("x".repeat([127, 128, 129, 255, 256, 257][index - 36])),
                _ => s(names[index - 32]),
            };
            (url, value)
        } else {
            let port = rng.below(70000);
            let suffix = if rng.below(2) == 0 {
                soup(&mut rng, 4)
            } else {
                rng.choice(&["/v1", "/v1/", "/", "", "#", "?"]).to_string()
            };
            let name = format!("{}{}", rng.choice(&names), soup(&mut rng, 3));
            (format!("http://127.0.0.1:{port}{suffix}"), s(&name))
        };
        cases.add(
            "validate_base_url",
            &[&s(&url)],
            validate_base_url(&url)
                .map(|(host, port, prefix)| Array(vec![s(host), num(port.into()), s(prefix)])),
        );
        cases.add("model_name", &[&value], model_name(&value).map(s));
        cases.add("safe_text", &[&value], Ok(safe_text(&value)));
        cases.add(
            "quantization_name",
            &[&value],
            Ok(quantization_name(&value)),
        );
    }
    cases.verify();
}

#[test]
// eci_fast_check_adapter.py: def agreed_memory(sources, key, low)
fn hardware_evidence() {
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let readings = [
        Null,
        num(0),
        num(1),
        num(2),
        Bool(false),
        Value::integer(-1),
        Float(1.0),
        s("2"),
    ];
    let key = "available_memory_bytes";
    for index in 0..64 + count {
        let mut sources = Vec::new();
        for position in 0..(if index < 64 { 2 } else { rng.below(4) + 1 }) {
            let value = if index < 64 {
                readings[if position == 0 { index / 8 } else { index % 8 }].clone()
            } else {
                match rng.below(6) {
                    0 => num(rng.below(4)),
                    1 => Value::Integer("1".repeat(100)),
                    _ => rng.choice(&readings).clone(),
                }
            };
            let mut source = Value::object(vec![(key, value)]);
            if index >= 64 && rng.below(4) == 0 {
                source = Value::object(vec![("nested", Array(vec![source]))]);
            }
            sources.push(source);
        }
        let low = index % 2;
        let reading = get(&sources[0], key);
        let doc = match index % 5 {
            0 => Value::object(vec![("hardware", reading.clone())]),
            1 => Null,
            2 => sources[0].clone(),
            _ => Value::object(vec![("hardware", sources[0].clone())]),
        };
        cases.add("positive_int", &[reading], Ok(positive_int(reading)));
        cases.add("source_hardware", &[&doc], source_hardware(&doc));
        cases.add(
            "reported_memory",
            &[&sources[0], &s(key), &num(low)],
            reported_memory(&sources[0], key, low as i128),
        );
        let documents: Vec<_> = sources.iter().collect();
        cases.add(
            "reports_available_memory",
            &documents,
            Ok(Bool(reports_available_memory(&documents))),
        );
        let values = Array(sources);
        cases.add(
            "agreed_memory",
            &[&values, &s(key), &num(low)],
            agreed_memory(array(&values), key, low as i128),
        );
        cases.add(
            "first_reported",
            &[&values, &s(key)],
            Ok(first_reported(array(&values), key).clone()),
        );
    }
    cases.verify();
}

// eci_fast_check_adapter.py: def number_parts(text)
fn numeric_case(rng: &mut XorShift64Star) -> String {
    let mark = rng.choice(&[
        "Answer: ",
        "#### ",
        "**Final answer:** ",
        "work\n",
        "",
        "work\nAnswer: ",
        "",
    ]);
    let (left, right) = rng.choice(&[
        ("", ""),
        ("", ""),
        (r"\boxed{", "}"),
        (r"$$\boxed{", "}$$"),
        ("**", "**"),
        (r"\[", r"\]"),
    ]);
    let prefix = rng.choice(&["", "-", "+", "$-", "¥ ", "-£", "$--", r"\$", "+€ ", ""]);
    let mut digits = if rng.below(2) == 0 {
        rng.below(100000).to_string()
    } else {
        rng.choice(&[
            "1,000",
            "99,99",
            "00",
            "123,456,789",
            ".03",
            "2,00,00",
            "-1",
            "0.01",
            "1e9",
            "1.2.3",
            "1e-999999999999",
        ])
        .to_string()
    };
    if rng.below(3) == 0 {
        digits.push_str(&format!(".{:03}", rng.below(1000)));
    }
    if rng.below(2) == 0 {
        digits.push_str(&format!("e{}", rng.below(240) as i32 - 120));
    }
    let unit = rng.choice(&[
        "", " cents", " m", " g", "%", " M", " L", " €", " KG", " DollarS", " cent", "\u{a0}km",
        " item", "£", "answer",
    ]);
    let stop = rng.choice(&["", "", ".", ".."]);
    format!("{mark}{left}{prefix}{digits}{unit}{right}{stop}")
}

// eci_fast_check_adapter.py: def choices_for(row)
fn option_set(index: usize) -> Value {
    let choice =
        |label: &str, word: &str| Value::object(vec![("label", s(label)), ("text", s(word))]);
    match index {
        0 => Array(vec![]),
        1 => Array(vec![s("x"); 27]),
        2 => Bool(false),
        3 => Array(vec![s("one"), choice("A", "two")]),
        4 => Array(vec![choice("a", "one"), s("two")]),
        5 => Array(vec![s("one"), num(2)]),
        6 => Array(vec![s("one"), s("")]),
        7 => Array(vec![s("one"), Value::object(vec![("label", s("B"))])]),
        8 => Array(vec![s("A"), s("B"), s("A")]),
        9 => Array(vec![s("blue"), s("BLUE")]),
        10 => Array(vec![choice("1", "blue"), choice("2", "green")]),
        11 => Array(vec![s("C"), s("Straße"), s("red")]),
        _ => Array(vec![s("red"), s("blue"), s("green")]),
    }
}

// eci_fast_check_adapter.py: def resolve(candidate)
fn choice_case(rng: &mut XorShift64Star) -> String {
    let prefix = rng.choice(&[
        "",
        "Answer: A\n",
        "Answer: B\n",
        "Answer: blue\n",
        "first\n",
        "**Answer:** ",
        "Final answer: ",
        "Answer: ",
        "#### ",
    ]);
    let choice = rng.choice(&[
        "A",
        "B. blue",
        "(b)",
        "B) **blue**",
        "B. green",
        "B.",
        "blue",
        "RED.",
        "c",
        "red",
        "1",
        "2",
        "1) blue",
        "STRASSE",
        "A or B",
        "(A",
        "a)",
        "I",
        "ſ",
        "B.\n",
    ]);
    let tail = rng.choice(&["", "", "\nC", ".", " ", "\nFinal answer: b"]);
    format!("{prefix}{choice}{tail}")
}

#[test]
// eci_fast_check_adapter.py: def parse_answer(content, row, benchmark)
fn screening_answers() {
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let lone = json::loads_with_message(r#""\ud800""#).unwrap();
    cases.add("safe_text", &[&lone], Ok(safe_text(&lone)));
    let lone = lone.as_pystr().expect("string");
    let label = lone.repeat(12) + ": A";
    cases.add(
        "final_marker",
        &[&s(&label)],
        Ok(final_marker(&label).map_or(Null, s)),
    );
    for size in [128, 129] {
        let answer = lone.repeat(size);
        let row = Value::object(vec![("question", s("Q")), ("answer", s(&answer))]);
        let content = json::PyStr::from("Answer: ") + &answer;
        cases.add(
            "reference",
            &[&row, &s("short")],
            reference(&row, "short").map(Text),
        );
        cases.add(
            "parse_answer",
            &[&s(&content), &row, &s("short")],
            parse_answer(&content, &row, "short").map(|(value, rule)| Array(vec![value, rule])),
        );
    }
    let literal = json::PyStr::from("\u{d7ff}\u{10f800}");
    let row = Value::object(vec![
        ("question", s(&literal)),
        ("answer", s("B")),
        ("choices", Array(vec![s(&literal), s(lone)])),
    ]);
    for answer in [&literal, lone, &(literal.clone() + lone)] {
        let content = json::PyStr::from("**Answer:** ") + answer;
        let messages = Array(vec![Value::object(vec![("content", s(&content))])]);
        cases.add(
            "parse_answer",
            &[&s(&content), &row, &s("arc")],
            parse_answer(&content, &row, "arc").map(|(value, rule)| Array(vec![value, rule])),
        );
        cases.add(
            "prompt_size_estimate",
            &[&messages],
            prompt_size_estimate(&messages).map(num),
        );
    }
    cases.add(
        "prompt_for",
        &[&row, &s("arc")],
        prompt_for(&row, "arc", &Array(vec![])).map(Text),
    );
    let examples: [&str; 64] = [
        "",
        " ",
        "0",
        "-0.000",
        "2,125",
        "1.25e3",
        "1E101",
        "1.0e-100",
        "0.0e101",
        "1e-101",
        "1.000000000000000000000000000000001",
        "1,00",
        ".125",
        "1.2.3",
        "1.",
        "12..",
        "$12",
        "-$12",
        "£-12",
        "+€ 12",
        "$--12",
        "-$-12",
        "¥.125 cents",
        "12 Cents",
        "12 M",
        "12 g",
        "12 L",
        "12 metres",
        "12 Kilometers",
        "12%",
        "12 €",
        "12 dollars.",
        r"\boxed{\$12}",
        r"$$\boxed{12}$$",
        r"\[\boxed{12.}\]",
        r"$\boxed{12}\)",
        r"\boxed{\boxed{12}}",
        "work\n#### 12",
        "work\n12",
        "**Answer:** **12**",
        "Answer: B",
        "Final answer: (B).",
        "B. blue.",
        "B. green",
        "Answer: A\nAnswer: B",
        "Answer: blue\nFinal answer: b",
        "A\nC\n(b)",
        "Answer: B\nC",
        "B) __blue__",
        "Answer: __blue__",
        "A or B",
        "(B",
        "B)",
        "blue.",
        "Answer: 2",
        "1) blue",
        "Answer: ____",
        "\u{1c}#### 42\u{85}",
        "Anſwer: 12",
        "FİNAL ANSWER: B",
        "Answer: ",
        "1e0000000000000000000000000002",
        "0e99999999999999999999999",
        "0e-2147483648",
    ];
    for index in 0..64 + count {
        let input = if let Some(example) = examples.get(index) {
            String::from(*example)
        } else {
            match rng.below(7) {
                0 => soup(&mut rng, 12),
                1 => "1".repeat(rng.below(150)),
                _ => numeric_case(&mut rng),
            }
        };
        let value = s(&input);
        cases.add(
            "unwrap_formatting",
            &[&value],
            Ok(s(unwrap_formatting(&input))),
        );
        cases.add(
            "final_marker",
            &[&value],
            Ok(final_marker(&input).map_or(Null, s)),
        );
        let (token, rule) = numeric_final(&input).map_or((Null, Null), |(v, r)| (s(v), s(r)));
        cases.add("numeric_final", &[&value], Ok(Array(vec![token, rule])));
        let (number, unit) = number_parts(&input);
        cases.add("number_parts", &[&value], Ok(Array(vec![number, unit])));
        cases.add("number_answer", &[&value], Ok(number_answer(&input)));
        let multiple = if index < 64 {
            input.clone()
        } else {
            choice_case(&mut rng)
        };
        let short = if index < 64 {
            input.clone()
        } else {
            soup(&mut rng, 9)
        };
        let choices = option_set(if index < 12 {
            index
        } else if index < 64 {
            12
        } else {
            rng.below(36)
        });
        for (benchmark, answer, content, options) in [
            (
                "gsm8k",
                if index % 3 == 0 {
                    s("10 cents")
                } else {
                    value.clone()
                },
                &input,
                Null,
            ),
            (
                "arc",
                if index % 3 == 0 { s("B") } else { s(&multiple) },
                &multiple,
                choices,
            ),
            ("short", s(&short), &short, Null),
        ] {
            let row = Value::object(vec![
                ("question", s("What is {choices}?")),
                ("answer", answer),
                ("choices", options),
            ]);
            let name = s(benchmark);
            let response = s(content);
            if benchmark == "arc" {
                cases.add(
                    "choices_for",
                    &[&row],
                    choices_for(&row).map(|options| {
                        Array(
                            options
                                .into_iter()
                                .map(|(key, v)| Array(vec![s(key.to_string()), s(v)]))
                                .collect(),
                        )
                    }),
                );
            }
            cases.add(
                "reference",
                &[&row, &name],
                reference(&row, benchmark).map(Text),
            );
            cases.add(
                "parse_answer",
                &[&response, &row, &name],
                parse_answer(content, &row, benchmark)
                    .map(|(value, rule)| Array(vec![value, rule])),
            );
            cases.add(
                "extract_answer",
                &[&response, &row, &name],
                extract_answer(content, &row, benchmark),
            );
            let demos = if index % 2 == 0 {
                Array(vec![])
            } else {
                Array(vec![Value::object(vec![
                    ("question", s("{answer}?")),
                    ("answer", s("x\n#### 12")),
                ])])
            };
            cases.add(
                "prompt_for",
                &[&row, &name, &demos],
                prompt_for(&row, benchmark, &demos).map(Text),
            );
        }
    }
    cases.verify();
}

#[test]
// eci_fast_check_adapter.py: def prompt_for(row, benchmark, demonstrations=())
fn demonstration_values() {
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    let row = Value::object(vec![("question", s("Test"))]);
    let fixed = [
        (num(42), s("A")),
        (s("{answer}?"), num(42)),
        (Null, Bool(true)),
        (
            Array(vec![s("a'b"), Bool(false)]),
            Value::object(vec![("n", Float(-0.0))]),
        ),
    ];
    let random = (0..count).map(|_| {
        let text = s(soup(&mut rng, 6));
        let number = num(rng.below(1000));
        (
            Array(vec![text, number.clone()]),
            Value::object(vec![("answer", number)]),
        )
    });
    for (question, answer) in fixed.into_iter().chain(random) {
        let demos = Array(vec![Value::object(vec![
            ("question", question),
            ("answer", answer),
        ])]);
        cases.add(
            "prompt_for",
            &[&row, &s("gsm8k"), &demos],
            prompt_for(&row, "gsm8k", &demos).map(Text),
        );
    }
    cases.verify();
}

#[test]
// eci_fast_check_adapter.py: def demonstrations_for(datasets)
fn demonstration_prompts() {
    let mut cases = Cases::default();
    let (mut rng, count) = fuzz();
    for index in 0..64 + count {
        let question = if index < 64 {
            format!("Question {index}?")
        } else {
            soup(&mut rng, 6)
        };
        let answer = if index < 64 {
            s("Reason\n#### -1,234.00")
        } else {
            s(numeric_case(&mut rng))
        };
        let mut demo = Value::object(vec![("question", s(&question)), ("answer", answer)]);
        if index % 2 == 0 {
            demo.set("rationale", s("Compute."));
        }
        let examples = match index % 8 {
            0 => Array(vec![]),
            1 => Array(vec![demo.clone(), demo]),
            2 => {
                demo.set("question", s(" TEST "));
                Array(vec![demo])
            }
            3 => {
                demo.set("id", s("item"));
                Array(vec![demo])
            }
            4 => {
                demo.set("extra", Null);
                Array(vec![demo])
            }
            _ => Array(vec![demo]),
        };
        let row = Value::object(vec![("question", s("Test")), ("id", s("item"))]);
        let source = Value::object(vec![
            ("items", Array(vec![row])),
            ("demonstrations", examples.clone()),
        ]);
        let name = if index % 11 == 0 { "arc" } else { "gsm8k" };
        let datasets = Value::object(vec![(name, source)]);
        let demos = Value::object(vec![(name, examples)]);
        let messages = Array(vec![
            Value::object(vec![("content", s(SYSTEM_MESSAGE))]),
            Value::object(vec![("content", s(&question))]),
        ]);
        cases.add(
            "demonstrations_for",
            &[&datasets],
            demonstrations_for(&datasets),
        );
        cases.add(
            "template_manifest",
            &[&demos],
            Ok(template_manifest(&demos)),
        );
        cases.add(
            "prompt_size_estimate",
            &[&messages],
            prompt_size_estimate(&messages).map(num),
        );
    }
    cases.verify();
}
