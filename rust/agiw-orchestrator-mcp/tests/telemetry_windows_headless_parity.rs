pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::telemetry_windows_headless::windows_headless;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use suite_oracle::{corpus, Oracle, XorShift64Star};

const EDGES: [f64; 12] = [
    -1.0, 0.0, 0.5, 1.0, 1.5, 2.5, 3.49, 60.0, 60.5, 1000.5, 43260.0, 43260.5,
];

enum Prep {
    Missing,
    Dir,
    Link,
    Links,
    Blocked,
    File(Vec<u8>, u32),
}

// telemetry.py: def _windows_headless(now: float)
fn json_str(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

// telemetry.py: def _windows_headless(now: float)
fn on_body(granted: &str, expires: &str, by: &str) -> String {
    format!(
        "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":{granted},\"expiresAtUnix\":{expires},\"grantedBy\":{by}}}"
    )
}

// telemetry.py: def _windows_headless(now: float)
fn file(text: &str, mode: u32) -> Prep {
    Prep::File(text.as_bytes().to_vec(), mode)
}

// telemetry.py: def _windows_headless(now: float)
fn push(cases: &mut Vec<(String, f64, Prep)>, name: &str, now: f64, prep: Prep) {
    cases.push((name.to_string(), now, prep));
}

// telemetry.py: def _windows_headless(now: float)
fn fixed_cases(now: f64) -> Vec<(String, f64, Prep)> {
    let mut cases = Vec::new();
    let g = format!("{}", now - 30.0);
    let e = format!("{}", now + 90.0);
    let ok = on_body(&g, &e, "\"Codex\"");
    push(&mut cases, "missing.json", now, Prep::Missing);
    push(&mut cases, "directory", now, Prep::Dir);
    push(&mut cases, "symlink.json", now, Prep::Link);
    push(&mut cases, "hardlink.json", now, Prep::Links);
    push(&mut cases, "notdir/child.json", now, Prep::Blocked);
    push(&mut cases, "mode600.json", now, file(&ok, 0o600));
    push(&mut cases, "mode640.json", now, file(&ok, 0o640));
    push(&mut cases, "mode604.json", now, file(&ok, 0o604));
    push(&mut cases, "mode400.json", now, file(&ok, 0o400));
    push(&mut cases, "mode000.json", now, file(&ok, 0o000));
    push(
        &mut cases,
        "kind-wrong.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"other\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":{g},\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    for (name, schema) in [
        ("schema-2.json", "2"),
        ("schema-true.json", "true"),
        ("schema-float.json", "1.0"),
        ("schema-str.json", "\"1\""),
    ] {
        push(
            &mut cases,
            name,
            now,
            file(
                &format!(
                    "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":{schema},\"state\":\"on\",\"grantedAtUnix\":{g},\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
                ),
                0o600,
            ),
        );
    }
    push(
        &mut cases,
        "schema-missing.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"state\":\"on\",\"grantedAtUnix\":{g},\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    push(
        &mut cases,
        "state-off.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"off\",\"grantedAtUnix\":{g},\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    push(
        &mut cases,
        "state-missing.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"grantedAtUnix\":{g},\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    push(
        &mut cases,
        "granted-missing.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"expiresAtUnix\":{e},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    push(
        &mut cases,
        "expires-missing.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":{g},\"grantedBy\":\"Codex\"}}"
            ),
            0o600,
        ),
    );
    for (name, granted, expires) in [
        ("granted-string.json", "\"12\"", e.as_str()),
        ("expires-string.json", g.as_str(), "\"12\""),
        ("granted-bool.json", "true", e.as_str()),
        ("expires-bool.json", g.as_str(), "false"),
        ("granted-huge.json", "1e13", e.as_str()),
        ("expires-huge.json", g.as_str(), "1e13"),
        ("granted-negative.json", "-5", e.as_str()),
        ("expires-negative.json", g.as_str(), "-5"),
    ] {
        push(
            &mut cases,
            name,
            now,
            file(&on_body(granted, expires, "\"Codex\""), 0o600),
        );
    }
    let g60 = format!("{}", now + 60.0);
    let g605 = format!("{}", now + 60.5);
    let ahead = format!("{}", now + 120.0);
    push(
        &mut cases,
        "granted-now-plus-60.json",
        now,
        file(&on_body(&g60, &ahead, "\"Codex\""), 0o600),
    );
    push(
        &mut cases,
        "granted-now-plus-60-5.json",
        now,
        file(&on_body(&g605, &ahead, "\"Codex\""), 0o600),
    );
    let past = format!("{}", now - 5.0);
    let exact = format!("{}", now);
    push(
        &mut cases,
        "expires-now.json",
        now,
        file(&on_body(&past, &exact, "\"Codex\""), 0o600),
    );
    let span_ok = format!("{}", now + 43260.0);
    let span_bad = format!("{}", now + 43260.5);
    push(
        &mut cases,
        "span-43260.json",
        now,
        file(&on_body(&exact, &span_ok, "\"a\""), 0o600),
    );
    push(
        &mut cases,
        "span-43260-5.json",
        now,
        file(&on_body(&exact, &span_bad, "\"Codex\""), 0o600),
    );
    for delta in [0.5_f64, 1.5, 2.5, 3.49, 1000.5] {
        let expires = format!("{}", now + delta);
        push(
            &mut cases,
            &format!("round-{delta}.json"),
            now,
            file(&on_body(&past, &expires, "\"Codex\""), 0o600),
        );
    }
    let forty = "a".repeat(40);
    let forty_one = "a".repeat(41);
    for (name, by) in [
        ("by-codex.json", json_str("Codex")),
        ("by-a.json", json_str("a")),
        ("by-40.json", json_str(&forty)),
        ("by-41.json", json_str(&forty_one)),
        ("by-dash.json", json_str("-x")),
        ("by-empty.json", json_str("")),
        ("by-space.json", json_str("a b")),
        ("by-newline.json", json_str("a\n")),
        ("by-i-dot.json", json_str("a\u{0130}")),
        ("by-dotless.json", json_str("a\u{0131}")),
        ("by-long-s.json", json_str("a\u{017F}")),
        ("by-kelvin.json", json_str("a\u{212A}")),
    ] {
        push(&mut cases, name, now, file(&on_body(&g, &e, &by), 0o600));
    }
    push(
        &mut cases,
        "by-bool.json",
        now,
        file(&on_body(&g, &e, "true"), 0o600),
    );
    push(
        &mut cases,
        "by-missing.json",
        now,
        file(
            &format!(
                "{{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":{g},\"expiresAtUnix\":{e}}}"
            ),
            0o600,
        ),
    );
    push(
        &mut cases,
        "invalid-json.json",
        now,
        Prep::File(b"{".to_vec(), 0o600),
    );
    push(
        &mut cases,
        "json-array.json",
        now,
        Prep::File(b"[]".to_vec(), 0o600),
    );
    push(
        &mut cases,
        "duplicate-keys.json",
        now,
        Prep::File(
            b"{\"kind\":\"codemode.online-mode.v1\",\"kind\":\"x\"}".to_vec(),
            0o600,
        ),
    );
    push(
        &mut cases,
        "too-large.json",
        now,
        Prep::File(vec![b'x'; 4097], 0o600),
    );
    push(
        &mut cases,
        "invalid-utf8.json",
        now,
        Prep::File(vec![0xff, 0xfe, b'{'], 0o600),
    );
    cases
}

