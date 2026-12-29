mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::machine_state as state;
use fuzz_support::{soup, XorShift64Star};
use std::path::Path;
use Value::{Array, Bool, Float, Null};

const ORACLE: &str = r#"
import json, pathlib, sys
from unittest.mock import patch
root = pathlib.Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root))
import machine_state as m
assert pathlib.Path(m.__file__).resolve() == root / "machine_state.py"

def run(kind, args):
    if kind == "repeat_model":
        return m._local_model_counts([args[0], args[0]], False)
    if kind == "machine_summary":
        host, platform, report, now, trust, reason, fresh = args
        return m.machine_summary(host, platform, report, now=now, trust=trust,
                                 reason=reason, fresh_seconds=fresh)
    if kind == "find_jaryo_root":
        if len(args) == 1:
            return str(m.find_jaryo_root(args[0]))
        path, markers = args
        with patch.object(pathlib.Path, "is_file", lambda self: str(self) in markers):
            return str(m.find_jaryo_root(path))
    if kind == "expire_machines":
        rows = m.expire_machines(*args)
        assert rows is args[0]
        return rows
    return getattr(m, kind)(*args)

for line in sys.stdin:
    kind, args = json.loads(line)
    try:
        result = run(kind, args)
    except (AttributeError, TypeError, ValueError, KeyError, OverflowError, OSError) as exc:
        result = {"raised": type(exc).__name__.upper()}
    print(json.dumps(result, sort_keys=True, separators=(",", ":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
    fn add(&mut self, kind: &str, args: Vec<Value>, result: Result<Value, &'static str>) {
        let case = Array(vec![Value::string(kind), Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        let answer =
            result.unwrap_or_else(|code| Value::object(vec![("raised", Value::string(code))]));
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // machine_state.py: def machines_summary(snapshot, peers)
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// machine_state.py: def machines_summary(snapshot, peers)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn parse(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        _ => panic!("fixture {text:?}"),
    }
}

// machine_state.py: def finite_number(value)
fn sample(rng: &mut XorShift64Star) -> Value {
    match rng.below(16) {
        0 => Value::string(soup(rng, 5)),
        1 => Float(f64::from_bits(rng.next_u64())),
        2 => Value::Integer("9".repeat(*rng.choice(&[100, 308, 309, 400]))),
        3 => Bool(rng.below(2) == 0),
        4 => Null,
        5 => parse(rng.choice(&["[]", "{}", "NaN", "Infinity", "-Infinity"])),
        6..=10 => Value::integer(*rng.choice(&[-3, -2, -1, 0, 1, 3, 30, 31])),
        _ => Float(*rng.choice(&[
            -2.000001, -2.0, -0.0, 0.000001, 1.5, 3.0, 3.000001, 30.0, 30.000001,
        ])),
    }
}

#[test]
// machine_state.py: def utc_iso_milliseconds(ts: float) -> str
fn numbers_and_utc_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let mut values: Vec<_> = [
        "null",
        "true",
        "false",
        "{}",
        "[]",
        r#""1""#,
        "NaN",
        "Infinity",
        "-Infinity",
        "-0.0",
        "0",
        "1",
        "0.0000005",
        "0.0000015",
        "-0.0000005",
        "-0.0000015",
        "-1e-19",
        "0.9999999",
        "-0.9999999",
        "-1.0000005",
        "1700000000.1239998",
        "-62135596800",
        "-62135596801",
        "-62167219201",
        "-65291356800",
        "-93692592000",
        "-93724128000",
        "-93724128000.125",
        "-377705116800",
        "-3958062278400",
        "-1784495856348885.2",
        "-10000000000000000",
        "-10000000000000001",
        "-1.0e16",
        "-6.776804060974081e16",
        "-67768040609740799",
        "-67768040609740800",
        "-67768040609740801",
        "-100000000000000000",
        "-9223372036854775809",
        "253402300799.99997",
        "253402300800",
        "1784371535971200",
        "67767976233532799",
        "67767976233532800",
        "67768036191676799",
        "67768036191676800",
        "100000000000000000",
        "9223372036854775807",
        "9223372036854775808",
        "-9223372036854775808",
        "1e300",
    ]
    .into_iter()
    .map(parse)
    .collect();
    for len in [300, 308, 309, 400, 4300] {
        values.push(Value::Integer("9".repeat(len)));
    }
    for _ in 0..count {
        values.push(sample(&mut rng));
        values.push(Float(
            (rng.below(310_000_000_000) as f64 - 60_000_000_000.0)
                + rng.below(1_000_000) as f64 / 1e6,
        ));
        values.push(Float((rng.below(20_000_000) as f64 - 10_000_000.5) / 1e6));
    }
    for _ in 0..count {
        values.push(Value::integer(-(rng.below(68_000_000_000_000_000) as i128)));
    }
    for value in values {
        cases.add(
            "finite_number",
            vec![value.clone()],
            Ok(Bool(state::finite_number(&value))),
        );
        cases.add(
            "utc_iso",
            vec![value.clone()],
            state::utc_iso(&value).map(Value::string),
        );
        cases.add(
            "utc_iso_milliseconds",
            vec![value.clone()],
            state::utc_iso_milliseconds(&value).map(Value::string),
        );
    }
    cases.compare();
}

#[test]
// machine_state.py: def find_jaryo_root(source_file: str | Path) -> Path
fn jaryo_roots_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    for path in [
        "../../machine_state.py",
        "../module.py",
        "Cargo.toml",
        "src/lib.rs",
        "tests/../missing.py",
        "./missing/a/b/other.py",
        "",
        "missing/\0file",
        &format!("{}/main.py", "a".repeat(5000)),
    ] {
        let answer = state::find_jaryo_root(Path::new(path))
            .map(|p| Value::string(p.to_str().expect("UTF-8")));
        cases.add("find_jaryo_root", vec![Value::string(path)], answer);
    }
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("crate");
    for i in 0..count + 16 {
        let mask = if i < 16 { i } else { rng.below(16) };
        let source = base.join(format!("missing-{}/é/dir/main.py", rng.next_u64()));
        let markers: Vec<_> = source
            .ancestors()
            .skip(1)
            .take(4)
            .enumerate()
            .filter(|(j, _)| mask & (1 << j) != 0)
            .map(|(_, parent)| parent.join("jaryo/tokens.json"))
            .collect();
        let answer = state::jaryo_root_at(&source, |path| Ok(markers.iter().any(|m| m == path)));
        cases.add(
            "find_jaryo_root",
            vec![
                Value::string(source.to_str().expect("UTF-8")),
                Array(
                    markers
                        .iter()
                        .map(|m| Value::string(m.to_str().expect("UTF-8")))
                        .collect(),
                ),
            ],
            answer.map(|p| Value::string(p.to_str().expect("UTF-8"))),
        );
    }
    cases.compare();
}

// machine_state.py: def observation_age(report, now)
fn stamp(rng: &mut XorShift64Star) -> Value {
    let date = match rng.below(6) {
        0 => format!(
            "{:04}-{:02}-{:02}",
            rng.below(10000),
            rng.below(14),
            rng.below(33)
        ),
        1 => format!(
            "{:04}W{:02}{}",
            rng.below(10000),
            rng.below(55),
            rng.below(9)
        ),
        2 => format!(
            "{:04}-W{:02}-{}",
            rng.below(10000),
            rng.below(55),
            rng.below(9)
        ),
        _ => rng
            .choice(&[
                "1970-01-01",
                "20000229",
                "2020-W53",
                "2027-01-15",
                "2027W025",
            ])
            .to_string(),
    };
    let sep = rng.choice(&["T", " ", "t", "💡", "-", "1"]);
    let clock = match rng.below(6) {
        0 => soup(rng, 4),
        1 => format!(
            "{:02}:{:02}:{:02}.{:09}",
            rng.below(26),
            rng.below(62),
            rng.below(62),
            rng.below(1_000_000_000)
        ),
        _ => rng
            .choice(&[
                "00",
                "08:00",
                "080000",
                "08:00:01",
                "23:59:59.999999",
                "01:00:00,1",
                "12.123",
                "09:12:13:4",
                "0030.1",
            ])
            .to_string(),
    };
    let zone = rng.choice(&[
        "Z",
        "Z",
        "+00:00",
        "-07",
        "+0130",
        "+01:23:45.123456",
        "-00:00:00.999",
        "-05:60",
        "+24:00",
        "",
    ]);
    Value::string(format!("{date}{sep}{clock}{zone}"))
}

#[test]
// machine_state.py: def observation_age(report, now)
fn observation_colon_after_seconds_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for suffix in [":", ":5", ":Z", ":5Z", ":123456Z", "+00:00:00:123456"] {
        let stamp = Value::string(format!("2026-01-01T00:00:00{suffix}"));
        let report = Value::object(vec![("observedAt", stamp), ("ageSeconds", Float(1.0))]);
        let now = Float(1_767_225_601.0);
        let result = state::observation_age(&report, &now).map(|age| age.unwrap_or(Null));
        cases.add("observation_age", vec![report, now], result);
    }
    cases.compare();
}

#[test]
// machine_state.py: def observation_age(report, now)
fn observation_basic_offsets_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for offset in ["+0000001", "-0102034", "+000000", "+00000012", "+000000.1"] {
        let stamp = Value::string(format!("1970-01-01T00:00:00{offset}"));
        let report = Value::object(vec![("observedAt", stamp), ("ageSeconds", Float(1.0))]);
        let now = Float(0.0);
        let result = state::observation_age(&report, &now).map(|age| age.unwrap_or(Null));
        cases.add("observation_age", vec![report, now], result);
    }
    cases.compare();
}

