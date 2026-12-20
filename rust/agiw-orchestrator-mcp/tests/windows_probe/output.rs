use super::{
    array, case, compare, corpus, fuzz, num, probe, s, soup, Array, Bool, Float, Null, Oracle,
    Value,
};
use std::io::{self, Write};

struct Output<'a> {
    actions: std::slice::Iter<'a, Value>,
    bytes: Vec<u8>,
}

impl Write for Output<'_> {
    // windows_probe.py: def _emit(value)
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.actions.next().and_then(Value::as_str) {
            Some("pipe") => Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
            Some("denied") => Err(io::Error::from_raw_os_error(13)),
            Some("partial") => {
                self.bytes.extend(bytes.first());
                Err(io::Error::other("short output"))
            }
            Some("flush") => {
                self.bytes.extend_from_slice(bytes);
                self.flush()?;
                Ok(bytes.len())
            }
            _ => self.bytes.write(bytes),
        }
    }

    // windows_probe.py: def _emit(value)
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("flush failed"))
    }
}

// windows_probe.py: def _emit(value)
pub(super) fn capture(case: &Value, run: impl FnOnce(&mut dyn Write) -> probe::Output) -> Value {
    let mut out = Output {
        actions: case.get("writes").map_or(&[][..], array).iter(),
        bytes: Vec::new(),
    };
    let result = match run(&mut out) {
        Ok(code) => num(code.into()),
        Err((kind, message)) => Array(vec![s(kind), s(message)]),
    };
    Array(vec![
        result,
        s(String::from_utf8(out.bytes).unwrap()),
        s(""),
    ])
}

#[test]
// windows_probe.py: def _emit(value)
fn print_precedes_status_lookup() {
    let mut oracle = Oracle::new(include_str!("../windows_probe.pyfragment"));
    for value in [
        Null,
        Bool(false),
        num(42),
        Float(-0.0),
        s("λ\n😀"),
        Array(vec![]),
        Array(vec![Null, Value::object(vec![("status", s("success"))])]),
    ] {
        let mut sample = case(Null);
        sample.set("emit", value);
        compare(&mut oracle, sample);
    }
}

#[test]
// windows_probe.py: def main(argv)
fn output_errors_inside_and_outside_owner() {
    let mut oracle = Oracle::new(include_str!("../windows_probe.pyfragment"));
    for (field, value) in [
        ("fail", Array(vec![])),
        ("argv", Array(vec![s("probe"), s("0")])),
        ("status", Null),
        ("request", Null),
        ("fail", Array(vec![s("load")])),
        ("fail", Array(vec![s("enter")])),
        ("fail", Array(vec![s("status")])),
        ("fail", Array(vec![s("request")])),
        ("fail", Array(vec![s("exit")])),
        ("fail", Array(vec![s("request"), s("exit")])),
    ] {
        for actions in [
            vec![s("pipe")],
            vec![s("partial")],
            vec![Null, s("denied")],
            vec![Null, s("flush")],
            vec![s("pipe"), s("denied")],
            vec![Null, Null, s("pipe")],
        ] {
            let mut sample = case(s("READY"));
            sample.set("emit", Array(vec![]));
            sample.set(field, value.clone());
            sample.set("writes", Array(actions));
            compare(&mut oracle, sample);
        }
    }
}

#[test]
// windows_probe.py: def _emit(value)
fn fuzz_emit_and_main() {
    let mut oracle = Oracle::new(include_str!("../windows_probe.pyfragment"));
    let (mut rng, count) = corpus(256);
    for _ in 0..count {
        let mut sample = fuzz(&mut rng);
        let value = match rng.below(6) {
            0 => Null,
            1 => Bool(rng.below(2) == 0),
            2 => num(rng.below(1000)),
            3 => Float(rng.below(1000) as f64 + 0.5),
            4 => s(soup(&mut rng, 8)),
            _ => Array(vec![s(soup(&mut rng, 6)), Null]),
        };
        sample.set("emit", value);
        let writes = (0..rng.below(5))
            .map(|_| s(*rng.choice(&["", "", "pipe", "partial", "denied", "flush"])))
            .collect();
        sample.set("writes", Array(writes));
        compare(&mut oracle, sample);
    }
}
