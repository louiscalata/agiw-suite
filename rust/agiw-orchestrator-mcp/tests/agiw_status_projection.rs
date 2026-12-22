pub mod suite_oracle;

use agiw_orchestrator_mcp::agiw_status::{main_with, parse_json, summary_from};
use agiw_orchestrator_mcp::json::{self, Value};
use suite_oracle::{corpus, Oracle};

#[test]
// agiw_status.py: def main(argv=None)
fn missing_fleet_state() {
    let mut oracle = Oracle::new(include_str!("agiw_status_projection.pyfragment"));
    let mut data = json::loads_with_message(r#"{
        "schemaVersion":1,"sampledAt":100.0,"machines":[
            {"host":"mac","platform":"mac","trust":"unverified","state":"unknown","reasonCode":"not_observed"},
            {"host":"windows","platform":"windows","trust":"unverified","state":"unknown","reasonCode":"not_observed"}
        ]}"#).unwrap();
    let (mut rng, count) = corpus(8);
    let mut nodes = vec![
        Value::integer(1),
        Value::Bool(true),
        Value::Float(1.5),
        Value::Array(vec![]),
    ];
    nodes.extend((0..count).map(|_| Value::integer(1 + rng.below(100) as i128)));
    for value in nodes {
        data.set(
            "inference",
            Value::object(vec![
                ("remoteMachines", Value::Object(vec![])),
                ("nodes", value),
            ]),
        );
        let raw = json::dumps(&data, json::DUMPS_COMPACT);
        for argv in [vec!["--json".to_owned()], vec![]] {
            let args = Value::Array(argv.iter().map(Value::string).collect());
            let expected = oracle.ask(&Value::Array(vec![args, data.clone()]));
            let (code, out, error) = main_with(&argv, Some("80"), |endpoint| {
                summary_from(
                    endpoint,
                    Some(100.0),
                    Some(oracle.home.clone().into()),
                    |_| parse_json(raw.as_bytes()),
                )
            });
            assert_eq!(
                Value::Array(vec![
                    Value::integer(code.into()),
                    Value::String(out),
                    Value::string(error)
                ]),
                expected,
                "{raw}"
            );
        }
    }
}