#[test]
// machine_state.py: def observation_age(report, now)
fn ages_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut add = |report: Value, now: Value| {
        let answer = state::observation_age(&report, &now).map(|v| v.unwrap_or(Null));
        cases.add("observation_age", vec![report, now], answer);
    };
    add(
        parse(r#"{"observedAt":"1970-01-01\ud80000:00:01Z"}"#),
        Float(2.0),
    );
    for s in [
        "",
        "Z",
        "0001-01-01T00:00:00.123456+23:59",
        "9999-12-31T23:59:59.999999-23:59",
        "2255-06-05T23:47:34.740993Z",
        "1684-07-28T00:12:25.259007Z",
        "2000-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2024-00-01T00Z",
        "2024-01-00T00Z",
        "2027-01-15T08:00:00.123456789Z",
        "2027-01-15T08:00:00",
        "2027-01-15",
        "20270115T080000+0000",
        "2020-W53-7T01:00:00-02:00",
        "2021-W53-2T12Z",
        "9999-W52-7T12Z",
        "1970-01-01T00:00:00.5-00:00:00.125",
        "1970-01-01T23:59:60Z",
        "1970-01-01T24:00Z",
        "1969-12-31T23:59:59.999999Z",
        "1970-01-01T12:13:14.123456abcZ",
        "2020-01-01T12Zjunk",
    ] {
        for now in [Float(0.0), Value::integer(1_800_000_000), Null, Bool(true)] {
            add(
                Value::object(vec![
                    ("observedAt", Value::string(s)),
                    ("ageSeconds", Value::integer(1)),
                ]),
                now,
            );
        }
    }
    for base in [
        "2024-02-29T08:30:59.234567+01:30",
        "2020W535T235959Z",
        "2020-W01-2T03:04-0500",
        "19700101T000000.000001+00:00:01.1",
    ] {
        for index in 0..base.len() {
            for replacement in ["", "0", "1", "9", ":", ".", "Z", "+", "-", "X", "é"] {
                let mut changed = base.to_string();
                changed.replace_range(index..=index, replacement);
                add(
                    Value::object(vec![("observedAt", Value::string(changed))]),
                    Float(0.0),
                );
            }
        }
    }
    for _ in 0..count {
        for observed in [stamp(&mut rng), sample(&mut rng), Null] {
            let age = sample(&mut rng);
            let now = if rng.below(3) == 0 {
                sample(&mut rng)
            } else {
                Float(0.0)
            };
            add(
                Value::object(vec![("observedAt", observed), ("ageSeconds", age)]),
                now,
            );
        }
    }
    add(Null, Null);
    cases.compare();
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn report(rng: &mut XorShift64Star) -> Value {
    let mut models = Vec::new();
    for _ in 0..rng.below(6) {
        models.push(Value::object(vec![
            (
                "loadedState",
                Value::string(rng.choice(&["loaded", "loaded", "inactive", "unknown"])),
            ),
            (
                "activity",
                Value::string(rng.choice(&["idle", "generating", "busy", "unknown"])),
            ),
        ]));
    }
    let mut report = Value::object(vec![
        ("ageSeconds", sample(rng)),
        (
            "health",
            Value::string(rng.choice(&["ok", "ok", "degraded", "down", "other"])),
        ),
        (
            "modelsComplete",
            rng.choice(&[Bool(true), Bool(true), Bool(false), Value::integer(1)])
                .clone(),
        ),
        ("models", Array(models)),
        (
            "handsOff",
            rng.choice(&[Bool(true), Bool(false), Value::integer(1), Null])
                .clone(),
        ),
        ("promptTokensPerSecond", sample(rng)),
        ("generationTokensPerSecond", sample(rng)),
    ]);
    match rng.below(10) {
        0 => return sample(rng),
        1 => report.set("observedAt", stamp(rng)),
        2 => report.set("observedAt", Value::string("2027-01-15T08:00:01Z")),
        3 => report.set("models", sample(rng)),
        4 => report.set("observedAt", sample(rng)),
        _ => (),
    }
    report
}

// machine_state.py: def platform_name(value)
fn platform(rng: &mut XorShift64Star) -> Value {
    if rng.below(8) == 0 {
        sample(rng)
    } else {
        Value::string(rng.choice(&["windows", "mac", "macos", "linux", "windows", "MAC"]))
    }
}

// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn summary(cases: &mut Cases, args: [Value; 7]) {
    let [host, platform, report, now, trust, reason, window] = &args;
    let result = state::machine_summary(host, platform, report, now, trust, reason, window);
    cases.add("machine_summary", args.into(), result);
}

