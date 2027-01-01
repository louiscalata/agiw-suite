use super::*;
use scenarios::{drive, row, snapshot};

// test_auto_unload.py: def drive(self, unloader, seconds, make_snapshot, step=5.0)
fn corpus(default_seed: u64) -> (XorShift64Star, usize) {
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(128usize, |s| s.parse().unwrap());
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(default_seed, |s| s.parse().unwrap());
    (XorShift64Star::new(seed), count)
}

#[test]
fn reused_instance_starts_a_new_idle_clock() {
    let sample = |key: &str| {
        let mut model = row("slot");
        model.set("modelKey", Value::string(key));
        model.set("metadata", json(r#"{"type":"embedding"}"#));
        snapshot(vec![model])
    };
    compare_ticks(&[case_steps(vec![
        drive(&sample("embed-a"), 6),
        drive(&sample("embed-b"), 7),
    ])]);
}

#[test]
// auto_unload.py: def _tight_held(self, memory, mono)
fn tight_hold_recovers_after_nan() {
    let sample = snapshot(vec![row("x")]);
    let mut steps = Vec::new();
    for mono in [100., 110., 120., 130., 140., 150., f64::NAN, 160.] {
        let mut step = drive(&sample, 1);
        step.set("mono", Value::Float(mono));
        steps.push(step);
    }
    compare_ticks(&[case_steps(steps)]);
}

// auto_unload.py: def tick(self, snapshot)
fn case_steps(steps: Vec<Value>) -> Value {
    Value::object(vec![("steps", Value::Array(steps))])
}

#[test]
// auto_unload.py: def _attempt(self, target, mono, wall, memory)
fn arbitrary_precision_refusal_status() {
    let sample = snapshot(vec![row("x")]);
    let mut cases = Vec::new();
    for status in [
        i128::MAX.to_string(),
        (1_u128 << 127).to_string(),
        "-170141183460469231731687303715884105729".into(),
        "9".repeat(4300),
    ] {
        let mut step = drive(&sample, 1);
        step.set(
            "unload",
            json(&format!(
                r#"{{"throw":"ValueError","status":{status},"message":"busy"}}"#
            )),
        );
        cases.push(case_steps(vec![drive(&sample, 6), step]));
    }
    compare_ticks(&cases);
}

#[test]
// auto_unload.py: def _attempt(self, target, mono, wall, memory)
fn recovered_clocks_and_wide_refusals_match_python() {
    let (mut rng, count) = corpus(0xC10C);
    let sample = snapshot(vec![row("x")]);
    let mut cases = Vec::new();
    for _ in 0..count {
        let start = rng.below(1000) as f64;
        let gap = rng.below(6);
        let mut steps = Vec::new();
        for index in 0..=6 {
            let mut step = drive(&sample, 1);
            step.set("mono", Value::Float(start + index as f64 * 10.0));
            if index == 6 {
                let sign = rng.choice(&["", "-"]);
                let digits = "9".repeat(39 + rng.below(300));
                let mut refusal = json(r#"{"throw":"ValueError","message":"busy"}"#);
                refusal.set("status", Value::Integer(format!("{sign}{digits}")));
                step.set("unload", refusal);
            }
            steps.push(step);
            if index == gap {
                let mut invalid = drive(&sample, 1);
                invalid.set("mono", Value::Float(f64::NAN));
                invalid.set("repeat", Value::integer(1 + rng.below(3) as i128));
                steps.push(invalid);
            }
        }
        cases.push(case_steps(steps));
    }
    compare_ticks(&cases);
}

#[test]
// auto_unload.py: def _strict_json(raw)
fn strict_json_refuses_lossy_collisions() {
    let home = Temp(urandom::mkdtemp("auto-escapes-").expect("mkdtemp"));
    let mut inputs: Vec<String> = [
        r#"{"\ud800":1,"\ud801":2}"#,
        r#"{"\udfff":1,"�":2}"#,
        r#"["\ud800","\ud801"]"#,
        r#"{"k":"\ud800","other":["\ufffd"]}"#,
        r#"["a\ud800\ufffd","\u0061\ufffd\ud800"]"#,
        r#"[{"\ud800":0},{"\ufffd":0}]"#,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let (mut rng, count) = corpus(0xD800);
    for _ in 0..count {
        let left = 0xd800 + rng.below(2048);
        let right = *rng.choice(&[left ^ 1, 0xfffd]);
        inputs.push(format!(r#"["\u{left:04X}","\u{right:04x}"]"#));
    }
    let requests: Vec<_> = inputs
        .iter()
        .map(|s| case("_strict_json", Value::string(s)))
        .collect();
    for (raw, answer) in inputs.iter().zip(oracle(&home.0, &requests)) {
        let canonical = raw
            .to_ascii_lowercase()
            .replace('�', r"\ufffd")
            .replace(r"\u0061", "a");
        assert_eq!(answer, format!(r#"["ok",{canonical}]"#), "{raw}");
        let value = au::strict_json(raw.as_bytes()).unwrap();
        assert_eq!(
            json::dumps(&value, json::DUMPS_COMPACT_SORTED),
            canonical,
            "{raw}"
        );
    }
    for (raw, expected) in [
        (r#""\ud800""#, r#""\ud800""#),
        (r#"["\ud800","\uD800"]"#, r#"["\ud800","\ud800"]"#),
        (r#"["\ud800","z\ud801"]"#, r#"["\ud800","z\ud801"]"#),
        (
            r#"["\ud83d\ude00","\\ud800","\ufffd"]"#,
            r#"["😀","\\ud800","�"]"#,
        ),
    ] {
        let parsed = au::strict_json(raw.as_bytes()).unwrap();
        assert_eq!(parsed, json(expected));
        assert_eq!(
            json::dumps(&parsed, json::DUMPS_COMPACT),
            raw.to_ascii_lowercase()
        );
    }
    compare_pure(
        &home.0,
        &[
            case("_strict_json", Value::string(r#"{"\ud800":1,"\uD800":2}"#)),
            case(
                "_strict_json",
                Value::string(r#"{"\ud83d\ude00":1,"😀":2}"#),
            ),
        ],
    );
}

#[test]
// auto_unload.py: def _follow_pending(self, mono, wall)
fn distinct_operation_ids_cannot_confirm() {
    let sample = snapshot(vec![row("x")]);
    let mut pending = drive(&sample, 1);
    pending.set("unload", json(r#"{"operationId":"op�"}"#));
    let mut follow = drive(&sample, 1);
    follow.set(
        "rawStatus",
        Value::string(r#"{"operationId":"op\ud800","status":"succeeded"}"#),
    );
    compare_ticks(&[case_steps(vec![drive(&sample, 6), pending, follow])]);
}

#[test]
// auto_unload.py: def _follow_pending(self, mono, wall)
fn ambiguous_running_id_keeps_next_unload_blocked() {
    let sample = snapshot(vec![row("x"), row("y")]);
    let mut pending = drive(&sample, 1);
    pending.set("unload", json(r#"{"operationId":"op�"}"#));
    let mut running = drive(&sample, 6);
    running.set(
        "status",
        json(r#"{"operationId":"op�","status":"running"}"#),
    );
    compare_ticks(&[case_steps(vec![drive(&sample, 6), pending, running])]);
}

#[test]
// auto_unload.py: def _seed_from_journal(self)
fn completed_unload_counts_once_after_wall_clock_rollback() {
    let sample = snapshot(vec![row("x")]);
    let mut request = drive(&sample, 1);
    request.set("unload", json(r#"{"operationId":"op","status":"running"}"#));
    let mut completion =
        json(r#"{"dt":1,"wallDelta":-2,"status":{"operationId":"op","status":"succeeded"}}"#);
    completion.set("snapshot", snapshot(vec![]));
    let case = case_steps(vec![
        drive(&sample, 6),
        request,
        completion,
        json(r#"{"action":"restart"}"#),
    ]);
    let home = Temp(urandom::mkdtemp("auto-rollback-").expect("mkdtemp"));
    let expected = oracle(&home.0, std::slice::from_ref(&case));
    let results = drive::run(&home.0.join("0/rust"), &case);
    let state = |step| &array(&array(&results[step])[0])[1];
    let before_restart = state(results.len() - 3);
    let after_restart = state(results.len() - 2);
    assert_eq!(
        before_restart.get("unloadsLastHour"),
        Some(&Value::integer(1))
    );
    let recent = array(before_restart.get("recent").unwrap());
    assert_eq!(recent[0].get("result"), Some(&Value::string("succeeded")));
    assert_eq!(recent[0].get("ts"), recent[1].get("ts"));
    assert_eq!(
        after_restart.get("unloadsLastHour"),
        Some(&Value::integer(1))
    );
    assert_eq!(
        json::dumps(&Value::Array(results), json::DUMPS_COMPACT_SORTED),
        json::dumps(&json(&expected[0]), json::DUMPS_COMPACT_SORTED)
    );
}

#[test]
fn replay_counts_completion_before_retried_request_once() {
    assert_replay_count(&[("succeeded", "op", 999), ("requested", "op", 999)], 1);
}

#[test]
fn replay_counts_request_retried_after_fsync_failure_once() {
    assert_replay_count(&[("requested", "op", 999); 3], 1);
}

#[test]
fn replay_distinguishes_operations_by_both_id_and_attempt_timestamp() {
    assert_replay_count(
        &[
            ("succeeded", "op", 998),
            ("succeeded", "op", 999),
            ("succeeded", "other", 999),
            ("succeeded", "op", 998),
            ("requested", "op", 999),
        ],
        3,
    );
}

fn assert_replay_count(rows: &[(&str, &str, u64)], expected: i128) {
    let home = Temp(urandom::mkdtemp("auto-replay-").expect("mkdtemp"));
    let mut options = Options::new(&home.0, |_| panic!("unexpected unload"));
    options.now = Box::new(|| Ok(1000.0));
    options.clock = Box::new(|| Ok(100.0));
    options.journal_path = home.0.join("journal");
    let mut journal = fs::File::create(&options.journal_path).unwrap();
    for (result, operation, ts) in rows {
        writeln!(journal, r#"{{"ts":{ts},"attemptTs":{ts},"model":"x","instanceId":"x","idleSeconds":300,"reason":"idle","memoryLevel":"ok","result":"{result}","message":null,"operationId":"{operation}"}}"#).unwrap();
    }
    drop(journal);

    let state = AutoUnloader::new(options).state();
    assert_eq!(
        state.get("unloadsLastHour"),
        Some(&Value::integer(expected))
    );
}

#[test]
// auto_unload.py: def _source_live(snapshot, source_id)
fn distinct_source_ids_are_not_live() {
    let sample = json(r#"{"sources":[{"id":"\ud800","state":"live"}]}"#);
    assert!(!au::source_live(&sample, json(r#""\ud801""#).as_pystr().unwrap()).unwrap());
}

#[test]
// auto_unload.py: def _seed_from_journal(self)
fn journal_recursion_stops_before_later_attempts() {
    let cases = [9993, 9998].map(|depth| {
        let mut case = case_steps(vec![json(r#"{"action":"state"}"#)]);
        let row = r#"{"ts":1699999999,"attemptTs":1699999999,"model":"m","instanceId":"m","idleSeconds":300,"reason":"idle","memoryLevel":"ok","result":"requested","message":null,"operationId":null}"#;
        let seed = format!("{}{}\n{row}\n", "[".repeat(depth), "]".repeat(depth));
        case.set("seed", Value::string(seed));
        case
    });
    compare_ticks(&cases);
}

#[test]
// auto_unload.py: def _seed_from_journal(self)
fn ambiguous_journal_metadata_preserves_cooldown() {
    let home = Temp(urandom::mkdtemp("auto-history-").expect("mkdtemp"));
    let mut options = Options::new(&home.0, |_| panic!("unexpected unload"));
    options.now = Box::new(|| Ok(1000.0));
    options.clock = Box::new(|| Ok(100.0));
    options.journal_path = home.0.join("journal");
    fs::write(&options.journal_path, r#"{"ts":999,"attemptTs":999,"model":"x","instanceId":"x","idleSeconds":300,"reason":"idle","memoryLevel":"ok","result":"requested","message":"\ud800","operationId":"\ud801"}"#).unwrap();
    let unloader = AutoUnloader::new(options);
    let mut sample = snapshot(vec![row("x")]);
    sample.set("sampledAt", Value::Float(1000.0));
    let state = unloader.tick(&sample);
    assert_eq!(state.get("unloadsLastHour"), Some(&Value::integer(1)));
    let candidate = &array(state.get("candidates").unwrap())[0];
    assert_eq!(
        candidate.get("blocked"),
        Some(&Value::string("auto-unloaded less than 2 min ago"))
    );
    let recent = array(state.get("recent").unwrap());
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].get("message"), Some(&json(r#""\ud800""#)));
    assert_eq!(recent[0].get("operationId"), Some(&json(r#""\ud801""#)));
}

#[test]
// auto_unload.py: def _seed_from_journal(self)
fn distinct_journal_ids_do_not_collapse_across_rows() {
    let home = Temp(urandom::mkdtemp("auto-ids-").expect("mkdtemp"));
    let mut options = Options::new(&home.0, |_| panic!("unexpected unload"));
    options.now = Box::new(|| Ok(1000.0));
    options.journal_path = home.0.join("journal");
    let first = r#"{"ts":999,"attemptTs":999,"model":"x","instanceId":"x","idleSeconds":300,"reason":"idle","memoryLevel":"ok","result":"requested","message":null,"operationId":"\ud800"}"#;
    let second = first.replace(r"\ud800", r"\ud801");
    fs::write(&options.journal_path, format!("{first}\n{second}\n")).unwrap();
    let state = AutoUnloader::new(options).state();
    assert_eq!(state.get("unloadsLastHour"), Some(&Value::integer(2)));
    let recent = array(state.get("recent").unwrap());
    let mut expected = [json(&second), json(first)];
    for row in &mut expected {
        row.set("ageSeconds", Value::Float(1.0));
    }
    assert_eq!(recent, expected);
}

// auto_unload.py: def _private_dir(directory)
fn nul_path(name: &str) {
    let home = Temp(urandom::mkdtemp("auto-path-").expect("mkdtemp"));
    let mut cases: Vec<_> = ["bad\0name", "\0", "bad\0parent/child"]
        .iter()
        .map(|s| case(name, Value::string(home.0.join(s).to_str().unwrap())))
        .collect();
    let (mut rng, count) = corpus(0xBAD);
    for _ in 0..count {
        let mut component = format!("name-{}", rng.next_u64());
        component.insert(rng.below(component.len() + 1), '\0');
        cases.push(case(
            name,
            Value::string(home.0.join(component).to_str().unwrap()),
        ));
    }
    compare_pure(&home.0, &cases);
}

#[test]
// auto_unload.py: def read_config(path)
fn nul_read_config() {
    nul_path("read_config");
}

#[test]
// auto_unload.py: def _config_signature(path)
fn nul_config_signature() {
    nul_path("_config_signature");
}

#[test]
// auto_unload.py: def _private_dir(directory)
fn nul_private_dir() {
    nul_path("_private_dir");
}

#[test]
// auto_unload.py: def tick(self, snapshot)
fn nul_state_paths_fail_closed() {
    let sample = snapshot(vec![row("x")]);
    let cases = ["config", "lock", "journal"].map(|field| {
        let mut case = case_steps(vec![
            json(r#"{"action":"state"}"#),
            drive(&sample, 7),
            json(r#"{"action":"enable","value":true}"#),
        ]);
        case.set("badPath", Value::string(field));
        case
    });
    compare_ticks(&cases);
}
