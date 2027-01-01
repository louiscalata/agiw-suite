mod checkout;
pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::{num, s};
use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::suite_lanes_frontier as lanes;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use suite_oracle::{corpus, soup, Oracle, XorShift64Star};
use Value::{Array, Bool, Float, Null, String as Text};

const SCRIPT: &str = include_str!("suite_lanes_frontier.pyfragment");
const NOW: f64 = 1735689600.;
const MICROS: i64 = 1735689600000000;
const CUTOFF: f64 = NOW - 86_400.;
const TAIL: usize = 256 * 1024;

// suite_lanes_frontier.py: def _files(path, pattern="*")
fn filename(p: &Path) -> Value {
    s(p.to_str().unwrap())
}

// suite_lanes_frontier.py: def _lane_ledger(config, lane_id)
fn ledger_path(config: &Value, lane: &str) -> PathBuf {
    PathBuf::from(
        agiw_orchestrator_mcp::python_str::fsencode(&lanes::lane_ledger(config, lane)).unwrap(),
    )
}

// suite_lanes_frontier.py: def _records(path)
fn ledger(path: &Path, rows: &[Value], prefix: &[u8], delay: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut wire = prefix.to_vec();
    for row in rows {
        wire.extend(json::dumps(row, json::DUMPS_COMPACT).as_bytes());
        wire.extend(b"\r\n");
    }
    fs::write(path, wire).unwrap();
    File::open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(NOW as u64 - delay))
        .unwrap();
}

