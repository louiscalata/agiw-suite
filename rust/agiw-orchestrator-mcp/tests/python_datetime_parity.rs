#[path = "eci_support/mod.rs"]
mod eci_support;

use agiw_orchestrator_mcp::{json::Value, python_datetime::fromisoformat};
use eci_support::oracle;

#[test]
// CPython 3.13, Lib/_pydatetime.py: def fromisoformat(cls, date_string) as used by eci_fast_check.py: def timestamp(value)
fn aware_timestamps() {
    let mut cases = Vec::new();
    for date in [
        "0000-01-01",
        "0001-01-01",
        "0004-02-29",
        "1582-10-15",
        "1900-02-29",
        "1969-12-31",
        "1970-01-01",
        "2000-02-29",
        "2023-02-29",
        "2024-02-29",
        "2024-04-31",
        "2024-01-00",
        "2024-00-01",
        "2024-13-01",
        "9999-12-31",
        "２０２４-01-01",
    ] {
        for time in [
            "00:00:00", "09:10:12", "23:59:59", "24:00:00", "00:60:00", "00:00:60",
        ] {
            for fraction in [
                "",
                ".1",
                ".002",
                ".123456",
                ".0000009",
                ".12345１",
                ".123456１",
                ".１２",
            ] {
                for zone in [
                    "Z", "+00:00", "-00:15", "+05:30", "-23:59", "+22:99", "+23:60", "-24:00",
                    "+00:١٢",
                ] {
                    cases.push(Value::string(format!("{date}T{time}{fraction}{zone}")));
                }
            }
        }
    }
    assert_eq!(cases.len(), 6912);
    for tail in ["+", "-", "Z", "+00:00", "-00:15", "7Z", "89+", "７-", "a"] {
        for zone in ["+00:00", "-00:15", "Z"] {
            cases.push(Value::string(format!(
                "2024-01-01T00:00:00.123456{tail}{zone}"
            )));
        }
    }
    let results = oracle(
        r#"
from datetime import datetime, timezone, timedelta
epoch = datetime(1970, 1, 1, tzinfo=timezone.utc)
def parse(text):
    try:
        stamp = datetime.fromisoformat(text)
    except ValueError:
        return None
    return (stamp - epoch) // timedelta(microseconds=1)
def check(text):
    direct = parse(text)
    assert direct == parse(text.replace("Z", "+00:00")), text
    return direct
"#,
        &cases,
    );
    for (case, expected) in cases.iter().zip(results) {
        let Value::String(input) = case else {
            unreachable!()
        };
        let got = fromisoformat(input.as_str().unwrap())
            .map_or(Value::Null, |micros| Value::integer(i128::from(micros)));
        assert_eq!(got, expected, "{input:?}");
    }
}