// telemetry.py: def _windows_headless(now: float)
fn place(home: &Path, name: &str, prep: &Prep) {
    let path = home.join(name);
    match prep {
        Prep::Missing => {}
        Prep::Dir => fs::create_dir(&path).unwrap(),
        Prep::Link => {
            let target = home.join(format!("{name}.target"));
            fs::write(
                &target,
                b"{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":1,\"expiresAtUnix\":2,\"grantedBy\":\"Codex\"}",
            )
            .unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            symlink(&target, &path).unwrap();
        }
        Prep::Links => {
            let other = home.join(format!("{name}.twin"));
            fs::write(
                &other,
                b"{\"kind\":\"codemode.online-mode.v1\",\"schemaVersion\":1,\"state\":\"on\",\"grantedAtUnix\":1,\"expiresAtUnix\":2,\"grantedBy\":\"Codex\"}",
            )
            .unwrap();
            fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
            fs::hard_link(&other, &path).unwrap();
        }
        Prep::Blocked => {
            fs::write(path.parent().unwrap(), b"x").unwrap();
        }
        Prep::File(bytes, mode) => {
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
        }
    }
}

// telemetry.py: def _windows_headless(now: float)
fn ask(oracle: &mut Oracle, uid: u32, name: &str, now: f64, uid_offset: u32) -> Value {
    let case = Value::object(vec![
        ("name", Value::string(name)),
        ("now", Value::Float(now)),
        ("uid_offset", Value::integer(i128::from(uid_offset))),
    ]);
    let expected = oracle.ask(&case);
    let actual = windows_headless(&oracle.home.join(name), uid + uid_offset, now);
    assert_eq!(
        json::dumps(&actual, json::DUMPS_COMPACT),
        json::dumps(&expected, json::DUMPS_COMPACT),
        "{name} {now} offset {uid_offset}"
    );
    expected
}

