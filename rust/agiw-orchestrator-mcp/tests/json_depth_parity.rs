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

#[test]
// activity.py: def _project_monitor_receipt(receipt, now)
fn receipt_surrogate_separators() {
    let mut oracle = Oracle::new(SCRIPT);
    for stamp in [
        r"2024W01\ud80012\ud800Z",
        r"2024W01T12TZ",
        r"2024W01\ud80012TZ",
        r"20240101\udfff12Z",
        r"2024-01-01\ud80012Z",
    ] {
        let raw = format!(
            r#"{{"kind":"codemode.monitor.run-receipt.v1","schemaVersion":1,"runId":"r","route":{{}},"ownerDecision":{{}},"intakeDecision":{{}},"review":{{}},"finishedAt":"{stamp}"}}"#
        );
        let receipt = json::loads_with_message(&raw).unwrap();
        let actual = activity::project_monitor_receipt(&receipt, 1704110401.0)
            .unwrap()
            .unwrap();
        let expected = oracle.ask(&Value::Array(vec![s("receipt"), receipt]));
        assert_eq!(actual.get("recordedAt"), Some(&expected), "{stamp}");
    }
}

#[test]
// CPython 3.13, Lib/json/decoder.py: def __init__(self, msg, doc, pos)
fn malformed_delimiter_depth() {
    let mut oracle = Oracle::new(SCRIPT);
    for depth in 9994..=9998 {
        for leaf in ["1x", "1,", "x", "{x", r#""unterminated"#] {
            let raw = format!("{}{leaf}{}", "[".repeat(depth), "]".repeat(depth));
            let expected = oracle.ask(&Value::Array(vec![s("loads"), s(&raw)]));
            let code = match json::loads(&raw, json::LOADS) {
                Parsed::TooDeep => "RECURSIONERROR",
                Parsed::Invalid => "JSONDECODEERROR",
                Parsed::Value(_) => panic!("accepted malformed input"),
            };
            assert_eq!(s(code), array(&expected)[0], "{depth} {leaf}");
            assert_eq!(
                s(json::loads_with_message(&raw).unwrap_err()),
                array(&expected)[1],
                "{depth} {leaf}"
            );
        }
    }
}

#[test]
fn wide_object_keeps_first_position_and_last_value() {
    let mut doc = String::from("{");
    for index in 0..80_000 {
        doc.push_str(&format!(r#""x{index:05}":0,"#));
    }
    doc.push_str(r#""x00000":1,"x79999":2}"#);
    let start = std::time::Instant::now();
    let Parsed::Value(Value::Object(ref rows)) = json::loads(&doc, json::LOADS) else {
        panic!("object expected");
    };
    let elapsed = start.elapsed();
    assert_eq!(rows.len(), 80_000);
    assert_eq!(rows[0], ("x00000".into(), Value::integer(1)));
    assert_eq!(rows[79_999], ("x79999".into(), Value::integer(2)));
    if !cfg!(debug_assertions) {
        assert!(
            elapsed < std::time::Duration::from_millis(800),
            "{elapsed:?}"
        );
    }
    assert_eq!(json::loads(&doc, json::LOADS_UNIQUE), Parsed::Invalid);
}
