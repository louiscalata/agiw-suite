#[path = "windows_probe/output.rs"]
mod output;
pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, get, num, s, text};
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};
use agiw_orchestrator_mcp::windows_probe::{self as probe, Failure, Owner};
use output::capture;
use suite_oracle::{corpus, soup, Oracle, XorShift64Star};

struct Fixture<'a> {
    case: &'a Value,
    calls: Vec<Value>,
}

impl Fixture<'_> {
    // windows_probe.py: def main(argv)
    fn dispatch(&mut self, stage: &str, args: Vec<Value>) -> Result<Value, Failure> {
        let mut call = vec![s(stage)];
        call.extend(args);
        self.calls.push(Array(call));
        if array(get(self.case, "fail")).contains(&s(stage)) {
            let attr = |key| match get(self.case, key) {
                Value::String(name) => Some(name.as_str().unwrap().to_owned()),
                _ => None,
            };
            return Err(Failure {
                transport: *get(self.case, "transport") == Bool(true),
                code: attr("code"),
                job_id: get(self.case, "job").as_pystr().cloned(),
            });
        }
        Ok(get(self.case, stage).clone())
    }
}

impl Owner for Fixture<'_> {
    // windows_probe.py: def main(argv)
    fn load(&mut self) -> Result<(), Failure> {
        self.dispatch("load", vec![]).map(drop)
    }

    // windows_probe.py: def main(argv)
    fn enter(&mut self) -> Result<(), Failure> {
        self.dispatch("enter", vec![]).map(drop)
    }

    // windows_probe.py: def main(argv)
    fn status(&mut self) -> Result<Value, Failure> {
        self.dispatch("status", vec![])
    }

    // windows_probe.py: def main(argv)
    fn request(&mut self, prompt: &str, model: &str, timeout: u8) -> Result<Value, Failure> {
        self.dispatch("request", vec![s(prompt), s(model), num(timeout.into())])
    }

    // windows_probe.py: def main(argv)
    fn pending(&mut self) -> Result<Value, Failure> {
        self.dispatch("pending", vec![])
    }

    // windows_probe.py: def main(argv)
    fn exit(&mut self) -> Result<(), Failure> {
        self.dispatch("exit", vec![]).map(drop)
    }
}

// windows_probe.py: def main(argv)
fn compare(oracle: &mut Oracle, case: Value) {
    let mut owner = Fixture {
        case: &case,
        calls: Vec::new(),
    };
    let argv: Vec<_> = array(get(&case, "argv"))
        .iter()
        .map(|arg| text(arg).to_owned())
        .collect();
    let actual = Array(vec![
        capture(&case, |stdout| {
            let value = case.get("emit").unwrap_or_else(|| get(&case, "request"));
            probe::emit(value, stdout)
        }),
        Array(vec![
            Bool(probe::probe_answered(get(&case, "text"))),
            s(""),
            s(""),
        ]),
        capture(&case, |stdout| probe::main(&argv, &mut owner, stdout)),
        Array(owner.calls),
    ]);
    assert_eq!(actual, oracle.ask(&case), "{case:?}");
}

// windows_probe.py: def main(argv)
fn case(output: Value) -> Value {
    Value::object(vec![
        ("argv", Array(vec![s("windows_probe.py")])),
        ("fail", Array(vec![])),
        (
            "status",
            Value::object(vec![
                ("ok", Bool(true)),
                ("models", Array(vec![s("other"), s("gpt-oss-20b")])),
            ]),
        ),
        (
            "request",
            Value::object(vec![
                ("status", s("success")),
                ("output", output.clone()),
                ("id", s("job-β")),
                ("model", s("gpt-oss-20b")),
                ("elapsed_seconds", Float(4.2)),
            ]),
        ),
        ("text", output),
        ("pending", Value::object(vec![("id", s("pending-1"))])),
        ("job", Null),
        ("code", s("TIMEOUT")),
        ("transport", Bool(true)),
    ])
}

// windows_probe.py: def probe_answered(output)
fn fuzz(rng: &mut XorShift64Star) -> Value {
    let mut value = case(match rng.below(6) {
        0 => Null,
        1 => Bool(false),
        _ => s(format!(
            "{}{}{}",
            soup(rng, 5),
            rng.choice(&["NOT READY", "not\u{1c}ready", "Ready", "NOT\nready_"]),
            soup(rng, 5)
        )),
    });
    let failure = *rng.choice(&[
        "load", "enter", "status", "request", "exit", "request", "", "", "",
    ]);
    let mut stages = vec![s(failure)];
    if rng.below(3) == 0 {
        stages.push(s("pending"));
    }
    if rng.below(7) == 0 {
        stages.push(s("exit"));
    }
    value.set("fail", Array(stages));
    value.set("transport", Bool(rng.below(2) == 0));
    value.set(
        "code",
        match rng.below(4) {
            0 => Null,
            1 => s(soup(rng, 3)),
            2 => s("ROUTER_INSTALL_LOCK"),
            _ => s(rng.choice(&probe::CODES)),
        },
    );
    value.set(
        "job",
        rng.choice(&[s("job-x"), s(""), Null, num(4)]).clone(),
    );
    if rng.below(2) == 0 {
        value.set(
            "pending",
            rng.choice(&[Null, Value::object(vec![("id", Bool(true))])])
                .clone(),
        );
    }
    if rng.below(3) == 0 {
        let mut state = get(&value, "status").clone();
        state.set(
            "models",
            rng.choice(&[
                Null,
                Array(vec![]),
                Array(vec![s("unavailable")]),
                Array(vec![s("gpt-oss-20b"), s("\u{1f}")]),
            ])
            .clone(),
        );
        value.set("status", state);
    }
    if rng.below(2) == 0 {
        let dirty = soup(rng, 3);
        value.set(
            "argv",
            Array(vec![
                s("probe"),
                s(rng.choice(&["9", "10", "120", "121", " 1_0 ", "٢٥", &dirty])),
                s("ignored"),
            ]),
        );
    }
    let mut result = get(&value, "request").clone();
    result.set(
        "status",
        rng.choice(&[s("success"), s("error"), s("success"), s("invalid"), Null])
            .clone(),
    );
    value.set("request", result);
    value
}

