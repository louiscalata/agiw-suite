pub mod suite_oracle;

use agiw_orchestrator_mcp::json::Value::{self, Array};
use suite_oracle::{corpus, Oracle};

#[test]
// agiw_status.py: def main(argv=None)
fn unsupported_pythonioencoding_is_loud() {
    let mut oracle = Oracle::new(include_str!("agiw_status_stdio.pyfragment"));
    let (mut rng, cases) = corpus(3);
    let names = ["cp1252".to_owned(), "agiw-no-such-codec".to_owned()];
    for name in names
        .into_iter()
        .chain((0..cases).map(|_| format!("agiw-{:x}", rng.next_u64())))
    {
        let result = oracle.ask(&Array(vec![
            Value::string(env!("CARGO_BIN_EXE_agiw-status")),
            Array(vec![Value::string("--help")]),
            Value::object(vec![("PYTHONIOENCODING", Value::string(&name))]),
            Value::string("capture"),
        ]));
        let Array(pair) = &result else { unreachable!() };
        let Array(python) = &pair[0] else {
            unreachable!()
        };
        let error = format!("LookupError: unknown encoding: {name}\n");
        if name == "cp1252" {
            assert_eq!(python[0], Value::integer(0));
            assert!(python[1].as_str().is_some_and(|out| !out.is_empty()));
            assert_eq!(python[2], Value::string(""));
        } else {
            assert_eq!(python[0], Value::integer(1));
            assert_eq!(python[1], Value::string(""));
            assert!(
                python[2].as_str().is_some_and(|err| err.contains(&error)),
                "{python:?}"
            );
        }
        assert_eq!(
            pair[1],
            Array(vec![
                Value::integer(1),
                Value::string(""),
                Value::string(error)
            ]),
            "{name}"
        );
    }
}