// telemetry.py: def _windows_headless(now: float)
fn observe(answer: &Value, reasons: &mut BTreeSet<String>, granted: &mut bool) {
    if let Some(reason) = answer.get("reason").and_then(Value::as_str) {
        reasons.insert(reason.to_string());
    }
    if answer.get("state").and_then(Value::as_str) == Some("on")
        && matches!(answer.get("grantedBy"), Some(Value::String(_)))
    {
        *granted = true;
    }
}

// telemetry.py: def _windows_headless(now: float)
fn random_client(rng: &mut XorShift64Star) -> String {
    let lead = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let rest = b"abcdefghijklmnopqrstuvwxyz0123456789._-";
    let mut chars = vec![lead[rng.below(lead.len())] as char];
    for _ in 0..rng.below(39) {
        chars.push(rest[rng.below(rest.len())] as char);
    }
    if chars.len() < 40 && rng.below(4) == 0 {
        let specials = ['\u{0130}', '\u{0131}', '\u{017F}', '\u{212A}'];
        chars.insert(rng.below(chars.len()) + 1, *rng.choice(&specials));
    }
    chars.into_iter().collect()
}

// telemetry.py: def _windows_headless(now: float)
fn fuzz_case(rng: &mut XorShift64Star, home: &Path, index: usize) -> (String, f64) {
    let now = 50_000.0 + rng.below(500_000) as f64 + *rng.choice(&[0.0, 0.5, 1.5]);
    let granted = match rng.below(5) {
        0 => now + 60.0,
        1 => now + 60.5,
        2 => now,
        3 => (now - *rng.choice(&[0.5, 1.0, 10.0])).max(0.0),
        _ => (now + *rng.choice(&EDGES)).clamp(0.0, 1e12),
    };
    let expires = match rng.below(7) {
        0 => now,
        1 => now + 0.5,
        2 => granted + 43260.0,
        3 => granted + 43260.5,
        4 => now + *rng.choice(&[0.5, 1.5, 2.5, 3.49, 1000.5]),
        5 => granted + 1.0,
        _ => (granted + *rng.choice(&EDGES)).clamp(0.0, 1e12),
    };
    let name = format!("fuzz-{index}.json");
    let body = on_body(
        &format!("{granted}"),
        &format!("{expires}"),
        &json_str(&random_client(rng)),
    );
    place(home, &name, &file(&body, 0o600));
    (name, now)
}

#[test]
// telemetry.py: def _windows_headless(now: float)
fn windows_headless_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_headless.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    let now = 1_700_000_000.0;
    let mut reasons = BTreeSet::new();
    let mut granted = false;
    for (name, at, prep) in fixed_cases(now) {
        place(&oracle.home, &name, &prep);
        let answer = ask(&mut oracle, uid, &name, at, 0);
        observe(&answer, &mut reasons, &mut granted);
    }
    let g = format!("{}", now - 30.0);
    let e = format!("{}", now + 90.0);
    place(
        &oracle.home,
        "owner-check.json",
        &file(&on_body(&g, &e, "\"Codex\""), 0o600),
    );
    let owned = ask(&mut oracle, uid, "owner-check.json", now, 0);
    assert_eq!(owned.get("state").and_then(Value::as_str), Some("on"));
    observe(&owned, &mut reasons, &mut granted);
    let foreign = ask(&mut oracle, uid, "owner-check.json", now, 1);
    assert_eq!(
        foreign.get("reason").and_then(Value::as_str),
        Some("mode file unsafe")
    );
    observe(&foreign, &mut reasons, &mut granted);
    for reason in [
        "never turned on",
        "mode file unsafe",
        "mode file unreadable",
        "mode file malformed",
        "turned off",
        "mode file future-dated",
        "expired",
    ] {
        assert!(reasons.contains(reason), "missing {reason} in {reasons:?}");
    }
    assert!(granted);
    let (mut rng, count) = corpus(64);
    for index in 0..count {
        let (name, at) = fuzz_case(&mut rng, &oracle.home, index);
        let _ = ask(&mut oracle, uid, &name, at, 0);
    }
}