#[test]
// machine_state.py: def machine_summary(host, platform, report=None, *, now, trust="unverified", reason=None, fresh_seconds=None)
fn reports_and_expiry_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let now = Value::integer(1_800_000_000);
    let host = Value::string("device");
    let trust = Value::string("authenticated");
    let good = parse(
        r#"{"ageSeconds":1,"health":"ok","handsOff":false,"modelsComplete":true,"models":[{"loadedState":"loaded","activity":"generating"},{"loadedState":"inactive"}],"promptTokensPerSecond":0,"generationTokensPerSecond":1.5}"#,
    );
    let timed = parse(
        r#"{"ageSeconds":10,"health":"ok","modelsComplete":true,"models":[{"loadedState":"loaded","activity":"idle","slotObservedUnix":1},{"loadedState":"loaded","activity":"busy","slotObservedUnix":0}]}"#,
    );
    for at in [15., 15.001] {
        summary(
            &mut cases,
            [
                host.clone(),
                Value::string("windows"),
                timed.clone(),
                Float(at),
                trust.clone(),
                Null,
                Null,
            ],
        );
        expire(
            &mut cases,
            parse(
                r#"[{"state":"up","platform":"windows","ageSeconds":10,"slotObservedUnix":0,"busyCount":1}]"#,
            ),
            Float(at),
        );
    }
    for name in ["mac", "macos", "windows", "linux", "unknown"] {
        for level in state::TRUST_LEVELS {
            for age in [
                "-2.000001",
                "-2",
                "0",
                "3",
                "3.000001",
                "30",
                "30.000001",
                "NaN",
                "null",
                "true",
            ] {
                let mut data = good.clone();
                data.set("ageSeconds", parse(age));
                summary(
                    &mut cases,
                    [
                        host.clone(),
                        Value::string(name),
                        data,
                        now.clone(),
                        Value::string(level),
                        Null,
                        Null,
                    ],
                );
            }
        }
    }
    for reason in state::UNKNOWN_REASONS.into_iter().chain(["invalid"]) {
        for data in [good.clone(), Null] {
            summary(
                &mut cases,
                [
                    host.clone(),
                    Value::string("windows"),
                    data,
                    now.clone(),
                    trust.clone(),
                    Value::string(reason),
                    Null,
                ],
            );
        }
    }
    for (age, limit) in [
        ("9007199254740993", "9007199254740992.0"),
        ("9007199254740992.0", "9007199254740993"),
        ("1.01", "1"),
        ("45", "46"),
        ("0", "0"),
        ("1", "true"),
        ("0", "Infinity"),
    ] {
        let mut data = good.clone();
        data.set("ageSeconds", parse(age));
        summary(
            &mut cases,
            [
                host.clone(),
                Value::string("mac"),
                data,
                now.clone(),
                trust.clone(),
                Null,
                parse(limit),
            ],
        );
    }
    for models in [
        "[]",
        "[true]",
        r#"[{"loadedState":"inactive"}]"#,
        r#"[{"loadedState":"loaded"}]"#,
        r#"[{"loadedState":"loaded","activity":"busy"},{"loadedState":"loaded","activity":"idle"}]"#,
    ] {
        for health in ["ok", "degraded", "down", ""] {
            let mut data = good.clone();
            data.set("health", Value::string(health));
            data.set("models", parse(models));
            summary(
                &mut cases,
                [
                    host.clone(),
                    Value::string("windows"),
                    data,
                    now.clone(),
                    trust.clone(),
                    Null,
                    Null,
                ],
            );
        }
    }
    for _ in 0..count {
        let name = platform(&mut rng);
        cases.add(
            "platform_name",
            vec![name.clone()],
            Ok(state::platform_name(&name).map_or(Null, Value::string)),
        );
        let level = if rng.below(5) == 0 {
            sample(&mut rng)
        } else {
            Value::string(rng.choice(&state::TRUST_LEVELS))
        };
        let reason = match rng.below(8) {
            0 => sample(&mut rng),
            1 => Value::string(rng.choice(&state::UNKNOWN_REASONS)),
            _ => Null,
        };
        let at = if rng.below(4) == 0 {
            sample(&mut rng)
        } else {
            now.clone()
        };
        let window = sample(&mut rng);
        summary(
            &mut cases,
            [
                Value::string(soup(&mut rng, 4)),
                name,
                report(&mut rng),
                at,
                level,
                reason,
                window,
            ],
        );
    }
    for raw in [
        r#"[{"state":"unknown","reasonCode":"refused","ageSeconds":999,"platform":"mac"},{"state":"up","platform":"mac","ageSeconds":4,"freshForSeconds":5},{"state":"down","platform":"windows","ageSeconds":-3}]"#,
        r#"[{"state":"up","freshForSeconds":1,"ageSeconds":2,"loadedCount":3,"handsOff":true},{"platform":"mac","ageSeconds":-2},{}]"#,
        r#"[{"state":"down","observedAt":"2027-01-15T08:00:00Z","platform":"linux","ageSeconds":99}]"#,
        "null",
        "[]",
        "[1]",
        "{}",
    ] {
        expire(&mut cases, parse(raw), now.clone());
    }
    for _ in 0..count {
        let mut rows = Vec::new();
        for _ in 0..rng.below(6) {
            let mut row = good.clone();
            row.set(
                "state",
                Value::string(rng.choice(&["up", "down", "unknown"])),
            );
            row.set("platform", platform(&mut rng));
            row.set("freshForSeconds", sample(&mut rng));
            row.set("ageSeconds", sample(&mut rng));
            if rng.below(3) == 0 {
                row.set("observedAt", stamp(&mut rng));
            }
            rows.push(row);
        }
        expire(&mut cases, Array(rows), now.clone());
    }
    cases.compare();
}

