use super::*;
use scenarios::{drive, row, snapshot};

#[test]
fn concurrent_toggles_each_report_their_own_setting() {
    let home = Temp(urandom::mkdtemp("auto-toggle-").expect("mkdtemp"));
    let owner = AutoUnloader::new(Options::new(&home.0, |_| panic!("unexpected unload")));
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for i in 0..8 {
            let (owner, start) = (&owner, &start);
            scope.spawn(move || {
                start.wait();
                for step in 0..16 {
                    let enabled = Value::Bool((i + step) % 2 == 0);
                    let state = owner.set_enabled(&enabled).unwrap();
                    assert_eq!(state.get("enabled"), Some(&enabled));
                }
            });
        }
    });
}

#[test]
fn close_during_router_check_defers_takeover_and_cancels_dispatch() {
    close_during_tick(false);
}

#[test]
fn close_during_unload_callback_defers_takeover_until_attempt_is_recorded() {
    close_during_tick(true);
}

fn close_during_tick(pause_in_unload: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    let home = Temp(urandom::mkdtemp("auto-close-").expect("mkdtemp"));
    let config = home.0.join("config");
    let journal = home.0.join("journal");
    fs::write(
        &config,
        r#"{"enabled":true,"tightIdleMinutes":1,"maxPerHour":1}"#,
    )
    .unwrap();
    let mono = Arc::new(AtomicUsize::new(0));
    let (calls, requests) = mpsc::channel();
    let (entered, checking) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(paused);
    let pause = Arc::new(move || {
        entered.send(()).unwrap();
        paused
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
    });
    let options = |name| {
        let calls = calls.clone();
        let pause = Arc::clone(&pause);
        let mut options = Options::new(&home.0, move |id| {
            if pause_in_unload && name == "owner" {
                pause();
            }
            calls.send((name, id.to_owned())).unwrap();
            Ok(json(r#"{"operationId":"fixture-op"}"#))
        });
        let clock = mono.clone();
        let wall = mono.clone();
        options.clock = Box::new(move || Ok(clock.load(Ordering::Relaxed) as f64));
        options.now = Box::new(move || Ok(1000.0 + wall.load(Ordering::Relaxed) as f64));
        options.config_path = config.clone();
        options.journal_path = journal.clone();
        options
    };
    let sample = || {
        let mut sample = snapshot(vec![row("x")]);
        sample.set(
            "sampledAt",
            Value::Float(1000.0 + mono.load(Ordering::Relaxed) as f64),
        );
        sample
    };
    let mut owner_options = options("owner");
    if !pause_in_unload {
        let pause = Arc::clone(&pause);
        owner_options.route_check_fn = Some(Box::new(move || {
            pause();
            Ok(snapshot(vec![row("x")]))
        }));
    }
    let owner = AutoUnloader::new(owner_options);
    let successor = AutoUnloader::new(options("successor"));
    for _ in 0..6 {
        owner.tick(&sample());
        successor.tick(&sample());
        mono.fetch_add(10, Ordering::Relaxed);
    }

    let during_close = std::thread::scope(|scope| {
        let tick = scope.spawn(|| owner.tick(&sample()));
        checking.recv_timeout(Duration::from_secs(5)).unwrap();
        owner.close();
        let state = successor.tick(&sample());
        resume.send(()).unwrap();
        tick.join().unwrap();
        state
    });
    mono.fetch_add(10, Ordering::Relaxed);
    let after_close = successor.tick(&sample());

    assert_eq!(
        during_close.get("blocked"),
        Some(&Value::string("another Monitor owns auto-unload"))
    );
    let rows = fs::read_to_string(journal).unwrap();
    assert_eq!(rows.lines().count(), 1);
    let expected_caller = if pause_in_unload {
        assert_eq!(
            after_close.get("blocked"),
            Some(&Value::string("hourly limit reached (1/1)"))
        );
        let row = json(rows.trim());
        assert_eq!(row.get("instanceId"), Some(&Value::string("x")));
        assert_eq!(row.get("result"), Some(&Value::string("requested")));
        "owner"
    } else {
        "successor"
    };
    assert_eq!(
        requests.try_iter().collect::<Vec<_>>(),
        vec![(expected_caller, "x".into())]
    );
}

#[test]
fn close_allows_takeover_while_state_is_stalled() {
    use std::sync::{mpsc, Mutex};

    let home = Temp(urandom::mkdtemp("auto-state-close-").expect("mkdtemp"));
    let options = || {
        let mut options = Options::new(&home.0, |_| panic!("unexpected unload"));
        options.config_path = home.0.join("config");
        options.clock = Box::new(|| Ok(0.0));
        options.now = Box::new(|| Ok(1000.0));
        options
    };
    let (entered, reading) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(paused);
    let mut owner_options = options();
    fs::write(&owner_options.config_path, r#"{"enabled":true}"#).unwrap();
    owner_options.now = Box::new(move || {
        entered.send(()).unwrap();
        paused
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        Ok(1000.0)
    });
    let owner = AutoUnloader::new(owner_options);
    let mut sample = snapshot(vec![row("x")]);
    sample.set("sampledAt", Value::Float(1000.0));
    let during_read = std::thread::scope(|scope| {
        let read = scope.spawn(|| owner.state());
        reading.recv_timeout(Duration::from_secs(5)).unwrap();
        owner.close();
        let successor = AutoUnloader::new(options());
        let state = successor.tick(&sample);
        resume.send(()).unwrap();
        read.join().unwrap();
        state
    });
    assert_eq!(during_read.get("blocked"), Some(&Value::Null));
}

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
