#[path = "../src/agiw_status_program/namereplace.rs"]
mod namereplace;
pub mod suite_oracle;

use agiw_orchestrator_mcp::json::Value;
use suite_oracle::Oracle;

#[test]
// CPython 3.13, Modules/unicodedata.c: def name(chr, default=None)
fn unicode_names() {
    let mut oracle = Oracle::new(include_str!("agiw_status_names.pyfragment"));
    for start in (0..0x110000).step_by(4096) {
        let answer = oracle.ask(&Value::Array(vec![
            Value::integer(start),
            Value::integer(start + 4096),
        ]));
        let Value::Array(expected) = &answer else {
            unreachable!()
        };
        assert_eq!(expected.len(), 4096);
        for (i, name) in expected.iter().enumerate() {
            let point = start as u32 + i as u32;
            assert_eq!(
                name.as_str().unwrap(),
                namereplace::name(point).unwrap_or_default(),
                "U+{point:04X}"
            );
        }
    }
}
