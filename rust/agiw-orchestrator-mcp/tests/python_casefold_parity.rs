#[path = "eci_support/mod.rs"]
mod eci_support;
mod fuzz_support;

use agiw_orchestrator_mcp::{json::Value, python_casefold::casefold};
use eci_support::oracle;
use fuzz_support::{soup, sweep_seed, XorShift64Star};

#[test]
// CPython 3.13, Objects/unicodeobject.c: str.casefold(self) on every Unicode scalar value
fn every_scalar() {
    let python = oracle(
        r#"
def check(limit):
    return [[i, chr(i).casefold()] for i in range(limit) if chr(i).casefold() != chr(i)]
"#,
        &[Value::integer(0x110000)],
    );
    let mut changed = Vec::new();
    for c in char::MIN..=char::MAX {
        let input = c.to_string();
        let folded = casefold(&input);
        if folded != input {
            changed.push(Value::Array(vec![
                Value::integer(i128::from(c as u32)),
                Value::string(folded),
            ]));
        }
    }
    assert_eq!(python, [Value::Array(changed)]);
}

#[test]
// CPython 3.13, Objects/unicodeobject.c: str.casefold(self) as used by eci_fast_check.py: def demonstrations_for(benchmark, source)
fn mixed_strings() {
    for sweep in std::iter::once(0).chain(sweep_seed()) {
        check_mixed_strings(XorShift64Star::new(0x6b59_aa34_9cd0_a578 ^ sweep));
    }
}

// CPython 3.13, Objects/unicodeobject.c: str.casefold(self) as used by eci_fast_check.py: def demonstrations_for(benchmark, source)
fn check_mixed_strings(mut rng: XorShift64Star) {
    let cases = (0..1024)
        .map(|_| {
            let prefix = soup(&mut rng, 8);
            let sample = rng.choice(&[
                "Straße",
                "ẞ",
                "ΟΣ",
                "Iİı",
                "Ꭰꭰ",
                "ﬂ",
                "ᾈ",
                "\u{1c89}\u{a7cb}",
            ]);
            let suffix = soup(&mut rng, 8);
            Value::string(format!("{prefix}{sample}{suffix}"))
        })
        .collect::<Vec<_>>();
    let expected = oracle("def check(text): return text.casefold()", &cases);
    for (case, result) in cases.iter().zip(expected) {
        let Value::String(input) = case else {
            unreachable!()
        };
        assert_eq!(
            Value::string(casefold(input.as_str().unwrap())),
            result,
            "{case:?}"
        );
    }
}
