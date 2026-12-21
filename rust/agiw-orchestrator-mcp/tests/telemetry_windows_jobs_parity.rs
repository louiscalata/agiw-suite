pub mod suite_oracle;

use agiw_orchestrator_mcp::eci_fast_check::values::s;
use agiw_orchestrator_mcp::json::{
    self,
    Value::{self, Array, Bool, Float, Null},
};
use agiw_orchestrator_mcp::telemetry_windows_jobs::{
    classify_windows_jobs, read_windows_journal, windows_jobs,
};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use suite_oracle::{corpus, Oracle};

const NOW: f64 = 1_000_000.0;

// telemetry.py: def _read_windows_journal()
fn python_error(code: &str) -> Value {
    let name = match code {
        "VALUEERROR" => "ValueError",
        "OSERROR" => "OSError",
        "KEYERROR" => "KeyError",
        "TYPEERROR" => "TypeError",
        "ATTRIBUTEERROR" => "AttributeError",
        "OVERFLOWERROR" => "OverflowError",
        other => panic!("unexpected error code {other}"),
    };
    Array(vec![s("ERR"), s(name)])
}

// telemetry.py: def _read_windows_journal()
fn hex_encode(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(raw.len() * 2);
    for byte in raw {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

// telemetry.py: def _read_windows_journal()
fn same(oracle: &mut Oracle, case: &Value, rust_answer: Value) {
    let got = oracle.ask(case);
    assert_eq!(
        json::dumps(&rust_answer, json::DUMPS_COMPACT),
        json::dumps(&got, json::DUMPS_COMPACT),
        "{}",
        json::dumps(case, json::DUMPS_COMPACT)
    );
}

// telemetry.py: def _windows_jobs(now)
fn dead_array(dead: &[i32]) -> Value {
    Array(
        dead.iter()
            .copied()
            .map(|pid| Value::integer(i128::from(pid)))
            .collect(),
    )
}

// telemetry.py: def _windows_jobs(now)
fn check_jobs(oracle: &mut Oracle, home: &Path, uid: u32, path: &str, now: f64, dead: &[i32]) {
    let case = Value::object(vec![
        ("fn", s("jobs")),
        ("path", s(path)),
        ("now", Float(now)),
        ("dead", dead_array(dead)),
    ]);
    let gone: Vec<Option<i32>> = dead.iter().copied().map(Some).collect();
    let answer = match windows_jobs(&home.join(path), uid, now, &|pid| !gone.contains(&pid)) {
        Ok((summary, source)) => Array(vec![summary, source]),
        Err(error) => python_error(error.code()),
    };
    same(oracle, &case, answer);
}

// telemetry.py: def _windows_jobs(now)
fn oracle_journal(oracle: &mut Oracle, path: &str, now: f64) -> String {
    let case = Value::object(vec![
        ("fn", s("jobs")),
        ("path", s(path)),
        ("now", Float(now)),
        ("dead", Array(vec![])),
    ]);
    let Array(items) = &oracle.ask(&case) else {
        panic!("jobs answer");
    };
    items[0]
        .get("journal")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

// telemetry.py: def _read_windows_journal()
fn check_read(oracle: &mut Oracle, home: &Path, uid: u32, path: &str) {
    let case = Value::object(vec![
        ("fn", s("read")),
        ("path", s(path)),
        ("now", Float(NOW)),
        ("dead", Array(vec![])),
    ]);
    let answer = match read_windows_journal(&home.join(path), uid) {
        Ok(None) => Value::object(vec![("raw", Null), ("complete", Bool(true))]),
        Ok(Some(tail)) => Value::object(vec![
            ("raw", Value::string(hex_encode(&tail.raw))),
            ("complete", Bool(tail.complete)),
        ]),
        Err(error) => python_error(error.0),
    };
    same(oracle, &case, answer);
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn check_classify(oracle: &mut Oracle, jobs: Value, now: f64, dead: &[i32]) {
    let case = Value::object(vec![
        ("fn", s("classify")),
        ("path", s("unused")),
        ("now", Float(now)),
        ("dead", dead_array(dead)),
        ("jobs", jobs.clone()),
    ]);
    let gone: Vec<Option<i32>> = dead.iter().copied().map(Some).collect();
    let mut owned = jobs;
    let answer = match classify_windows_jobs(&mut owned, now, &|pid| !gone.contains(&pid)) {
        Ok(classified) => Array(vec![
            Array(classified.in_flight),
            Array(classified.recent),
            classified.last_success,
            Value::integer(i128::try_from(classified.unsettled).unwrap()),
            owned,
        ]),
        Err(error) => python_error(error.code()),
    };
    same(oracle, &case, answer);
}

// telemetry.py: def _read_windows_journal()
fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions).unwrap();
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn jid(n: u64) -> String {
    format!("mac-{n:020x}")
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn enqueue(id: &str, unix: f64, timeout: i32, pid: i32, model: &str) -> String {
    format!(
        "{{\"v\":1,\"event\":\"enqueued\",\"id\":\"{id}\",\"unix\":{unix},\"timeout\":{timeout},\"pid\":{pid},\"model\":\"{model}\"}}"
    )
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn result_line(id: &str, unix: f64, status: &str, model: &str, elapsed: f64) -> String {
    format!(
        "{{\"v\":1,\"event\":\"result\",\"id\":\"{id}\",\"unix\":{unix},\"status\":\"{status}\",\"model\":\"{model}\",\"elapsedSeconds\":{elapsed}}}"
    )
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn event_line(event: &str, id: &str, unix: f64) -> String {
    format!("{{\"v\":1,\"event\":\"{event}\",\"id\":\"{id}\",\"unix\":{unix}}}")
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn join_lines(rows: &[String]) -> Vec<u8> {
    let mut body = Vec::new();
    for row in rows {
        body.extend(row.as_bytes());
        body.push(b'\n');
    }
    body
}

// telemetry.py: def _classify_windows_jobs(jobs, now)
fn full_job(state: &str, settled: Value, timeout: Value, pid: Value) -> Value {
    Value::object(vec![
        ("id", s("mac-000000000000000000aa")),
        ("state", s(state)),
        ("model", s("m")),
        ("enqueuedUnix", Float(NOW - 10.0)),
        ("settledUnix", settled),
        ("timeout", timeout),
        ("elapsedSeconds", Float(1.5)),
        ("pid", pid),
        ("client", Null),
        ("lane", Null),
        ("predictedPerSecond", Null),
        ("completionTokens", Null),
        ("promptPerSecond", Null),
        ("promptTokens", Null),
        ("draftN", Null),
        ("draftNAccepted", Null),
        ("draftAcceptanceRate", Null),
        ("fallbackReason", Null),
        ("flags", Array(vec![])),
        ("cancelRequested", Bool(false)),
    ])
}

// telemetry_windows_evidence.py: def _fold_windows_journal(lines, now)
fn over_max() -> Vec<u8> {
    let mut body = Vec::new();
    let mut n = 1u64;
    while body.len() <= 262144 {
        let row = enqueue(&jid(n), 1.0, 30, 50, "m");
        body.extend(row.as_bytes());
        body.push(b'\n');
        n += 1;
    }
    body
}

// telemetry.py: def _windows_jobs(now)
fn journal(home: &Path, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
    let path = home.join(name);
    write_mode(&path, bytes, mode);
    path
}

// telemetry.py: def _read_windows_journal()
fn sized_journal(total: usize, prefix: &[u8], now: f64) -> Vec<u8> {
    let mut body = prefix.to_vec();
    let mut n = 1u64;
    let step = enqueue(&jid(1), now - 10.0, 120, 50, "m").len() + 1;
    while total - body.len() > 2 * step {
        let row = enqueue(&jid(n), now - 10.0, 120, 50, "m");
        body.extend(row.as_bytes());
        body.push(b'\n');
        n += 1;
    }
    let remain = total - body.len();
    let minimal = enqueue(&jid(n), now - 10.0, 120, 50, "m");
    let pad = remain - minimal.len() - 1;
    let mut line = minimal;
    line.insert_str(line.len() - 1, &" ".repeat(pad));
    body.extend(line.as_bytes());
    body.push(b'\n');
    assert_eq!(body.len(), total);
    body
}

#[test]
// telemetry.py: def _windows_jobs(now)
fn windows_jobs_parity() {
    let mut oracle = Oracle::new(include_str!("telemetry_windows_jobs.pyfragment"));
    let home = oracle.home.clone();
    let uid = fs::metadata(&home).unwrap().uid();
    let alive_id = jid(1);
    let dead_id = jid(2);
    let late_id = jid(3);
    let done_id = jid(4);
    let older = jid(5);
    let newer = jid(6);
    let empty_model = jid(7);
    let cancel_id = jid(8);
    let mixed_id = jid(9);
    let bare_id = jid(10);
    let old_id = jid(11);
    let uncertain = jid(12);
    let invalid = jid(13);
    let unresolved = jid(14);
    let cancelled = jid(15);

    check_read(&mut oracle, &home, uid, "missing.jsonl");
    check_jobs(&mut oracle, &home, uid, "missing.jsonl", NOW, &[]);

    fs::create_dir(home.join("journal-dir")).unwrap();
    check_read(&mut oracle, &home, uid, "journal-dir");
    check_jobs(&mut oracle, &home, uid, "journal-dir", NOW, &[]);

    let linked = join_lines(&[enqueue(&alive_id, NOW - 10.0, 120, 2200, "m")]);
    journal(&home, "link-target.jsonl", &linked, 0o600);
    symlink(home.join("link-target.jsonl"), home.join("link.jsonl")).unwrap();
    check_read(&mut oracle, &home, uid, "link.jsonl");
    check_jobs(&mut oracle, &home, uid, "link.jsonl", NOW, &[]);

    journal(&home, "mode.jsonl", &linked, 0o644);
    check_read(&mut oracle, &home, uid, "mode.jsonl");
    check_jobs(&mut oracle, &home, uid, "mode.jsonl", NOW, &[]);

    journal(&home, "hard.jsonl", &linked, 0o600);
    fs::hard_link(home.join("hard.jsonl"), home.join("hard-peer.jsonl")).unwrap();
    check_read(&mut oracle, &home, uid, "hard.jsonl");
    check_jobs(&mut oracle, &home, uid, "hard.jsonl", NOW, &[]);

    journal(&home, "empty.jsonl", b"", 0o600);
    check_read(&mut oracle, &home, uid, "empty.jsonl");
    check_jobs(&mut oracle, &home, uid, "empty.jsonl", NOW, &[]);

    journal(
        &home,
        "inflight.jsonl",
        &join_lines(&[enqueue(&alive_id, NOW - 10.0, 120, 2200, "m")]),
        0o600,
    );
    check_read(&mut oracle, &home, uid, "inflight.jsonl");
    check_jobs(&mut oracle, &home, uid, "inflight.jsonl", NOW, &[]);

    journal(
        &home,
        "dead.jsonl",
        &join_lines(&[enqueue(&dead_id, NOW - 10.0, 120, 2201, "m")]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "dead.jsonl", NOW, &[2201]);

    journal(
        &home,
        "late.jsonl",
        &join_lines(&[enqueue(&late_id, NOW - 1000.0, 30, 2202, "m")]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "late.jsonl", NOW, &[]);

    journal(
        &home,
        "success.jsonl",
        &join_lines(&[
            enqueue(&done_id, NOW - 40.0, 120, 2203, "m"),
            result_line(&done_id, NOW - 20.0, "success", "m", 12.5),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "success.jsonl", NOW, &[]);

    journal(
        &home,
        "two-success.jsonl",
        &join_lines(&[
            enqueue(&older, NOW - 400.0, 120, 2204, "m"),
            result_line(&older, NOW - 300.0, "success", "m", 4.0),
            enqueue(&newer, NOW - 80.0, 120, 2205, "m"),
            result_line(&newer, NOW - 15.0, "success", "beta", 3.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "two-success.jsonl", NOW, &[]);

    journal(
        &home,
        "empty-model.jsonl",
        &join_lines(&[
            enqueue(&empty_model, NOW - 50.0, 120, 2206, ""),
            result_line(&empty_model, NOW - 25.0, "success", "", 2.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "empty-model.jsonl", NOW, &[]);

    journal(
        &home,
        "cancel.jsonl",
        &join_lines(&[
            enqueue(&cancel_id, NOW - 8.0, 120, 2207, "m"),
            event_line("cancel-requested", &cancel_id, NOW - 4.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "cancel.jsonl", NOW, &[]);

    let mut mixed = Vec::new();
    mixed.extend(enqueue(&mixed_id, NOW - 12.0, 120, 2208, "m").as_bytes());
    mixed.extend(b"\r\n{not-json\r[]\n");
    mixed.extend(result_line(&mixed_id, NOW - 6.0, "success", "m", 1.0).as_bytes());
    journal(&home, "mixed.jsonl", &mixed, 0o600);
    check_read(&mut oracle, &home, uid, "mixed.jsonl");
    check_jobs(&mut oracle, &home, uid, "mixed.jsonl", NOW, &[]);

    let bare = enqueue(&bare_id, NOW - 9.0, 90, 2209, "m");
    journal(&home, "nonewline.jsonl", bare.as_bytes(), 0o600);
    check_read(&mut oracle, &home, uid, "nonewline.jsonl");
    check_jobs(&mut oracle, &home, uid, "nonewline.jsonl", NOW, &[]);

    let mut many = Vec::new();
    for n in 1..=2001 {
        let row = enqueue(&jid(1000 + n), NOW - 5.0, 60, 2300, "m");
        many.extend(row.as_bytes());
        many.push(b'\n');
    }
    journal(&home, "long.jsonl", &many, 0o600);
    check_read(&mut oracle, &home, uid, "long.jsonl");
    check_jobs(&mut oracle, &home, uid, "long.jsonl", NOW, &[]);

    journal(&home, "tail.jsonl", &over_max(), 0o600);
    check_read(&mut oracle, &home, uid, "tail.jsonl");
    check_jobs(&mut oracle, &home, uid, "tail.jsonl", 10.0, &[]);

    journal(
        &home,
        "stale.jsonl",
        &join_lines(&[
            enqueue(&old_id, NOW - 4000.0, 60, 2210, "m"),
            result_line(&old_id, NOW - 2000.0, "success", "m", 8.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "stale.jsonl", NOW, &[]);

    journal(
        &home,
        "other-events.jsonl",
        &join_lines(&[
            enqueue(&uncertain, NOW - 30.0, 90, 2211, "m"),
            event_line("publish-uncertain", &uncertain, NOW - 20.0),
            enqueue(&invalid, NOW - 30.0, 90, 2212, "m"),
            event_line("invalid-result", &invalid, NOW - 18.0),
            enqueue(&unresolved, NOW - 30.0, 90, 2213, "m"),
            event_line("unresolved", &unresolved, NOW - 16.0),
            enqueue(&cancelled, NOW - 30.0, 90, 2214, "m"),
            result_line(&cancelled, NOW - 14.0, "cancelled", "m", 1.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "other-events.jsonl", NOW, &[]);

    journal(
        &home,
        "bad-ab.jsonl",
        &join_lines(&[enqueue(
            "ab000000000000000000000000000001",
            NOW - 10.0,
            120,
            2400,
            "m",
        )]),
        0o600,
    );
    check_read(&mut oracle, &home, uid, "bad-ab.jsonl");
    check_jobs(&mut oracle, &home, uid, "bad-ab.jsonl", NOW, &[]);
    journal(
        &home,
        "bad-short.jsonl",
        &join_lines(&[enqueue("mac-short", NOW - 10.0, 120, 2401, "m")]),
        0o600,
    );
    check_read(&mut oracle, &home, uid, "bad-short.jsonl");
    check_jobs(&mut oracle, &home, uid, "bad-short.jsonl", NOW, &[]);
    journal(
        &home,
        "bad-long.jsonl",
        &join_lines(&[enqueue(
            &format!("mac-{}", "a".repeat(81)),
            NOW - 10.0,
            120,
            2402,
            "m",
        )]),
        0o600,
    );
    check_read(&mut oracle, &home, uid, "bad-long.jsonl");
    check_jobs(&mut oracle, &home, uid, "bad-long.jsonl", NOW, &[]);

    journal(
        &home,
        "error-result.jsonl",
        &join_lines(&[
            enqueue(&jid(16), NOW - 40.0, 120, 2410, "m"),
            result_line(&jid(16), NOW - 12.0, "error", "m", 3.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "error-result.jsonl", NOW, &[]);

    check_classify(
        &mut oracle,
        Value::object(vec![("a", Value::object(vec![]))]),
        NOW,
        &[],
    );
    check_classify(
        &mut oracle,
        Value::object(vec![(
            "a",
            full_job("in-flight", Null, s("nope"), Value::integer(7)),
        )]),
        NOW,
        &[],
    );
    check_classify(
        &mut oracle,
        Value::object(vec![(
            "a",
            full_job("in-flight", Null, Value::integer(60), Null),
        )]),
        NOW,
        &[],
    );
    check_classify(
        &mut oracle,
        Value::object(vec![(
            "a",
            Value::object(vec![("state", s("success")), ("settledUnix", Null)]),
        )]),
        NOW,
        &[],
    );

    let budget_id = jid(20);
    for (name, age, pid) in [
        ("budget-30.jsonl", 60.0, 3010_i32),
        ("budget-30-5.jsonl", 60.5, 3011),
        ("budget-31.jsonl", 61.0, 3012),
    ] {
        journal(
            &home,
            name,
            &join_lines(&[enqueue(&budget_id, NOW - age, 30, pid, "m")]),
            0o600,
        );
        check_read(&mut oracle, &home, uid, name);
        check_jobs(&mut oracle, &home, uid, name, NOW, &[]);
        let mut job = full_job(
            "in-flight",
            Null,
            Value::integer(30),
            Value::integer(i128::from(pid)),
        );
        job.set("enqueuedUnix", Float(NOW - age));
        check_classify(&mut oracle, Value::object(vec![("a", job)]), NOW, &[]);
    }

    let recent_id = jid(21);
    for (name, age) in [
        ("recent-1700.jsonl", 1700.0),
        ("recent-1750.jsonl", 1750.0),
        ("recent-1800.jsonl", 1800.0),
        ("recent-1800-5.jsonl", 1800.5),
    ] {
        journal(
            &home,
            name,
            &join_lines(&[
                enqueue(&recent_id, NOW - age - 10.0, 60, 3020, "m"),
                result_line(&recent_id, NOW - age, "success", "m", 2.0),
            ]),
            0o600,
        );
        check_jobs(&mut oracle, &home, uid, name, NOW, &[]);
        let mut job = full_job(
            "success",
            Float(NOW - age),
            Value::integer(60),
            Value::integer(3020),
        );
        job.set("id", s(&recent_id));
        check_classify(&mut oracle, Value::object(vec![("a", job)]), NOW, &[]);
    }

    let first_id = jid(22);
    let middle_id = jid(23);
    let last_id = jid(24);
    journal(
        &home,
        "last-order.jsonl",
        &join_lines(&[
            enqueue(&first_id, NOW - 400.0, 60, 3030, "alpha"),
            result_line(&first_id, NOW - 300.0, "success", "alpha", 4.0),
            enqueue(&middle_id, NOW - 40.0, 60, 3031, "beta"),
            result_line(&middle_id, NOW - 10.0, "success", "beta", 1.0),
            enqueue(&last_id, NOW - 200.0, 60, 3032, "gamma"),
            result_line(&last_id, NOW - 100.0, "success", "gamma", 2.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "last-order.jsonl", NOW, &[]);
    let tie_a = jid(25);
    let tie_b = jid(26);
    journal(
        &home,
        "last-tie.jsonl",
        &join_lines(&[
            enqueue(&tie_a, NOW - 80.0, 60, 3033, "alpha"),
            result_line(&tie_a, NOW - 40.0, "success", "alpha", 3.0),
            enqueue(&tie_b, NOW - 70.0, 60, 3034, "beta"),
            result_line(&tie_b, NOW - 40.0, "success", "beta", 5.0),
        ]),
        0o600,
    );
    check_jobs(&mut oracle, &home, uid, "last-tie.jsonl", NOW, &[]);
    let mut ordered = Value::Object(vec![]);
    for (key, age, model) in [
        ("a", 300.0, "alpha"),
        ("b", 10.0, "beta"),
        ("c", 100.0, "gamma"),
    ] {
        let mut job = full_job("success", Float(NOW - age), Value::integer(60), Null);
        job.set("id", s(key));
        job.set("model", s(model));
        ordered.set(key, job);
    }
    check_classify(&mut oracle, ordered, NOW, &[]);
    let mut tied = Value::Object(vec![]);
    for (key, model) in [("a", "alpha"), ("b", "beta")] {
        let mut job = full_job("success", Float(NOW - 40.0), Value::integer(60), Null);
        job.set("id", s(key));
        job.set("model", s(model));
        tied.set(key, job);
    }
    check_classify(&mut oracle, tied, NOW, &[]);

    let mut valid = Vec::new();
    for n in 1..=10 {
        let id = jid(4000 + n);
        valid.extend(enqueue(&id, NOW - 100.0, 30, 2, "m").as_bytes());
        valid.push(b'\n');
        valid.extend(result_line(&id, NOW - 50.0, "success", "m", 1.0).as_bytes());
        valid.push(b'\n');
    }
    for (name, total, pad, before) in [
        ("lines2000.jsonl", 2000usize, &b"\n"[..], false),
        ("lines2001.jsonl", 2001, &b"\n"[..], false),
        ("space2000.jsonl", 2000, &b" \n"[..], false),
        ("space2001.jsonl", 2001, &b" \n"[..], false),
        ("before2000.jsonl", 2000, &b"\n"[..], true),
        ("before2001.jsonl", 2001, &b"\n"[..], true),
    ] {
        let mut body = Vec::new();
        let pads = total - 20;
        if before {
            for _ in 0..pads {
                body.extend(pad);
            }
            body.extend(&valid);
        } else {
            body.extend(&valid);
            for _ in 0..pads {
                body.extend(pad);
            }
        }
        journal(&home, name, &body, 0o600);
        check_read(&mut oracle, &home, uid, name);
        check_jobs(&mut oracle, &home, uid, name, NOW, &[]);
    }
    assert_eq!(
        oracle_journal(&mut oracle, "lines2000.jsonl", NOW),
        "recorded"
    );
    assert_ne!(
        oracle_journal(&mut oracle, "lines2001.jsonl", NOW),
        "recorded"
    );

    for (name, mode) in [
        ("mode600.jsonl", 0o600_u32),
        ("mode640.jsonl", 0o640),
        ("mode660.jsonl", 0o660),
        ("mode610.jsonl", 0o610),
    ] {
        journal(&home, name, &linked, mode);
        check_read(&mut oracle, &home, uid, name);
        check_jobs(&mut oracle, &home, uid, name, NOW, &[]);
    }

    let exact = sized_journal(262144, b"", NOW);
    journal(&home, "cap-exact.jsonl", &exact, 0o600);
    check_read(&mut oracle, &home, uid, "cap-exact.jsonl");
    check_jobs(&mut oracle, &home, uid, "cap-exact.jsonl", NOW, &[]);

    let boundary = sized_journal(262145, b"\n", NOW);
    assert_eq!(boundary[0], b'\n');
    assert_ne!(boundary[1], b'\n');
    journal(&home, "cap-boundary.jsonl", &boundary, 0o600);
    check_read(&mut oracle, &home, uid, "cap-boundary.jsonl");
    check_jobs(&mut oracle, &home, uid, "cap-boundary.jsonl", NOW, &[]);

    let mid = sized_journal(262145, b"", NOW);
    assert_eq!(mid[0], b'{');
    assert_ne!(mid[1], b'\n');
    journal(&home, "cap-mid.jsonl", &mid, 0o600);
    check_read(&mut oracle, &home, uid, "cap-mid.jsonl");
    check_jobs(&mut oracle, &home, uid, "cap-mid.jsonl", NOW, &[]);

    let over = sized_journal(262146, b"\r\n", NOW);
    assert_eq!(over[1], b'\n');
    journal(&home, "cap-over.jsonl", &over, 0o600);
    check_read(&mut oracle, &home, uid, "cap-over.jsonl");
    check_jobs(&mut oracle, &home, uid, "cap-over.jsonl", NOW, &[]);

    let (mut rng, count) = corpus(64);
    let events = [
        "enqueued",
        "result",
        "unresolved",
        "publish-uncertain",
        "invalid-result",
        "cancel-requested",
    ];
    let statuses = ["success", "error", "cancelled"];
    let broken_statuses = ["success", "error", "cancelled", "timeout", "nope"];
    let timeouts = [1_i32, 30, 600, 0, 900];
    for index in 0..count {
        let name = "fuzz.jsonl";
        let full = home.join(name);
        let _ = fs::remove_file(&full);
        let kind = rng.below(10);
        let now = 5_000_000.0 + rng.below(20_000) as f64;
        let mut used = Vec::new();
        if kind != 0 {
            let id_count = 1 + rng.below(4);
            let ids: Vec<String> = (0..id_count)
                .map(|slot| jid(10_000 + (index as u64) * 8 + slot as u64))
                .collect();
            let mut body = Vec::new();
            for _ in 0..rng.below(13) {
                let id = if rng.below(17) == 0 {
                    "mac-short"
                } else {
                    rng.choice(&ids)
                };
                let event = rng.choice(&events);
                let unix = now - rng.below(4_000) as f64;
                let pid = 2 + rng.below(80_000) as i32;
                used.push(pid);
                let status = if rng.below(7) == 0 {
                    *rng.choice(&broken_statuses)
                } else {
                    *rng.choice(&statuses)
                };
                let mut row = match *event {
                    "enqueued" => enqueue(
                        id,
                        unix,
                        timeouts[rng.below(timeouts.len())],
                        pid,
                        rng.choice(&["m", "", "beta"]),
                    ),
                    "result" => result_line(
                        id,
                        unix,
                        status,
                        rng.choice(&["m", ""]),
                        rng.below(20) as f64,
                    ),
                    _ => event_line(event, id, unix),
                };
                if rng.below(9) == 0 {
                    row = format!(
                        "{{\"v\":2,\"event\":\"{event}\",\"id\":\"{id}\",\"unix\":{unix}}}"
                    );
                }
                if rng.below(11) == 0 {
                    row.truncate(row.len() / 2);
                }
                body.extend(row.as_bytes());
                body.extend(if rng.below(4) == 0 {
                    b"\r\n" as &[u8]
                } else {
                    b"\n"
                });
                if rng.below(8) == 0 {
                    body.extend(b"{bad\r");
                }
            }
            let mode = if kind == 1 { 0o644 } else { 0o600 };
            write_mode(&full, &body, mode);
        }
        let dead: Vec<i32> = used.into_iter().filter(|_| rng.below(2) == 0).collect();
        check_read(&mut oracle, &home, uid, name);
        check_jobs(&mut oracle, &home, uid, name, now, &dead);
    }
}