// suite_lanes_frontier.py: def _shared_ledger_state(rows, now)
fn retry(delay: Option<i64>) -> Value {
    delay.map_or(Null, |n| Value::integer(n as i128))
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn collection((lanes, routes, errors): (Vec<Value>, Vec<Value>, Vec<Value>)) -> Value {
    Array(vec![Array(lanes), Array(routes), Array(errors)])
}

// suite_lanes_frontier.py: def _codex(config, now, errors)
fn session(base: &Path, i: usize, rng: &mut XorShift64Star) {
    let start = if i.is_multiple_of(3) {
        "2020-01-01"
    } else {
        "2024-12-31T23:50:00Z"
    };
    let rate = Value::object(vec![
        (
            "primary",
            Value::object(vec![
                ("used_percent", num(rng.below(128))),
                ("resets_in_seconds", num(rng.below(1800))),
            ]),
        ),
        (
            "secondary",
            Value::object(vec![
                ("used_percent", num(rng.below(125))),
                (
                    "resets_at",
                    if i % 2 == 1 {
                        s("2025-01-01T01:00:00Z")
                    } else {
                        Null
                    },
                ),
            ]),
        ),
    ]);
    let mut rows = vec![
        Value::object(vec![
            ("type", s("session_meta")),
            ("timestamp", s(start)),
            ("payload", Value::object(vec![("cwd", s("path/example"))])),
        ]),
        Value::object(vec![
            ("type", s("event_msg")),
            ("timestamp", s("2024-12-31T23:59:59.999Z")),
            ("payload", Value::object(vec![("type", s("task_started"))])),
        ]),
        Value::object(vec![
            ("event", s("event_msg")),
            ("created_at", Float(NOW - 2.)),
            (
                "payload",
                Value::object(vec![("info", Value::object(vec![("rate_limits", rate)]))]),
            ),
        ]),
        Value::object(vec![
            (
                "kind",
                s(rng.choice(&["run.completed", "response.error", "done", "success"])),
            ),
            ("time", s("2025-01-01T00:00:04.250Z")),
            ("status", num(if i.is_multiple_of(5) { 429 } else { 200 })),
        ]),
    ];
    if i.is_multiple_of(7) {
        rows.truncate(1);
    }
    if !i.is_multiple_of(8) {
        let relative = if i % 4 == 1 {
            ".codex/logs/demo.txt"
        } else {
            ".codex/sessions/2025/demo.jsonl"
        };
        ledger(&base.join(relative), &rows, b"not-json\n", 15);
    }
    if !i.is_multiple_of(6) {
        ledger(
            &base.join(".claude/projects/x/session.jsonl"),
            &rows,
            b"null\n",
            rng.below(1200) as u64,
        );
        ledger(
            &base.join(".local/state/nisi/reports/example"),
            &rows,
            b"",
            50,
        );
    }
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn prepare(base: &Path, i: usize, rng: &mut XorShift64Star, sample: &Value) -> (Value, Value) {
    fs::create_dir_all(base.join("bin")).unwrap();
    let versions = [
        "[project]\nversion = \"2.4.1\" # test\n",
        "[project]\nversion = '3.9.2'\n",
        "[project]\nname = \"sample\"\n",
        "[project]\nversion = 3\n",
        "[project]\nversion = invalid\n",
        "project.version = \"1.2.3\"\n",
        "project = { version = '4' }\n",
        "[project",
        "invalid",
        "project = false",
        "[project]\nversion = '1'\nversion = '2'\n",
        "[project]\nversion = \"abc\n",
        "[project]\nversion = \"\"\"foo\"\"\"\n",
        "[project]\nversion = '''\nfoo\nbar'''\n",
    ];
    fs::write(base.join("pyproject.toml"), versions[i % versions.len()]).unwrap();
    if i % 3 == 1 {
        let exe = base.join("bin/nisi");
        fs::write(&exe, []).unwrap();
        fs::set_permissions(exe, fs::Permissions::from_mode(0o700)).unwrap();
        let body: Option<&[u8]> = match (i / 3) % 8 {
            0 => Some(b"{\"version\":\"1.2.3\"}"),
            1 => Some(b"{\"version\":\"1.2.3\\n\"}"),
            2 => Some(b"{\"version\":\"1.2.1000\"}"),
            3 => Some(b"{\"version\":3}"),
            4 => Some(b"[\"1.2.3\"]"),
            5 => Some(b"{"),
            6 => Some(b"\xff{\"version\":\"9.9.9\"}"),
            _ => None,
        };
        if let Some(body) = body {
            fs::write(base.join("package.json"), body).unwrap();
        }
    }
    if i % 3 == 2 {
        fs::write(base.join("bin/agiw-jev"), []).unwrap();
    }
    session(base, i, rng);
    let config = Value::object(vec![
        ("home", filename(base)),
        ("repo_dir", filename(base)),
        ("path", filename(&base.join("bin"))),
        ("codex_show_project_names", Bool(i.is_multiple_of(2))),
        ("free_pool_caller", Bool(i.is_multiple_of(4))),
        (
            "ledgers",
            Value::object(vec![("gemini-neon", s("custom/gemini.jsonl"))]),
        ),
    ]);
    let outcome = *rng.choice(&[
        "ok", "429", "error", "timeout", "success", "failed", "unknown",
    ]);
    let row = Value::object(vec![
        ("at", s("2024-12-31T23:59:00Z")),
        ("outcome", s(outcome)),
        ("task", sample.clone()),
        (
            "kind",
            s(rng.choice(&[
                "task-pre",
                "task-post",
                "triage",
                "route",
                "error",
                "triage-post",
            ])),
        ),
        ("id", sample.clone()),
        ("flagged", num(rng.below(2))),
        ("ok", num(rng.below(4))),
        ("lane", s("route")),
        (
            "http_status",
            num(if i.is_multiple_of(3) { 429 } else { 200 }),
        ),
        (
            "retry_after_s",
            rng.choice(&[
                num(300),
                num(0),
                s("60.9"),
                s("1e400"),
                s("99999999"),
                s("NaN"),
                Float(-3.45),
                Bool(true),
                Null,
            ])
            .clone(),
        ),
    ]);
    let later = Value::object(vec![
        (
            "at",
            if i.is_multiple_of(9) {
                Float(NOW)
            } else {
                s("2025-01-01T00:00:00Z")
            },
        ),
        ("status", num(200)),
        ("outcome", s("ok")),
        ("event", s("pre")),
    ]);
    let rows = [row.clone(), later];
    let source = ledger_path(&config, "gemini-neon");
    let prefix = if i == 0 {
        vec![b'x'; 256 * 1024 + 34]
    } else {
        b"invalid\r\n\xff\r{}\nnull\n".to_vec()
    };
    ledger(&source, if i % 5 == 2 { &[] } else { &rows }, &prefix, 10);
    for (idx, id) in ["codex-free-pool", "mythos", "astra", "jev"]
        .into_iter()
        .enumerate()
    {
        if (i + idx).is_multiple_of(4) {
            continue;
        }
        ledger(
            &ledger_path(&config, id),
            &rows[..(i + idx) % 3],
            b"",
            idx as u64,
        );
    }
    (config, row)
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn evaluate(config: &Value, sample: &Value, timestamp: &Value, row: &Value, limit: usize) -> Value {
    let source = ledger_path(config, "gemini-neon");
    let mut errors = Vec::new();
    let (rows, _) = lanes::ledger_rows(&source, Some(&mut errors)).unwrap();
    let (limited, delay, reset) = lanes::rate_fields(row, MICROS).unwrap();
    let state = lanes::shared_ledger_state(&rows, MICROS).unwrap();
    let shared = state.map_or_else(
        || Array(vec![Null; 4]),
        |state| {
            Array(vec![
                s(state.state),
                state.latest.clone(),
                retry(state.retry),
                lanes::stamp(state.reset),
            ])
        },
    );
    let mut direct = vec![
        s(lanes::home(config)),
        s(lanes::path(config, "ledgers.gemini-neon", "fallback")),
        filename(&source),
        lanes::safe(sample, limit),
        lanes::stamp(lanes::iso(timestamp)),
        lanes::lane(
            "sample",
            "tool",
            2,
            "Example",
            "unknown",
            match sample {
                Text(t) => Some(t),
                _ => None,
            },
        ),
        Array(
            lanes::files(source.parent().unwrap(), "**/*.jsonl")
                .iter()
                .map(|path| filename(path))
                .collect(),
        ),
        num(lanes::read_tail(&source).unwrap().len()),
        Array(lanes::records(&source).unwrap()),
        Value::string(lanes::event_type(row)),
        Array(rows),
        Array(errors),
        Array(vec![Bool(limited), retry(delay), lanes::stamp(reset)]),
        shared,
    ];
    let mut errors = Vec::new();
    let (cli, routes) = lanes::codex(config, MICROS, &mut errors).unwrap();
    let claude = lanes::claude(config, MICROS, &mut errors).unwrap();
    let (jev, tasks) = lanes::jev(config, MICROS, &mut errors).unwrap();
    direct.extend([
        Array(vec![cli, Array(routes)]),
        claude,
        Array(vec![jev, Array(tasks)]),
        lanes::nisi(config, MICROS, &mut errors),
        Array(errors),
    ]);
    let frontier = match lanes::collect_frontier_lanes(NOW, config) {
        Ok(result) => Array(vec![s("ok"), collection(result)]),
        Err((class, msg)) => Array(vec![s(class), Value::string(msg)]),
    };
    let result = Array(vec![
        Array(direct),
        frontier,
        collection(lanes::collect_tool_lanes(checkout::root(), NOW, config)),
    ]);
    Array(vec![Array(vec![s("ok"), result]), s(""), s("")])
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn project_check() -> impl FnMut(&str) {
    let mut oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![
        ("home", filename(&oracle.home)),
        ("repo_dir", filename(&oracle.home)),
        ("path", filename(&oracle.home)),
    ]);
    move |project: &str| {
        fs::write(oracle.home.join("pyproject.toml"), project).unwrap();
        let tools = collection(lanes::collect_tool_lanes(checkout::root(), NOW, &config));
        let actual = Array(vec![Array(vec![s("ok"), tools]), s(""), s("")]);
        assert_eq!(
            actual,
            oracle.ask(&Value::object(vec![("project_worker", config.clone())])),
            "{project:?}"
        );
    }
}

#[test]
// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn project_toml_document() {
    let mut check = project_check();
    for project in [
        "[[project]]\nversion = '2'",
        "project = 1.2",
        "project = 2024-02-29",
        "project = 12:34:56",
        "project = 1979-05-27t07:32:00.1234567z",
        "project = false\nbad = ?",
        "project . \"vers\\u0069on\" = '3'",
        "'project.version' = '4'",
        "project.version = [\"2\"]",
        "project.version = { value = '2' }",
        "project.version = ''",
        "project = { x = [', version = 2'], 'version' = '5' }",
        "project = { version = '6', version = 2 }",
        "project = { version = {} }\n[project.other]",
        "project.version = '7'\n[project]",
        "[project.sub]\nversion = '8'\n[project]\nversion = '9'",
        "[project]\nversion = \"a\\U0001F600\tb\"",
        "[project]\nversion = \"\\q\"",
        "[project]\nversion = \"\\/\"",
        "[project]\nversion = \"\\uD800\"",
        "[project]\nversion = \"\\U00110000\"",
        "[project]\nversion = \"\\u00é0\"",
        "[project]\nversion = \"\"\"a\\  \n  \n b\"\"c\"\"\"",
        "[project]\nversion = \"a\u{7f}b\"",
        "[project]\nversion = 'a\u{1}b'",
        "# bad\u{1}\n[project]",
        "[project]\nitems = [\n'v', # ]\n {x = [1, 2,]}, ]\nversion = '1'",
        "[project]\nversion = '1'\n[project]",
        "[project]\nversion = '1'\n[project.version]",
        "[project]\nversion = '1'\n[[other]]\na.b=1\n[[other]]\na.b=2",
        "[project]\nversion = '1'\nname = {a = 1\n}",
    ] {
        check(project);
    }
    for other in [
        "x =",
        "x = 01",
        "x = 1__0",
        "x = 2023-02-29",
        "x = 24:00:00",
        "x = [",
        "x = [1, 2",
        "x = {a=1,}",
        "x = \"unterminated\n",
        "x = '''unterminated",
        "x = \"\\x00\"",
        "x = 1\nx = 2",
        "a.b = 1\na = 2",
        "a = []\na.b = 1",
        "= 1",
        "[a]\n[a]",
        "[a.]",
        "[a]]",
        "[[a]",
        "[[a]]\n[a]",
        "[a.b]\n[a]\nb.x = 1",
    ] {
        check(&format!("[project]\nversion = '1'\n[other]\n{other}"));
    }
}

#[test]
// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn project_toml_limits() {
    let mut check = project_check();
    for depth in [495, 496] {
        check(&format!(
            "project.version='test'\nother={}0{}",
            "[".repeat(depth),
            "]".repeat(depth)
        ));
    }
    for (open, value, close, limit) in [
        ("[", "1", "]", 496),
        ("[", "\"\\u00e9\"", "]", 494),
        ("[", "\"\\q\"", "]", 494),
        ("[", "{v=\"\"\"a\\\nb\"\"\"}", "]", 492),
        ("{a=", "true", "}", 330),
    ] {
        for depth in [limit, limit + 1, 5000] {
            check(&format!(
                "x={}{value}{}",
                open.repeat(depth),
                close.repeat(depth)
            ));
        }
    }
    check(&format!("{}x=1", "a.".repeat(1000)));
    check(&format!("x={}", "9".repeat(4301)));
    let date = "1979-05-27T07:32:00+17:29";
    let nested = format!("x={}{date}{}", "[".repeat(496), "]".repeat(496));
    check(&nested);
    check(&format!("x={date}"));
    check(&nested);
}

#[test]
// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn project_version_endings() {
    let mut check = project_check();
    for project in [
        "[project]\nversion = \"1\" garbage",
        "[project]\nversion='1'garbage\n",
        "[project]\nversion = \"1\" \"2\" # comment",
        "[project]\nversion = '1',",
        "[project]\nversion = \"1\" \tother = true",
        "[project]\nversion = \"1\"\u{a0}",
        "[project]\n  version = \"β\\\"#\" \t? # comment\r\n",
        "[project]\nversion = \"1\" # invalid\u{7f}",
        "[project]\nversion = '''1'''suffix",
        "[project]\nversion = \"\"\"\nβ\nend\"\"\" !",
        "project.version = '1' # a comment\n",
        "project.version = \"1\"#comment",
        "[project]\r\nversion = \"β#1\" \t\r\n",
        "[project]\nversion='1' \t",
        "[project]\nversion = \"\"\"1\"\"\"\" # comment",
        "project = { version = '1' garbage }",
        "project = { version = \"1\" } garbage",
        "project = { version = \"1\" } # comment",
        "project = { name = 'demo, test', version = '1,2', other = 2 }",
        "[project]\nversion = 1 garbage",
        "[project]\nversion = 1.2xyz",
        "[project]\nversion = true garbage",
        "[project]\nversion = -1_123.4_5e+08 # number",
        "[project]\nversion = 0xa_B",
        "[project]\nversion = 0b10_01",
        "[project]\nversion = 0o7_1",
        "[project]\nversion = inf",
        "[project]\nversion = 2025-01-01",
        "[project]\nversion = 2025-01-01 03:02:01.1+01:00",
        "[project]\nversion = 03:02:01.23",
    ] {
        check(project);
    }
    let (mut rng, count) = corpus(64);
    for _ in 0..count {
        let value = rng.choice(&[
            "'1'",
            "\"β\"",
            "'''1'''",
            "\"\"\"a\nb\"\"\"",
            "1.2",
            "false",
            "0o7",
        ]);
        let separator = rng.choice(&["", " \t", "#", "\t #"]);
        let tail = soup(&mut rng, 10).replace(['\r', '\n'], " ");
        check(&format!("[project]\nversion = {value}{separator}{tail}"));
    }
}

