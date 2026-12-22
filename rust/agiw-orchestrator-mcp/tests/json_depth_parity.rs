pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{array, s};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::{activity, nisi_v02, telemetry_records};
use suite_oracle::Oracle;

const SCRIPT: &str = include_str!("json_depth.pyfragment");

// telemetry_records.py: def _json_object(raw: bytes, limit: int)
fn check_reader(name: &str) {
    let mut oracle = Oracle::new(SCRIPT);
    let path = oracle.home.join("record.json");
    for (kind, limit) in [
        ("NaN", 9995),
        ("duplicate", 9996),
        ("object", 9997),
        ("array", 9999),
    ] {
        for depth in [limit - 1, limit, limit + 1, 9000, 20000] {
            let (open, close, leaf, count) = match kind {
                "object" => (r#"{"a":"#, "}", "0", depth - 1),
                "duplicate" => ("[", "]", r#"{"b":1,"b":2}"#, depth - 2),
                "NaN" => ("[", "]", "NaN", depth - 1),
                _ => ("[", "]", "0", depth - 1),
            };
            let raw = format!(
                r#"{{"a":{}{leaf}{}}}"#,
                open.repeat(count),
                close.repeat(count)
            );
            let expected = oracle.ask(&Value::Array(vec![s(name), s(&raw)]));
            let result = match name {
                "nisi" => nisi_v02::json_bytes(raw.as_bytes()).map_err(|e| (e.code, e.message)),
                "telemetry" => {
                    let result = telemetry_records::json_object(raw.as_bytes(), raw.len());
                    assert_eq!(
                        s(result.err().map_or("ok", |e| e.0)),
                        array(&expected)[0],
                        "{kind} {depth}"
                    );
                    continue;
                }
                "record" => activity::read_record(&path).map_err(|e| (e.code, e.message)),
                _ => activity::read_archive(&path).map_err(|e| (e.code, e.message)),
            };
            let (code, message) = result.err().unwrap_or(("ok", String::new()));
            assert_eq!(
                Value::Array(vec![s(code), s(message)]),
                expected,
                "{name} {kind} {depth}"
            );
        }
    }
}

#[test]
// nisi_v02.py: def _json_bytes(raw)
fn nisi_steady_depth() {
    check_reader("nisi");
}

#[test]
// telemetry_records.py: def _json_object(raw: bytes, limit: int)
fn telemetry_steady_depth() {
    check_reader("telemetry");
}

#[test]
// activity.py: def _read_record(path: Path)
fn record_and_archive_depth() {
    check_reader("record");
    check_reader("archive");
}

#[test]
// CPython 3.13, Lib/json/__init__.py: def loads(s, **kw)
fn loads_constant_depth() {
    let mut oracle = Oracle::new(SCRIPT);
    for depth in [9000, 9997, 9998, 9999, 20000] {
        let raw = format!("{}NaN{}", "[".repeat(depth), "]".repeat(depth));
        let expected = oracle.ask(&Value::Array(vec![s("loads"), s(&raw)]));
        let code = match json::loads(&raw, json::LOADS) {
            Parsed::TooDeep => "RECURSIONERROR",
            Parsed::Value(_) => "ok",
            Parsed::Invalid => "invalid",
        };
        assert_eq!(s(code), array(&expected)[0], "{depth}");
        let message = json::loads_with_message(&raw).err().unwrap_or_default();
        assert_eq!(s(message), array(&expected)[1], "{depth}");
    }
}