// machine_state.py: def expire_machines(rows, now)
fn expire(cases: &mut Cases, rows: Value, now: Value) {
    let mut updated = rows.clone();
    let result = state::expire_machines(&mut updated, &now).map(|_| ());
    cases.add("expire_machines", vec![rows, now], result.map(|_| updated));
}

// machine_state.py: def _local_model_counts(models, cli_live)
fn model(rng: &mut XorShift64Star) -> Value {
    let id = rng.choice(&["a", "b", "a", "c", ""]);
    let mut row = Value::object(vec![
        ("id", Value::string(id)),
        (
            "host",
            Value::string(rng.choice(&["mac", "mac", "mac", "pc"])),
        ),
        (
            "loaded",
            rng.choice(&[Bool(true), Bool(true), Bool(false), Null, Value::integer(1)])
                .clone(),
        ),
        (
            "state",
            Value::string(rng.choice(&["busy", "generating", "idle", "idle", "unknown"])),
        ),
        (
            "source",
            Value::string(rng.choice(&["lms-ps", "lmstudio-api"])),
        ),
        (
            "ageSeconds",
            Float(*rng.choice(&[0.0, 1.0, 2.0000005, 3.000001])),
        ),
    ]);
    if rng.below(3) != 0 {
        row.set("modelKey", Value::string(rng.choice(&["x", "x", "y", "a"])));
    }
    if rng.below(3) == 0 {
        row.set("instanceId", Value::string(rng.choice(&["a", "b", "c"])));
    }
    if rng.below(3) == 0 {
        row.set(
            "loadedInstanceIds",
            parse(rng.choice(&["[]", r#"["a"]"#, r#"["b","a"]"#, "null", "true"])),
        );
    }
    if rng.below(4) == 0 {
        row.set(
            "metadata",
            Value::object(vec![
                ("loadedInstances", Array(vec![Null])),
                (
                    "loadedInstanceCount",
                    rng.choice(&[Value::integer(1), Value::integer(2), Bool(true), Null])
                        .clone(),
                ),
            ]),
        );
    }
    if rng.below(5) == 0 {
        row.set(
            rng.choice(&["id", "modelKey", "ageSeconds", "loaded", "instanceId"]),
            sample(rng),
        );
    }
    row
}

#[test]
// machine_state.py: def _local_model_counts(models, cli_live)
fn nan_model_groups_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let row = Value::object(vec![("id", Float(f64::NAN)), ("loaded", Bool(true))]);
    let result = state::local_model_counts([&row, &row], false);
    cases.add("repeat_model", vec![row], result);
    let other_nan = Float(f64::from_bits(f64::NAN.to_bits() ^ 1));
    let models = vec![
        parse(r#"{"id":NaN,"loaded":true}"#),
        Value::object(vec![("modelKey", other_nan), ("loaded", Bool(false))]),
    ];
    let result = state::local_model_counts(&models, false);
    cases.add(
        "_local_model_counts",
        vec![Array(models), Bool(false)],
        result,
    );
    for key in ["id", "modelKey"] {
        let models = [true, false]
            .map(|loaded| Value::object(vec![(key, Float(f64::NAN)), ("loaded", Bool(loaded))]));
        let result = state::local_model_counts(&models, false);
        cases.add(
            "_local_model_counts",
            vec![Array(models.into()), Bool(false)],
            result,
        );
    }
    cases.compare();
}

#[test]
// machine_state.py: def _local_model_counts(models, cli_live)
fn nan_instance_coverage_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let models = vec![
        parse(r#"{"id":"m","loaded":true,"source":"lmstudio-api","loadedInstanceIds":[NaN]}"#),
        parse(
            r#"{"modelKey":"m","id":"a","instanceId":NaN,"loaded":true,"source":"lms-ps","state":"idle"}"#,
        ),
    ];
    let result = state::local_model_counts(&models, true);
    cases.add(
        "_local_model_counts",
        vec![Array(models), Bool(true)],
        result,
    );
    cases.compare();
}

#[test]
// machine_state.py: def machines_summary(snapshot, peers)
fn nan_peer_ids_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let snapshot = parse(r#"{"sampledAt":1800000000}"#);
    let peer = parse(r#"{"source":{"platform":"windows","host":"pc","node":NaN}}"#);
    let peers = Array(vec![peer.clone(), peer]);
    let result = state::machines_summary(&snapshot, &peers);
    cases.add("machines_summary", vec![snapshot, peers], result);
    cases.compare();
}

#[test]
// machine_state.py: def _local_model_counts(models, cli_live)
fn model_aliases_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut add = |models: Vec<Value>| {
        for live in [false, true] {
            let answer = state::local_model_counts(&models, live);
            cases.add(
                "_local_model_counts",
                vec![Array(models.clone()), Bool(live)],
                answer,
            );
        }
    };
    for raw in [
        "[]",
        "[null]",
        r#"[{"modelKey":["x"]}]"#,
        r#"[{"id":true},{"id":1.0},{"id":1},{"id":"1"},{}]"#,
        r#"[{"loaded":true,"state":"idle","source":"lms-ps","loadedInstanceIds":[[]]}]"#,
        r#"[{"loaded":true,"state":"idle","source":"lms-ps","instanceId":{"x":1}}]"#,
    ] {
        let Array(rows) = &mut parse(raw) else {
            panic!("array")
        };
        add(std::mem::take(rows));
    }
    for coverage in [r#"["a","b"]"#, r#"["a"]"#, r#"["a","a"]"#, "null", "[]"] {
        let mut api = parse(r#"{"id":"m","loaded":true,"source":"lmstudio-api"}"#);
        api.set("loadedInstanceIds", parse(coverage));
        let cli = parse(
            r#"{"modelKey":"m","id":"alias","instanceId":"a","loaded":true,"source":"lms-ps","state":"idle"}"#,
        );
        add(vec![api.clone(), cli.clone()]);
        for status in ["idle", "busy", "generating", "unknown"] {
            let mut second = cli.clone();
            second.set("instanceId", Value::string("b"));
            second.set("state", Value::string(status));
            add(vec![api.clone(), cli.clone(), second]);
        }
    }
    for _ in 0..count {
        add((0..rng.below(9)).map(|_| model(&mut rng)).collect());
    }
    cases.compare();
}

// machine_state.py: def local_summary(snapshot)
fn snapshot(rng: &mut XorShift64Star) -> Value {
    let mut sources = Vec::new();
    for _ in 0..rng.below(5) {
        let mut source = Value::object(vec![
            (
                "id",
                Value::string(rng.choice(&["lmstudio-api", "lms-ps", "other"])),
            ),
            (
                "state",
                Value::string(rng.choice(&["live", "live", "live", "error"])),
            ),
            (
                "reasonCode",
                Value::string(rng.choice(&["timeout", "asleep", "bad"])),
            ),
        ]);
        if rng.below(4) == 0 {
            source.set("ageSeconds", sample(rng));
        }
        if rng.below(4) == 0 {
            source.set("modelsComplete", Bool(false));
        }
        sources.push(source);
    }
    let now = if rng.below(8) == 0 {
        sample(rng)
    } else {
        Float(1_800_000_000.123456)
    };
    Value::object(vec![
        ("sampledAt", now),
        ("sources", Array(sources)),
        (
            "models",
            Array((0..rng.below(5)).map(|_| model(rng)).collect()),
        ),
        (
            "localInstanceObservations",
            Array((0..rng.below(3)).map(|_| model(rng)).collect()),
        ),
    ])
}

// machine_state.py: def machines_summary(snapshot, peers)
fn peer(rng: &mut XorShift64Star) -> Value {
    let mut source = Value::object(vec![
        ("platform", platform(rng)),
        (
            "host",
            Value::string(rng.choice(&["pc", "pc", "second", "mac", ""])),
        ),
        (
            "state",
            Value::string(rng.choice(&["live", "recorded", "error"])),
        ),
        ("trust", Value::string(rng.choice(&state::TRUST_LEVELS))),
        (
            "reasonCode",
            Value::string(rng.choice(&["timeout", "refused", "not_known"])),
        ),
        ("ageSeconds", sample(rng)),
    ]);
    if rng.below(2) == 0 {
        source.set(
            "node",
            Value::string(rng.choice(&["mac", "node-1", "node-2"])),
        );
    }
    if rng.below(6) == 0 {
        source.set("node", sample(rng));
    }
    for key in [
        "label",
        "reportedHost",
        "diagnostics",
        "diagnosticsTruncated",
    ] {
        if rng.below(3) == 0 {
            source.set(key, sample(rng));
        }
    }
    let mut entry = Value::object(vec![("source", source)]);
    if rng.below(3) != 0 {
        entry.set("feed", report(rng));
    }
    entry
}

#[test]
// machine_state.py: def machines_summary(snapshot, peers)
fn local_and_peer_rows_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let mut add = |snapshot: Value, peers: Value| {
        cases.add(
            "local_summary",
            vec![snapshot.clone()],
            state::local_summary(&snapshot),
        );
        let result = state::machines_summary(&snapshot, &peers);
        if let Ok(rows) = &result {
            expire(&mut cases, rows.clone(), Float(1_800_000_004.5));
        }
        cases.add("machines_summary", vec![snapshot, peers], result);
    };
    for raw in [
        "{}",
        "null",
        r#"{"sampledAt":0}"#,
        r#"{"sampledAt":1,"sources":null}"#,
        r#"{"sampledAt":1,"sources":[{"id":[]}]}"#,
        r#"{"sampledAt":1,"sources":[{"id":"lmstudio-api","state":"live"},{"id":"lmstudio-api","state":"error","reasonCode":"timeout"}]}"#,
        r#"{"sampledAt":0,"sources":[{"id":"lms-ps","state":"live"}],"models":[{"host":"mac","loaded":true}]}"#,
        r#"{"sampledAt":-1.0000015,"sources":[{"id":"lms-ps","state":"live"}],"models":[]}"#,
        r#"{"sampledAt":null,"sources":[{"id":"lms-ps","state":"live"}]}"#,
        r#"{"sampledAt":1e100,"sources":[{"id":"lms-ps","state":"live"}]}"#,
        r#"{"sampledAt":9007199254740993,"sources":[{"id":"lms-ps","state":"live","ageSeconds":9007199254740992}]}"#,
        r#"{"sampledAt":1800000000,"sources":[{"id":"lmstudio-api","state":"live"},{"id":"lms-ps","state":"live"}],
            "models":[{"host":"mac","id":"m","loaded":true,"loadedInstanceIds":["a"],"ageSeconds":1}],
            "localInstanceObservations":[{"host":"mac","modelKey":"m","id":"a","source":"lms-ps","loaded":true,"state":"idle","ageSeconds":2}]}"#,
    ] {
        add(parse(raw), Array(vec![]));
    }
    for raw in [
        "null",
        "[null]",
        r#"[{"source":null}]"#,
        r#"[{"source":{"platform":"windows","host":"a","node":[1]}}]"#,
        r#"[{"source":{"host":"pc","node":"pair","platform":"windows","label":"desktop","state":"recorded","trust":"share-reported","reportedHost":"other","diagnostics":["x"],"diagnosticsTruncated":false},"feed":{"health":"down","ageSeconds":1,"handsOff":true}},
            {"source":{"host":"fallback","node":"pair","platform":"windows"}},
            {"source":{"host":"mac","platform":"macos"}},
            {"source":{"host":"pc","node":"pair","platform":"linux","ageSeconds":2,"reasonCode":"timeout"}}]"#,
    ] {
        add(parse(r#"{"sampledAt":1800000000}"#), parse(raw));
    }
    for _ in 0..count {
        let peers = Array((0..rng.below(7)).map(|_| peer(&mut rng)).collect());
        add(snapshot(&mut rng), peers);
    }
    cases.compare();
}