#[test]
// windows_probe.py: def probe_answered(output)
fn standalone_ready_word() {
    assert!(!probe::probe_answered(&s("I am not at all ready.")));
    assert!(!probe::probe_answered(&s("READY?")));
    let mut oracle = Oracle::new(include_str!("windows_probe.pyfragment"));
    for answer in [
        " ready\n",
        "READY.",
        "Ready!",
        "\"READY\"",
        "**READY**",
        "`READY`",
        "\u{2003}'_ReAdY!_'\u{1c}",
        "**READY**.",
    ] {
        assert!(probe::probe_answered(&s(answer)), "{answer}");
        compare(&mut oracle, case(s(answer)));
    }
    for answer in [
        "READY",
        "ready",
        " READY.",
        "ALREADY",
        "UNREADY",
        "NOTREADY",
        "READYMADE",
        "READINESS",
        "_READY",
        "READY_",
        "READY1",
        "1READY",
        "not  ready",
        "éREADY",
        "READYé",
        "ÅREADY",
        "READY٣",
        "READY\u{301}",
        "\u{200d}READY\u{200d}",
        "\u{a0}READY\u{a0}",
        "\u{2003}READY\u{3000}",
        "\nREADY",
        "ALREADY\nREADY",
        "NOT READYMADE, READY",
    ] {
        compare(&mut oracle, case(s(answer)));
    }
}

#[test]
// windows_probe.py: def probe_answered(output)
fn ready_boundaries_after_uppercase() {
    let mut oracle = Oracle::new(include_str!("windows_probe.pyfragment"));
    for answer in [
        "ƛREADY",         // Uppercase U+A7DC postdates Python 3.13's Unicode tables.
        "READY\u{1df95}", // Unassigned in Unicode 15.1.
        "ƛNOT READY",
        "ǰREADY",       // Uppercases to J followed by a combining caron.
        "READY\u{345}", // Uppercases the combining mark to Greek iota.
    ] {
        compare(&mut oracle, case(s(answer)));
    }
}

#[test]
// windows_probe.py: def main(argv)
fn windows_probe_parity() {
    let mut oracle = Oracle::new(include_str!("windows_probe.pyfragment"));
    for answer in [
        "",
        "Ready",
        "already",
        "NOT READY",
        "not\u{a0}READY!",
        "Not readyβ",
        "𐍈NOT ready",
        "NOT READY\nREADY",
        "not\u{1f}ready",
        "not-ready",
        "knot READY",
        "NOT READY_",
        "☃not\tready.",
        "NOT\n\rready",
        "not\u{200b}ready",
        "READY for NOT ready",
    ] {
        compare(&mut oracle, case(s(answer)));
    }
    let mut pending = case(Null);
    pending.set("fail", Array(vec![s("request")]));
    pending.set(
        "pending",
        Value::object(vec![(
            "id",
            s([0xd800]
                .into_iter()
                .collect::<agiw_orchestrator_mcp::json::PyStr>()),
        )]),
    );
    compare(&mut oracle, pending.clone());
    pending.set("job", get(get(&pending, "pending"), "id").clone());
    compare(&mut oracle, pending);
    for code in probe::CODES {
        let mut value = case(Null);
        value.set("fail", Array(vec![s("request")]));
        value.set("code", s(code));
        compare(&mut oracle, value);
    }
    for suffix in [
        "".into(),
        "X".into(),
        "_".repeat(40),
        "Y".repeat(41),
        "BAD1".into(),
        "Bad".into(),
    ] {
        let mut value = case(Null);
        value.set("fail", Array(vec![s("load")]));
        value.set("code", s(format!("ROUTER_INSTALL_{suffix}")));
        compare(&mut oracle, value);
    }
    for (field, entry) in [
        ("request", Null),
        ("request", Array(vec![])),
        ("request", Value::object(vec![("status", s("success"))])),
        ("status", Null),
        (
            "status",
            Value::object(vec![
                ("ok", num(1)),
                ("models", Array(vec![s("gpt-oss-20b")])),
            ]),
        ),
    ] {
        let mut value = case(Null);
        value.set("emit", Value::object(vec![("status", s("not-run"))]));
        value.set(field, entry);
        compare(&mut oracle, value);
    }
    let (mut rng, count) = corpus(256);
    for _ in 0..count {
        compare(&mut oracle, fuzz(&mut rng));
    }
}

#[test]
fn negative_answer_regression() {
    let mut oracle = Oracle::new(include_str!("windows_probe.pyfragment"));
    for answer in [
        ".READY",
        "READY!!",
        "ＲＥＡＤＹ",
        "READY\u{200b}",
        "NOT-READY",
        "Not yet ready.",
        "READY, but not quite ready",
        "NOT: READY",
    ] {
        assert!(!probe::probe_answered(&s(answer)), "{answer}");
        compare(&mut oracle, case(s(answer)));
    }
}