#[test]
// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn metadata() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(64);
    let timestamps = [
        s("2024-12-31T23:00:00-01:00"),
        s("2025-01-01"),
        s("20250101"),
        s("2025-01-01 00:00:00.012Z"),
        s("2025-W01-3"),
        s("2024-02-30"),
        s("bad"),
        s("2025-01-01T01:00:00.000001+01:00"),
        Float(-0.2),
        num(0),
        Bool(true),
        Null,
    ];
    let samples = [
        "",
        "sk-abcdefgh",
        "Bearer x\tfoo",
        "a+b@example.invalid",
        "192.0.2.2",
        "a.192.0.2.2",
        " \r\n\t hi\t\r\nthere ",
        "123.123.123.123",
        "⚙",
    ];
    let boundary = count + timestamps.len();
    for i in 0..=boundary {
        let base = oracle.home.join(i.to_string());
        let sample = if i == boundary {
            json::loads_with_message(&format!(r#""{}\ud800x""#, "x".repeat(159))).unwrap()
        } else if i < samples.len() {
            s(samples[i])
        } else {
            Value::string(format!(
                "{} {} {}",
                soup(&mut rng, 15),
                rng.choice(&samples),
                soup(&mut rng, 10)
            ))
        };
        let timestamp = timestamps
            .get(i)
            .unwrap_or_else(|| rng.choice(&timestamps))
            .clone();
        let (config, row) = prepare(&base, i, &mut rng, &sample);
        let limit = if i < samples.len() || i == boundary {
            160
        } else {
            rng.below(128)
        };
        if i == 0 {
            let mut event = row.clone();
            event.set(
                "type",
                json::loads_with_message(r#""StaRt\ud800""#).unwrap(),
            );
            let actual = evaluate(&config, &sample, &timestamp, &event, limit);
            let case = Array(vec![
                config.clone(),
                sample.clone(),
                timestamp.clone(),
                event,
                num(limit),
            ]);
            assert_eq!(actual, oracle.ask(&case));
        }
        let actual = evaluate(&config, &sample, &timestamp, &row, limit);
        let case = Array(vec![config, sample, timestamp, row, num(limit)]);
        let expected = oracle.ask(&case);
        assert_eq!(actual, expected, "case {i} {case:?}");
        fs::remove_dir_all(&base).unwrap();
    }
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn check_frontier(oracle: &mut Oracle, relative: &str, data: &str) {
    ledger(&oracle.home.join(relative), &[], data.as_bytes(), 1);
    check_frontier_files(oracle, data);
}

// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn check_frontier_files(oracle: &mut Oracle, data: &str) {
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let answer = match lanes::collect_frontier_lanes(NOW, &config) {
        Ok(result) => Array(vec![s("ok"), collection(result)]),
        Err((class, msg)) => Array(vec![s(class.to_ascii_uppercase()), s(msg)]),
    };
    let case = Value::object(vec![("frontier", config)]);
    assert_eq!(
        Array(vec![answer, s(""), s("")]),
        oracle.ask(&case),
        "{data}"
    );
}

#[test]
fn regression_codex_exhausted_window_uses_its_own_reset() {
    let mut oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let path = oracle.home.join(".codex/sessions/current.jsonl");
    for primary_used in [20, 100] {
        let data = format!(
            r#"{{"type":"event_msg","timestamp":{NOW},"payload":{{"rate_limits":{{"primary":{{"used_percent":{primary_used},"resets_at":"2025-01-01T00:01:00Z"}},"secondary":{{"used_percent":100,"resets_in_seconds":3600}}}}}}}}"#
        );
        ledger(&path, &[], data.as_bytes(), 0);
        for (elapsed, expected) in [(0., "rate_limited"), (90., "rate_limited"), (3600., "up")] {
            let (rows, _, _) = lanes::collect_frontier_lanes(NOW + elapsed, &config).unwrap();
            assert_eq!(rows[0].get("state"), Some(&s(expected)));
            if expected == "rate_limited" {
                let rate = rows[0].get("rate_limit").unwrap();
                assert_eq!(rate.get("resets_at"), Some(&s("2025-01-01T01:00:00Z")));
            }
        }
        check_frontier_files(&mut oracle, &data);
    }
}

#[test]
fn codex_exhausted_window_with_unknown_reset() {
    let (rows, _, _) = collect_codex_windows(
        r#"{"used_percent":100}"#,
        r#"{"used_percent":20,"resets_in_seconds":3600}"#,
        0.,
    );
    let rate = rows[0].get("rate_limit").unwrap();
    assert_eq!(rows[0].get("state"), Some(&s("rate_limited")));
    assert_eq!(rate.get("limited"), Some(&Bool(true)));
    assert_eq!(rate.get("resets_at"), Some(&Null));
    assert_eq!(rate.get("retry_after_s"), Some(&Null));
}

#[test]
fn codex_overflowing_other_reset_preserves_lane() {
    let (rows, routes, errors) = collect_codex_windows(
        r#"{"used_percent":100,"resets_at":"2025-01-01T01:00:00Z"}"#,
        r#"{"used_percent":20,"resets_in_seconds":1000000000000}"#,
        0.,
    );
    assert_eq!(rows[0].get("state"), Some(&s("rate_limited")));
    assert_eq!(
        rows[0].get("rate_limit").unwrap().get("resets_at"),
        Some(&s("2025-01-01T01:00:00Z"))
    );
    assert_eq!(
        rows[0].get("usage").unwrap().get("secondary_used_percent"),
        Some(&num(20))
    );
    assert!(
        routes
            .iter()
            .any(|row| row.get("lane") == Some(&s("codex-cli")))
    );
    assert!(errors.is_empty());
}

#[test]
fn codex_mixed_resets_report_time_remaining() {
    let (rows, _, _) = collect_codex_windows(
        r#"{"used_percent":100,"resets_in_seconds":3600}"#,
        r#"{"used_percent":20,"resets_at":"2025-01-01T01:00:00Z"}"#,
        1800.,
    );
    assert_eq!(rows[0].get("state"), Some(&s("rate_limited")));
    assert_eq!(
        rows[0].get("rate_limit").unwrap().get("retry_after_s"),
        Some(&num(1800))
    );
}

#[test]
fn codex_large_mixed_reset_counts_only_whole_seconds() {
    // The oracle clock is fixed at midnight, 1800.000001 seconds after this sample.
    let data = concat!(
        r#"{"type":"session_meta","timestamp":"2024-12-31T23:29:59.999999Z","rate_limits":{"#,
        r#""primary":{"used_percent":100,"resets_in_seconds":34560001800},"#,
        r#""secondary":{"used_percent":20,"resets_at":"2025-01-01T00:30:00Z"}}}"#,
    );
    check_frontier(
        &mut Oracle::new(SCRIPT),
        ".codex/sessions/current.jsonl",
        data,
    );
}

fn collect_codex_windows(
    primary: &str,
    secondary: &str,
    elapsed: f64,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let data = format!(
        r#"{{"type":"session_meta","timestamp":{NOW},"rate_limits":{{"primary":{primary},"secondary":{secondary}}}}}"#
    );
    ledger(
        &oracle.home.join(".codex/sessions/current.jsonl"),
        &[],
        data.as_bytes(),
        0,
    );
    lanes::collect_frontier_lanes(NOW + elapsed, &config).unwrap()
}

#[test]
fn regression_damaged_ledger_record_makes_call_count_unknown() {
    let mut oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let path = ledger_path(&config, "gemini-neon");
    let old = "{\"at\":\"2024-12-30T23:00:00Z\",\"outcome\":\"ok\"}\n";
    let recent = r#"{"at":"2024-12-31T23:00:00Z","outcome":"ok"}"#;
    let damaged = &recent[..recent.len() - 1];
    let utc_overflow = format!("{recent}\n{}", r#"{"at":"0001-01-01T00:00:00+05:00"}"#);
    let clipped = format!(
        r#"{{"at":"2024-12-30T22:00:00Z","pad":"{}"}}"#,
        "x".repeat(TAIL)
    ) + "\n";
    let boundary = format!(
        "prefix\n{}\n",
        "x".repeat(TAIL - old.len() - recent.len() - 1)
    );
    for (prefix, last, calls) in [
        ("", recent, num(1)),
        ("", damaged, Null),
        ("", &utc_overflow, Null),
        (&clipped, recent, num(1)),
        (&clipped, damaged, Null),
        (&boundary, recent, Null),
    ] {
        let data = format!("{prefix}{old}{last}");
        ledger(&path, &[], data.as_bytes(), 0);
        let (rows, _, errors) = lanes::collect_frontier_lanes(NOW, &config).unwrap();
        let lane = rows
            .iter()
            .find(|row| row.get("id") == Some(&s("gemini-neon")))
            .unwrap();
        assert_eq!(lane.get("state"), Some(&s("up")));
        assert_eq!(lane.get("usage").unwrap().get("calls_24h"), Some(&calls));
        assert_eq!(errors.len(), usize::from(calls == Null));
        check_frontier_files(&mut oracle, "damaged ledger and bounded tail");
    }
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn codex_discovery_and_activity() {
    let mut oracle = Oracle::new(SCRIPT);
    fs::create_dir_all(oracle.home.join(".codex/logs/empty")).unwrap();
    check_frontier_files(&mut oracle, "only a log directory");
    let session = oracle.home.join(".codex/sessions/a.jsonl");
    let rows = [
        Value::object(vec![
            ("timestamp", Float(CUTOFF - 1.)),
            ("type", s("session_meta")),
        ]),
        Value::object(vec![("time", Float(CUTOFF))]),
    ];
    ledger(&session, &rows, b"", 0);
    check_frontier_files(&mut oracle, "old start, event at cutoff");
    fs::write(
        &session,
        b"{\"timestamp\":\"2020-01-01T00:00:00Z\"}\n{\"type\":",
    )
    .unwrap();
    let (lane, _) =
        lanes::codex_from_files(std::slice::from_ref(&session), false, MICROS, &mut vec![])
            .unwrap();
    assert_eq!(lane.get("state"), Some(&s("unknown")));
    check_frontier_files(&mut oracle, "old start, damaged tail");
    for event in [
        r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
        r#"{"type":"session_meta","timestamp":"bad"}"#,
    ] {
        let undated = json::loads_with_message(event).unwrap();
        ledger(&session, &[rows[0].clone(), undated], b"", 0);
        check_frontier_files(&mut oracle, event);
    }
    for delay in [0, 86_401] {
        ledger(&session, &[], b"{}\n", delay);
        check_frontier_files(&mut oracle, &format!("undated record, delay {delay}"));
    }
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn codex_file_cap() {
    let mut oracle = Oracle::new(SCRIPT);
    let sessions = oracle.home.join(".codex/sessions");
    for i in 0..500 {
        ledger(&sessions.join(format!("{i}.jsonl")), &[], b"", 0);
    }
    check_frontier_files(&mut oracle, "exactly 500 empty files");
    for delay in [86_401, 86_400] {
        ledger(&sessions.join("500.jsonl"), &[], b"", delay);
        check_frontier_files(&mut oracle, &format!("first omitted file, delay {delay}"));
    }
}

#[test]
// suite_lanes_frontier.py: def _files(path, pattern="*")
fn codex_equal_mtime_at_cap() {
    let mut oracle = Oracle::new(SCRIPT);
    let sessions = oracle.home.join(".codex/sessions");
    for i in 0..499 {
        ledger(&sessions.join(format!("{i}.jsonl")), &[], b"", 0);
    }
    // The surviving route identifies the winner without assuming a scandir order.
    for (subdir, time) in [("sub", NOW), ("", NOW - 2.)] {
        for (name, at) in [("A", time), ("B", time - 1.)] {
            let path = sessions.join(name).join(subdir).join("run.jsonl");
            let row = Value::object(vec![("timestamp", Float(at)), ("type", s("session_meta"))]);
            ledger(&path, &[row], b"", 86_401);
        }
        check_frontier_files(&mut oracle, &format!("tied siblings in '{subdir}'"));
    }
}

#[test]
// suite_lanes_frontier.py: def _files(path, pattern="*")
fn metadata_failure_after_listing() {
    let mut oracle = Oracle::new(SCRIPT);
    let empty = oracle.home.join("empty.jsonl");
    ledger(&empty, &[], b"", 0);
    // Use a unique relative name so both collectors report the same path after home redaction.
    let gone = Path::new(oracle.home.file_name().unwrap()).join("gone.jsonl");
    for count in [0, 500] {
        let mut paths = vec![empty.clone(); count];
        paths.push(gone.clone());
        let mut errors = Vec::new();
        let (cli, routes) = lanes::codex_from_files(&paths, false, MICROS, &mut errors).unwrap();
        let claude = lanes::claude_from_files(&paths, MICROS, &mut errors, |path| {
            path.metadata().map(|_| NOW)
        });
        let output = Array(vec![Array(vec![cli, Array(routes)]), claude, Array(errors)]);
        let actual = Array(vec![Array(vec![s("ok"), output]), s(""), s("")]);
        let listed = Array(paths.iter().map(|path| filename(path)).collect());
        let case = Value::object(vec![("listed_files", listed)]);
        assert_eq!(actual, oracle.ask(&case), "{count} readable files");
    }
}

// suite_lanes_frontier.py: def _tail_covers(path, times, cutoff)
fn check_shared_tail(oracle: &mut Oracle, rows: &[Value], prefix: &[u8], delay: u64) {
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    ledger(
        &oracle.home.join(".codex/sessions/a.jsonl"),
        rows,
        prefix,
        delay,
    );
    for id in ["codex-free-pool", "gemini-neon", "mythos", "astra"] {
        ledger(&ledger_path(&config, id), rows, prefix, delay);
    }
    check_frontier_files(
        oracle,
        &format!("{rows:?}, prefix {}, delay {delay}", prefix.len()),
    );
}

// suite_lanes_frontier.py: def _tail_covers(path, times, cutoff)
fn cut_prefix() -> Vec<u8> {
    let mut prefix = vec![b'x'; TAIL];
    prefix.push(b'\n');
    prefix
}

#[test]
// suite_lanes_frontier.py: def _tail_covers(path, times, cutoff)
fn day_counts_follow_tail_coverage() {
    let mut oracle = Oracle::new(SCRIPT);
    let old = CUTOFF - 1.;
    let cases: &[(&[f64], bool, u64)] = &[
        (&[old, CUTOFF, NOW], false, 0),
        (&[old, CUTOFF, NOW], true, 0),
        (&[CUTOFF, NOW], true, 0),
        (&[old, NOW, old], true, 0),
        (&[NOW], true, 86_401),
        (&[old, NOW, old], false, 0),
        (&[old, old - 1., NOW, CUTOFF], true, 0),
    ];
    let prefix = cut_prefix();
    for &(times, cut, delay) in cases {
        let rows: Vec<_> = times
            .iter()
            .map(|&t| {
                Value::object(vec![
                    ("at", Float(t)),
                    ("timestamp", Float(t)),
                    ("type", s("event_msg")),
                    ("payload", Value::object(vec![("type", s("task_started"))])),
                    ("outcome", s(if t == NOW { "ok" } else { "" })),
                ])
            })
            .collect();
        check_shared_tail(&mut oracle, &rows, if cut { &prefix } else { &[] }, delay);
        if times == [CUTOFF, NOW] {
            // Exactly TAIL bytes still cover the whole file, including the CRLF per row.
            let bytes: usize = rows
                .iter()
                .map(|r| json::dumps(r, json::DUMPS_COMPACT).len() + 2)
                .sum();
            check_shared_tail(&mut oracle, &rows, &prefix[bytes + 1..], delay);
        }
    }
}

#[test]
// suite_lanes_frontier.py: def _calls_24h(path, rows, now, *, require_status=False)
fn ledger_calls_use_at_and_pool_status() {
    let mut oracle = Oracle::new(SCRIPT);
    let epoch = Value::object(vec![
        ("at", num(0)),
        ("timestamp", Float(NOW)),
        ("status", num(200)),
    ]);
    check_shared_tail(&mut oracle, &[epoch], b"", 0);
    let rows = [
        Value::object(vec![("at", Float(CUTOFF)), ("status", num(200))]),
        Value::object(vec![("at", Float(NOW)), ("status", num(0))]),
        Value::object(vec![("at", Float(NOW)), ("outcome", s("ok"))]),
    ];
    check_shared_tail(&mut oracle, &rows, b"", 0);
}

#[test]
// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn incomplete_counts_preserve_rate_limits() {
    let mut oracle = Oracle::new(SCRIPT);
    let rate = Value::object(vec![
        ("used_percent", num(100)),
        ("resets_in_seconds", num(60)),
    ]);
    let row = Value::object(vec![
        ("at", Float(NOW)),
        ("timestamp", Float(NOW)),
        ("outcome", s("429")),
        ("retry_after_s", num(60)),
        ("rate_limits", rate),
    ]);
    check_shared_tail(&mut oracle, &[row], &cut_prefix(), 0);
    let conflict = Value::object(vec![
        ("at", Float(NOW)),
        ("status", s("error")),
        ("http_status", num(429)),
        ("outcome", s("ok")),
    ]);
    check_shared_tail(&mut oracle, &[conflict], b"", 0);
    for key in ["status", "http_status", "status_code"] {
        let row = Value::object(vec![
            ("at", Float(NOW)),
            (key, num(429)),
            ("retry_after_s", num(60)),
        ]);
        check_shared_tail(&mut oracle, &[row], b"", 0);
    }
}

#[test]
// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn ledger_disappears_before_read() {
    let mut oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let paths =
        ["codex-free-pool", "gemini-neon", "mythos", "astra"].map(|id| ledger_path(&config, id));
    for path in &paths {
        ledger(path, &[], b"", 0);
    }
    check_frontier_files(&mut oracle, "empty ledgers still exist");
    let result = lanes::collect_frontier_lanes_with(NOW, &config, |path, errors| {
        fs::remove_file(path).unwrap();
        lanes::ledger_rows(path, errors)
    })
    .unwrap();
    assert!(paths.iter().all(|path| !path.exists()));
    let actual = Array(vec![Array(vec![s("ok"), collection(result)]), s(""), s("")]);
    assert_eq!(
        actual,
        oracle.ask(&Value::object(vec![("frontier", config)]))
    );
}

#[test]
// suite_lanes_frontier.py: def _ledger_rows(path, errors=None)
fn ledger_utc_bounds() {
    let mut oracle = Oracle::new(SCRIPT);
    let file = ".local/state/agiw/lanes/gemini-neon.jsonl";
    for row in [
        r#"{"at":"0001-01-01T00:00:00+05:00"}"#,
        r#"{"at":"9999-12-31T23:59:59-05:00"}"#,
        r#"{"at":"0001-01-01T05:00:00+05:00"}"#,
        r#"{"at":"9999-12-31T18:59:59.999999-05:00"}"#,
        r#"{"at":"0001-01-01T00:00:01+00:00:01.000001"}"#,
        r#"{"at":0,"timestamp":"0001-01-01T00:00:00+01:00"}"#,
        r#"{"at":253402300800}"#,
        r#"{"at":-62135596801}"#,
        r#"{"at":"0000-01-01"}"#,
    ] {
        check_frontier(&mut oracle, file, row);
    }
}

#[test]
// suite_lanes_frontier.py: def _rate_fields(row, now)
fn ledger_reset_overflow() {
    let mut oracle = Oracle::new(SCRIPT);
    for seconds in [100, 1, 31_536_001] {
        let row = format!(
            r#"{{"at":"9999-12-31T23:59:58.999999Z","outcome":"429","retry_after_s":{seconds}}}"#
        );
        check_frontier(&mut oracle, ".local/state/agiw/lanes/astra.jsonl", &row);
    }
}

// suite_lanes_frontier.py: def _parsed(lines)
fn nested_arrays(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn codex_json_recursion() {
    let mut oracle = Oracle::new(SCRIPT);
    let path = oracle.home.join(".codex/sessions/a.jsonl");
    for depth in [12_000, 9_996, 9_997] {
        let data = format!(
            "{{\"timestamp\":{NOW},\"type\":\"session_meta\"}}\n{}",
            nested_arrays(depth)
        );
        ledger(&path, &[], data.as_bytes(), 0);
        check_frontier_files(&mut oracle, &format!("session followed by {depth} arrays"));
    }
    let raw = [
        b"[\"\xed\xa0\x80\",".as_slice(),
        nested_arrays(9_996).as_bytes(),
        b"]",
    ]
    .concat();
    ledger(&path, &[], &raw, 0);
    check_frontier_files(&mut oracle, "raw surrogate and 9997 nested arrays");
}

#[test]
// suite_lanes_frontier.py: def _ledger_rows(path, errors=None)
fn ledger_json_recursion() {
    let mut oracle = Oracle::new(SCRIPT);
    let path = oracle
        .home
        .join(".local/state/agiw/lanes/gemini-neon.jsonl");
    for depth in [12_000, 9_998, 9_999] {
        ledger(&path, &[], nested_arrays(depth).as_bytes(), 0);
        check_frontier_files(&mut oracle, &format!("ledger with {depth} arrays"));
    }
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn codex_file_timestamp_overflow() {
    let mut oracle = Oracle::new(SCRIPT);
    check_frontier(
        &mut oracle,
        ".codex/sessions/a.jsonl",
        r#"{"timestamp":"2024-12-31T23:00:00Z","type":"session_meta","rate_limits":{"used_percent":42}}
{"timestamp":"0001-01-01T00:00:00+05:00"}"#,
    );
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn codex_reset_overflow() {
    let mut oracle = Oracle::new(SCRIPT);
    for reset in [
        r#""resets_in_seconds":1e15"#,
        r#""resets_in_seconds":1e12"#,
        r#""resets_in_seconds":1000000000000000000000000000000"#,
        &format!(r#""resets_in_seconds":1{}"#, "0".repeat(400)),
        r#""resets_in_seconds":86400000000000"#,
        r#""resets_in_seconds":185542587187199"#,
        r#""resets_in_seconds":185542587187200"#,
        r#""resets_at":"9999-12-31T23:59:59-01:00""#,
        r#""resets_at":"2025-01-01","resets_in_seconds":1e15"#,
    ] {
        let row = format!(r#"{{"timestamp":"2024-12-31T23:00:00Z","rate_limits":{{{reset}}}}}"#);
        check_frontier(&mut oracle, ".codex/sessions/a.jsonl", &row);
    }
}

// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn check_tools(oracle: &mut Oracle) {
    let config = Value::object(vec![
        ("home", filename(&oracle.home)),
        ("path", s("/nonexistent")),
    ]);
    let tools = collection(lanes::collect_tool_lanes(checkout::root(), NOW, &config));
    let actual = Array(vec![Array(vec![s("ok"), tools]), s(""), s("")]);
    assert_eq!(actual, oracle.ask(&config));
}

#[test]
// suite_lanes_frontier.py: def _claude(config, now, errors)
fn claude_activity_window() {
    let mut oracle = Oracle::new(SCRIPT);
    check_tools(&mut oracle);
    for delay in [601, 600] {
        ledger(
            &oracle.home.join(".claude/projects/a.jsonl"),
            &[],
            b"",
            delay,
        );
        check_tools(&mut oracle);
    }
}

#[test]
// suite_lanes_frontier.py: def _claude(config, now, errors)
fn claude_mtime_conversion() {
    let mut oracle = Oracle::new(SCRIPT);
    let paths = [oracle.home.join("unreadable.jsonl")];
    for seconds in [
        NOW - 600. - 0.000_000_2,
        NOW - 600. - 0.000_000_8,
        -62_135_596_801.,
        253_402_300_800.,
    ] {
        let mut errors = Vec::new();
        let lane = lanes::claude_from_files(&paths, MICROS, &mut errors, |_| Ok(seconds));
        let output = Array(vec![lane, Array(errors)]);
        let actual = Array(vec![Array(vec![s("ok"), output]), s(""), s("")]);
        let case = Value::object(vec![("claude_mtime", Float(seconds))]);
        assert_eq!(actual, oracle.ask(&case), "{seconds}");
    }
}

#[test]
// suite_lanes_frontier.py: def _claude(config, now, errors)
fn claude_transcript_times() {
    let mut oracle = Oracle::new(SCRIPT);
    let path = oracle.home.join(".claude/projects/a.jsonl");
    let start = Value::object(vec![("timestamp", Float(NOW - 120.))]);
    let now = Value::object(vec![("timestamp", Float(NOW))]);
    let overflow = Value::object(vec![("timestamp", s("0001-01-01T00:00:00+05:00"))]);
    for rows in [
        vec![
            start.clone(),
            now.clone(),
            Value::object(vec![("created_at", Float(NOW - 60.))]),
            Value::object(vec![("time", Float(NOW))]),
        ],
        vec![Value::object(vec![]), now.clone()],
        vec![start.clone(), overflow.clone()],
        vec![start, overflow, now],
    ] {
        ledger(&path, &rows, b"", 0);
        check_tools(&mut oracle);
    }
}

#[test]
// suite_lanes_frontier.py: def _claude(config, now, errors)
fn claude_recent_limit() {
    let mut oracle = Oracle::new(SCRIPT);
    let projects = oracle.home.join(".claude/projects");
    for i in 0..9 {
        let row = Value::object(vec![("timestamp", Float(NOW - f64::from(i)))]);
        ledger(&projects.join(format!("{i}.jsonl")), &[row], b"", 0);
    }
    check_tools(&mut oracle);
}

#[test]
// suite_lanes_frontier.py: def _parsed(lines)
fn tool_json_recursion() {
    let mut oracle = Oracle::new(SCRIPT);
    let first = r#"{"timestamp":1735689600}"#;
    let deep = nested_arrays(12_000);
    for data in [
        format!("{first}\n{deep}"),
        format!("{}\n{first}", nested_kind("object", 12_000)),
        format!("{first}\r\n{deep}\r{{\"timestamp\":1735689601}}"),
    ] {
        for relative in [".claude/projects/a.jsonl", ".local/state/nisi/reports/a"] {
            ledger(&oracle.home.join(relative), &[], data.as_bytes(), 0);
        }
        check_tools(&mut oracle);
    }
}

#[test]
// suite_lanes_frontier.py: def collect_tool_lanes(now, config)
fn tool_timestamp_overflow() {
    let mut oracle = Oracle::new(SCRIPT);
    let bad = s("0001-01-01T00:00:00+05:00");
    for relative in [".claude/projects/a.jsonl", ".local/state/nisi/reports/a"] {
        let row = Value::object(vec![("timestamp", bad.clone())]);
        ledger(&oracle.home.join(relative), &[row], b"", 1);
    }
    let rows = [
        Value::object(vec![("at", Float(NOW))]),
        Value::object(vec![("at", bad)]),
    ];
    ledger(
        &oracle.home.join(".local/state/agiw/lanes/jev.jsonl"),
        &rows,
        b"",
        1,
    );
    check_tools(&mut oracle);
}

// suite_lanes_frontier.py: def _event_type(obj)
fn nested_kind(shape: &str, depth: usize) -> String {
    let mut raw = String::new();
    let mut ends = Vec::new();
    for i in 0..depth {
        if shape == "array" || (shape == "mixed" && i % 2 == 0) {
            raw.push('[');
            ends.push(']');
        } else {
            raw.push_str(r#"{"Key":"#);
            ends.push('}');
        }
    }
    raw.push_str(r#""TRIAGE'\n\ud800""#);
    for (i, end) in ends.into_iter().enumerate().rev() {
        if i == 0 {
            raw.push_str(if end == ']' {
                ",null,true,false,-0.0,42,{},[]"
            } else {
                r#","a'b":[1.25,NaN,Infinity,-Infinity]"#
            });
        }
        raw.push(end);
    }
    raw
}

#[test]
// suite_lanes_frontier.py: def _event_type(obj)
fn event_type_deep_repr() {
    use agiw_orchestrator_mcp::mem_guard_common::py_str;

    let mut oracle = Oracle::new(SCRIPT);
    for shape in ["array", "object", "mixed"] {
        for depth in [9989, 9990, json::DEPTH_LIMIT] {
            let raw = nested_kind(shape, depth);
            let json::Parsed::Value(value) = json::loads(&raw, json::LOADS) else {
                panic!("{shape} {depth}");
            };
            let text = py_str(Some(&value));
            let kind = lanes::event_type(&Value::object(vec![("type", value)]));
            let actual = Array(vec![s(text), s(kind)]);
            assert_eq!(
                Array(vec![Array(vec![s("ok"), actual]), s(""), s("")]),
                oracle.ask(&Value::object(vec![("deep_value", s(raw))])),
                "{shape} {depth}"
            );
        }
    }
}

#[test]
// suite_lanes_frontier.py: def _jev(config, now, errors)
fn jev_deep_kind_on_suite_lane() {
    use agiw_orchestrator_mcp::suite_monitor;
    use std::sync::Arc;

    if std::env::var_os("RUST_MIN_STACK").is_some() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env_remove("RUST_MIN_STACK")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    }
    let mut oracle = Oracle::new(SCRIPT);
    let mut rows = String::new();
    for (shape, depth) in [
        ("array", 9990),
        ("mixed", 9989),
        ("object", json::DEPTH_LIMIT - 1),
    ] {
        let kind = nested_kind(shape, depth);
        rows.push_str(&format!("{{\"at\":1735689600,\"kind\":{kind}}}\n"));
    }
    ledger(
        &oracle.home.join(".local/state/agiw/lanes/jev.jsonl"),
        &[],
        rows.as_bytes(),
        1,
    );
    let config = Value::object(vec![
        ("home", filename(&oracle.home)),
        ("path", s("/nonexistent")),
    ]);
    let suite = suite_monitor::collect_suite_with(
        NOW,
        &config,
        &oracle.home,
        |_, _| Ok(vec![]),
        [
            Arc::new(|now, cfg| Ok(lanes::collect_tool_lanes(checkout::root(), now, cfg))),
            Arc::new(|_, _| Ok(Default::default())),
        ],
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(
        Array(vec![Array(vec![s("ok"), suite]), s(""), s("")]),
        oracle.ask(&Value::object(vec![("deep_suite", config)]))
    );
}

#[test]
// suite_lanes_frontier.py: def _jev(config, now, errors)
fn jev_zero_routing() {
    let mut oracle = Oracle::new(SCRIPT);
    let data = br#"{"at":0,"kind":"triage","lane":"nisi"}
{"at":0.0,"kind":"triage","route":"jev","timestamp":"2024-12-31T23:00:00Z"}
{"at":"2024-12-31T23:00:00Z","kind":"Pre-TRIAGE","lane":"x","flagged":0,"ok":2}
{"at":0,"kind":"post"}
{"at":0,"kind":"triage","lane":"y","created_at":0}"#;
    ledger(
        &oracle.home.join(".local/state/agiw/lanes/jev.jsonl"),
        &[],
        data,
        1,
    );
    check_tools(&mut oracle);
}

#[test]
// suite_lanes_frontier.py: def _nisi(config, now, errors)
fn surrogate_search_and_report_paths() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(64);
    let base = oracle.home.join("fixture");
    let (mut config, _) = prepare(&base, 1, &mut rng, &Null);
    config.set("codex_show_project_names", Bool(true));
    let repo = base.join("ré");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("pyproject.toml"),
        "[project]\nversion = \"2.3.4\"\n",
    )
    .unwrap();
    let mut encoded = json::PyStr::from(base.to_str().unwrap()) + "/r";
    encoded.extend([0xdcc3, 0xdca9]);
    for i in 0..count + 2 {
        let code = match i {
            0 => 0xdc80,
            1 => 0xd800,
            _ => 0xd800 + rng.below(2048) as u32,
        };
        let mut part = json::PyStr::from("missing");
        part.push_codepoint(code);
        let root = json::PyStr::from(base.to_str().unwrap());
        config.set(
            "home",
            s(if i % 2 == 0 {
                root.clone() + "/" + &part
            } else {
                root.clone()
            }),
        );
        config.set("path", s(root.clone() + "/" + &part + ":" + &root + "/bin"));
        config.set("nisi_reports", s(part.clone() + "/./reports"));
        config.set("codex_dir", s(part.clone()));
        config.set("claude_projects", s(part.clone()));
        let mut ledgers = Value::object(vec![("gemini-neon", s("custom/gemini.jsonl"))]);
        ledgers.set("mythos", s(part.clone()));
        config.set("ledgers", ledgers);
        let mut errors = Vec::new();
        let direct = |reply: Result<Value, (&str, String)>| match reply {
            Ok(value) => Array(vec![s("ok"), value]),
            Err((code, message)) => Array(vec![s(code), s(message)]),
        };
        let output = Array(vec![
            s(lanes::path(&config, "nisi_reports", "fallback")),
            lanes::nisi(&config, MICROS, &mut errors),
            direct(
                lanes::codex(&config, MICROS, &mut errors)
                    .map(|(lane, routes)| Array(vec![lane, Array(routes)])),
            ),
            direct(lanes::claude(&config, MICROS, &mut errors)),
            Array(errors),
            collection(lanes::collect_frontier_lanes(NOW, &config).unwrap()),
            collection(lanes::collect_tool_lanes(checkout::root(), NOW, &config)),
        ]);
        let result = Array(vec![Array(vec![s("ok"), output]), s(""), s("")]);
        let case = Value::object(vec![("surrogate_paths", config.clone())]);
        assert_eq!(result, oracle.ask(&case), "case {i}");
        let mut project = config.clone();
        project.set("repo_dir", s(&encoded));
        let tools = collection(lanes::collect_tool_lanes(checkout::root(), NOW, &project));
        let actual = Array(vec![Array(vec![s("ok"), tools]), s(""), s("")]);
        assert_eq!(actual, oracle.ask(&project), "project {i}");
    }
}

#[test]
// suite_lanes_frontier.py: def _codex(config, now, errors)
fn surrogate_project_names() {
    let mut oracle = Oracle::new(SCRIPT);
    let (mut rng, count) = corpus(64);
    let config = Value::object(vec![
        ("home", filename(&oracle.home)),
        ("codex_show_project_names", Bool(true)),
    ]);
    let case = Value::object(vec![("project_names", config.clone())]);
    let session = oracle.home.join(".codex/sessions/demo.jsonl");
    for i in 0..count + 2 {
        let code = match i {
            0 => 0xdc80,
            1 => 0xd800,
            _ => 0xd800 + rng.below(2048) as u32,
        };
        let mut project = json::PyStr::from("project");
        project.push_codepoint(code);
        let cwd = json::PyStr::from("path//./") + &project + "/.";
        let row = Value::object(vec![
            ("type", s("session_meta")),
            ("timestamp", s("2024-12-31T23:50:00Z")),
            ("payload", Value::object(vec![("cwd", s(cwd))])),
        ]);
        ledger(&session, &[row], b"", 15);
        let mut errors = Vec::new();
        let (lane, routes) = lanes::codex(&config, MICROS, &mut errors).unwrap();
        assert_eq!(routes[0].get("task"), Some(&s(project)));
        let output = Array(vec![Array(vec![lane, Array(routes)]), Array(errors)]);
        let actual = Array(vec![Array(vec![s("ok"), output]), s(""), s("")]);
        assert_eq!(actual, oracle.ask(&case), "case {i}");
    }
}

#[test]
// suite_lanes_frontier.py: def collect_frontier_lanes(now, config)
fn mixed_ledger_times_are_newest_first() {
    let mut oracle = Oracle::new(SCRIPT);
    let data = r#"{"at":"2026-12-22T01:00:00Z","task":"iso"}
{"at":null,"task":"null"}
{"task":"missing"}
{"at":"junk","task":"junk"}
{"at":"2026-12-22T02:00:00+02:00","task":"older"}
{"at":1797901200,"task":"tie"}
{"at":1797901201,"task":"newest"}
{"at":"0001-01-01T00:00:00Z","task":"first"}"#;
    check_frontier(
        &mut oracle,
        ".local/state/agiw/lanes/gemini-neon.jsonl",
        data,
    );
    let rows: Vec<_> = data
        .lines()
        .map(|line| json::loads_with_message(line).unwrap())
        .collect();
    let recent = lanes::ledger_recent(&rows);
    let Array(entries) = &recent else {
        panic!("recent rows")
    };
    let tasks: Vec<_> = entries
        .iter()
        .map(|row| row.get("task").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(
        tasks,
        ["newest", "iso", "tie", "older", "first", "null", "missing", "junk"]
    );
    let case = Value::object(vec![("ledger_recent", Array(rows))]);
    let actual = Array(vec![Array(vec![s("ok"), recent]), s(""), s("")]);
    assert_eq!(actual, oracle.ask(&case));
}

#[test]
fn truncated_session_regression() {
    let mut oracle = Oracle::new(SCRIPT);
    let file = oracle.home.join(".codex/sessions/current.jsonl");
    let row = Value::object(vec![
        ("timestamp", Float(NOW)),
        ("type", s("task_started")),
        ("pad", s("x".repeat(TAIL))),
    ]);
    ledger(&file, &[row], b"", 0);
    let (lane, _) = lanes::codex_from_files(&[file], false, MICROS, &mut vec![]).unwrap();
    assert_eq!(lane.get("state"), Some(&s("unknown")));
    assert_eq!(
        lane.get("usage").unwrap().get("runs_started_24h"),
        Some(&Null)
    );
    check_frontier_files(&mut oracle, "truncated session");
}

#[test]
fn missing_sessions_regression() {
    let oracle = Oracle::new(SCRIPT);
    let config = Value::object(vec![("home", filename(&oracle.home))]);
    let (codex, _) = lanes::codex(&config, MICROS, &mut vec![]).unwrap();
    let claude = lanes::claude(&config, MICROS, &mut vec![]).unwrap();
    assert_eq!(
        (
            codex.get("usage").unwrap().get("runs_started_24h"),
            claude.get("usage").unwrap().get("active_sessions")
        ),
        (Some(&Null), Some(&Null))
    );
}
