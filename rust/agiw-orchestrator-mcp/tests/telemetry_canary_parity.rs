pub mod suite_oracle;

use agiw_orchestrator_mcp::json::{self, Value};
use agiw_orchestrator_mcp::sha256::hexdigest;
use agiw_orchestrator_mcp::telemetry_canary::canary;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use suite_oracle::{corpus, soup, Oracle, XorShift64Star};

const NOW: f64 = 1024.125;
const PHASES: [&str; 6] = ["READY", "CLAIMED", "SENT", "RECEIVED", "VERIFIED", "HELD"];

#[derive(Default)]
struct Seen {
    unavailable: bool,
    error: bool,
    recorded: bool,
    detail_unavailable: bool,
    detail_error: bool,
    detail_enabled: bool,
    detail_disabled: bool,
    summary_cleared: bool,
    enabled_true: bool,
    enabled_false: bool,
    counts_null: bool,
    counts_ready: bool,
    counts_claimed: bool,
    counts_sent: bool,
    counts_received: bool,
    counts_verified: bool,
    counts_held: bool,
    outstanding_null: bool,
    outstanding_zero: bool,
    outstanding_some: bool,
    age_null_unavailable: bool,
    recorded_age_null: bool,
    recorded_age_some: bool,
    empty_enabled: bool,
    empty_disabled: bool,
    held_blocking: bool,
    held_clear: bool,
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn digest(value: &Value) -> String {
    hexdigest(
        json::dumps_unicode(value, json::DUMPS_COMPACT_SORTED)
            .into_string()
            .unwrap()
            .as_bytes(),
    )
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn set_mode(path: &Path, bits: u32) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(bits);
    fs::set_permissions(path, permissions).unwrap();
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn write_text(dir: &Path, body: &str, bits: u32) {
    let path = dir.join("state.json");
    fs::write(&path, body).unwrap();
    set_mode(&path, bits);
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn write_state(dir: &Path, state: &Value) {
    let text = json::dumps_unicode(state, json::DUMPS_COMPACT)
        .into_string()
        .unwrap();
    write_text(dir, &text, 0o600);
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn seal(config: Value, enabled: bool, events: Value) -> Value {
    let config_hash = digest(&config);
    let mut state = Value::object(vec![
        ("schema", Value::integer(1)),
        ("config", config),
        ("configHash", Value::string(config_hash.as_str())),
        ("enabled", Value::Bool(enabled)),
        ("events", events),
    ]);
    let integrity = digest(&state);
    state.set("integrityHash", Value::string(integrity.as_str()));
    state
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn fresh_dir(home: &Path, n: &mut u32) -> PathBuf {
    let path = home.join(format!("c{n}"));
    *n += 1;
    fs::create_dir(&path).unwrap();
    set_mode(&path, 0o700);
    path
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn check_offset(oracle: &mut Oracle, root: &Path, now: f64, uid: u32, uid_offset: u32) -> Value {
    let case = Value::object(vec![
        ("root", Value::string(root.to_str().unwrap())),
        (
            "path",
            Value::string(root.join("state.json").to_str().unwrap()),
        ),
        ("now", Value::Float(now)),
        ("uid_offset", Value::integer(i128::from(uid_offset))),
    ]);
    let expected = oracle.ask(&case);
    let (summary, source) = canary(root, uid + uid_offset, now);
    let got = json::dumps(&Value::Array(vec![summary, source]), json::DUMPS_COMPACT);
    let want = json::dumps(&expected, json::DUMPS_COMPACT);
    assert_eq!(got, want);
    expected
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn check(oracle: &mut Oracle, root: &Path, now: f64, uid: u32) -> Value {
    check_offset(oracle, root, now, uid, 0)
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn open() -> (Oracle, u32) {
    let oracle = Oracle::new(include_str!("telemetry_canary.pyfragment"));
    let uid = fs::metadata(&oracle.home).unwrap().uid();
    (oracle, uid)
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn corrupt(state: &mut Value, key: &str) {
    state.set(key, Value::string("0".repeat(64).as_str()));
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn event_with(
    id: &str,
    phase: &str,
    created: i128,
    claim: Option<i128>,
    held: Option<(i128, bool)>,
) -> Value {
    let mut event = Value::object(vec![
        ("eventId", Value::string(id)),
        ("state", Value::string(phase)),
        ("createdAt", Value::integer(created)),
    ]);
    if let Some(stamp) = claim {
        event.set("claimAt", Value::integer(stamp));
    }
    if let Some((stamp, blocks)) = held {
        event.set("heldAt", Value::integer(stamp));
        event.set("heldBlocksTarget", Value::Bool(blocks));
    }
    event
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn store_events(dir: &Path, enabled: bool, config: Value, events: Value) {
    write_state(dir, &seal(config, enabled, events));
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn one_event(id: &str, event: Value) -> Value {
    let mut events = Value::object(vec![]);
    events.set(id, event);
    events
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn random_config(rng: &mut XorShift64Star) -> Value {
    let mut config = Value::object(vec![
        ("note", Value::string(soup(rng, 3).as_str())),
        ("mark", Value::string("café")),
        ("ratio", Value::Float(1.5)),
    ]);
    if rng.below(2) == 0 {
        config.set("n", Value::integer(rng.below(50) as i128));
    }
    config
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn random_event(rng: &mut XorShift64Star, id: &str) -> Value {
    let phase = *rng.choice(&PHASES);
    let created = 1 + rng.below(2000) as i128;
    let claim =
        matches!(phase, "CLAIMED" | "SENT" | "RECEIVED" | "VERIFIED").then_some(created + 1);
    let held = (phase == "HELD").then_some((created + 2, rng.below(2) == 0));
    let mut event = event_with(id, phase, created, claim, held);
    match rng.below(14) {
        0 => event.set("createdAt", Value::integer(0)),
        1 => event.set("createdAt", Value::integer(-8)),
        2 => event.set("createdAt", Value::Bool(false)),
        3 => event.set("createdAt", Value::Float(1.5)),
        4 => event.set("eventId", Value::string("mismatch")),
        5 => event.set("state", Value::string("UNKNOWN")),
        6 => event.set("createdAt", Value::Integer("8".repeat(40))),
        7 => event.set("createdAt", Value::integer(9_000_000_000_000)),
        8 => event.set("claimAt", Value::Null),
        9 => {
            event.set("heldAt", Value::integer(-1));
            event.set("heldBlocksTarget", Value::string("no"));
        }
        10 => event.set("note", Value::string(soup(rng, 2).as_str())),
        _ => {}
    }
    event
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn fuzz_one(rng: &mut XorShift64Star, dir: &Path) {
    match rng.below(16) {
        0 => {
            set_mode(dir, 0o755);
            return;
        }
        1 => return,
        2 => {
            write_text(dir, "not-json", 0o600);
            return;
        }
        3 => {
            write_text(dir, "[]", 0o600);
            return;
        }
        _ => {}
    }
    let mut events = Value::object(vec![]);
    for index in 0..rng.below(5) {
        let id = format!("e{index}");
        if rng.below(11) == 0 {
            events.set(id.as_str(), Value::integer(0));
        } else {
            let event = random_event(rng, &id);
            events.set(id.as_str(), event);
        }
    }
    let mut state = seal(random_config(rng), rng.below(2) == 0, events);
    match rng.below(10) {
        0 => corrupt(&mut state, "configHash"),
        1 => corrupt(&mut state, "integrityHash"),
        2 => state.set("schema", Value::integer(2)),
        3 => state.set("extra", Value::Bool(false)),
        4 => state.set("enabled", Value::integer(1)),
        _ => {}
    }
    write_state(dir, &state);
    if rng.below(12) == 0 {
        set_mode(&dir.join("state.json"), 0o644);
    }
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn pair(answer: &Value) -> (&Value, &Value) {
    let Value::Array(items) = answer else {
        panic!("oracle answer is not a pair");
    };
    (&items[0], &items[1])
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn positive_count(counts: &Value, key: &str) -> bool {
    matches!(counts.get(key), Some(Value::Integer(lexeme)) if lexeme != "0")
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn absorb(seen: &mut Seen, answer: &Value) {
    let (summary, source) = pair(answer);
    let state = text_of(source.get("state").unwrap());
    let detail = text_of(source.get("detail").unwrap());
    let age_null = matches!(source.get("ageSeconds"), Some(Value::Null));
    match state {
        "unavailable" => {
            seen.unavailable = true;
            seen.detail_unavailable |=
                detail == "Durable Canary ledger unavailable; scheduler status unknown";
            seen.age_null_unavailable |= age_null;
        }
        "error" => {
            seen.error = true;
            seen.detail_error |=
                detail == "Canary ledger invalid or unreadable; scheduler status unknown";
        }
        "recorded" => {
            seen.recorded = true;
            let enabled_detail = detail.starts_with("Durable ledger enabled;");
            let disabled_detail = detail.starts_with("Durable ledger disabled;");
            seen.detail_enabled |= enabled_detail;
            seen.detail_disabled |= disabled_detail;
            seen.recorded_age_null |= age_null;
            seen.recorded_age_some |= matches!(
                source.get("ageSeconds"),
                Some(Value::Float(_) | Value::Integer(_))
            );
            if detail.contains("0 recorded events, 0 outstanding") {
                seen.empty_enabled |= enabled_detail;
                seen.empty_disabled |= disabled_detail;
            }
        }
        _ => {}
    }
    if matches!(summary.get("enabled"), Some(Value::Null))
        && matches!(summary.get("stateCounts"), Some(Value::Null))
        && matches!(summary.get("outstanding"), Some(Value::Null))
        && matches!(
            summary.get("latestRecordedTransitionAgeSeconds"),
            Some(Value::Null)
        )
    {
        seen.summary_cleared = true;
        seen.counts_null = true;
        seen.outstanding_null = true;
    }
    if state == "recorded" {
        match summary.get("enabled") {
            Some(Value::Bool(true)) => seen.enabled_true = true,
            Some(Value::Bool(false)) => seen.enabled_false = true,
            _ => {}
        }
        if let Some(counts) = summary.get("stateCounts") {
            seen.counts_ready |= positive_count(counts, "READY");
            seen.counts_claimed |= positive_count(counts, "CLAIMED");
            seen.counts_sent |= positive_count(counts, "SENT");
            seen.counts_received |= positive_count(counts, "RECEIVED");
            seen.counts_verified |= positive_count(counts, "VERIFIED");
            seen.counts_held |= positive_count(counts, "HELD");
        }
        match summary.get("outstanding") {
            Some(Value::Integer(lexeme)) if lexeme == "0" => seen.outstanding_zero = true,
            Some(Value::Integer(_)) => seen.outstanding_some = true,
            _ => {}
        }
    }
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn note_held(seen: &mut Seen, answer: &Value, blocks: bool) {
    let (summary, source) = pair(answer);
    if text_of(source.get("state").unwrap()) != "recorded" {
        return;
    }
    let held = positive_count(summary.get("stateCounts").unwrap(), "HELD");
    let outstanding = summary.get("outstanding");
    if blocks && held && matches!(outstanding, Some(Value::Integer(lexeme)) if lexeme != "0") {
        seen.held_blocking = true;
    }
    if !blocks && held && matches!(outstanding, Some(Value::Integer(lexeme)) if lexeme == "0") {
        seen.held_clear = true;
    }
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn need(ok: bool, name: &str) {
    if !ok {
        panic!("missing outcome: {name}");
    }
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn assert_rejected(seen: &Seen) {
    need(seen.unavailable, "source.state unavailable");
    need(
        seen.detail_unavailable,
        "detail Durable Canary ledger unavailable; scheduler status unknown",
    );
    need(seen.age_null_unavailable, "ageSeconds None on unavailable");
    need(seen.error, "source.state error");
    need(
        seen.detail_error,
        "detail Canary ledger invalid or unreadable; scheduler status unknown",
    );
    need(
        seen.summary_cleared,
        "summary enabled/stateCounts/outstanding/age all None",
    );
    need(seen.counts_null, "stateCounts None");
    need(seen.outstanding_null, "outstanding None");
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn assert_recorded(seen: &Seen) {
    need(seen.recorded, "source.state recorded");
    need(seen.detail_enabled, "detail Durable ledger enabled");
    need(seen.detail_disabled, "detail Durable ledger disabled");
    need(seen.enabled_true, "summary.enabled true");
    need(seen.enabled_false, "summary.enabled false");
    need(seen.empty_enabled, "empty ledger enabled");
    need(seen.empty_disabled, "empty ledger disabled");
    need(seen.counts_ready, "stateCounts READY populated");
    need(seen.counts_claimed, "stateCounts CLAIMED populated");
    need(seen.counts_sent, "stateCounts SENT populated");
    need(seen.counts_received, "stateCounts RECEIVED populated");
    need(seen.counts_verified, "stateCounts VERIFIED populated");
    need(seen.counts_held, "stateCounts HELD populated");
    need(seen.outstanding_zero, "outstanding 0");
    need(seen.outstanding_some, "outstanding non-zero");
    need(seen.held_blocking, "HELD heldBlocksTarget true outstanding");
    need(seen.held_clear, "HELD heldBlocksTarget false outstanding 0");
    need(
        seen.recorded_age_null,
        "latestRecordedTransitionAgeSeconds None on recorded ledger",
    );
    need(
        seen.recorded_age_some,
        "latestRecordedTransitionAgeSeconds number",
    );
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn expect_source(answer: &Value, state: &str) {
    assert_eq!(text_of(pair(answer).1.get("state").unwrap()), state);
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn expect_age_null(answer: &Value, is_null: bool) {
    let null = matches!(
        pair(answer).0.get("latestRecordedTransitionAgeSeconds"),
        Some(Value::Null)
    );
    assert_eq!(null, is_null);
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn py_digest(oracle: &mut Oracle, value: &Value) -> String {
    let case = Value::object(vec![
        ("op", Value::string("digest")),
        ("value", value.clone()),
    ]);
    match &oracle.ask(&case) {
        Value::String(text) => text.as_str().unwrap().to_owned(),
        other => panic!("digest answer is not a string: {other:?}"),
    }
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn without_integrity(state: &Value) -> Value {
    let mut projected = state.clone();
    if let Value::Object(items) = &mut projected {
        items.retain(|(key, _)| key.as_str() != Some("integrityHash"));
    }
    projected
}

// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn plant_ready(dir: &Path, created: i128) {
    store_events(
        dir,
        true,
        Value::object(vec![("note", Value::string("café"))]),
        one_event("e", event_with("e", "READY", created, None, None)),
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn directory_and_file_access() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let mut seen = Seen::default();
    let absent = oracle.home.join("absent");
    absorb(&mut seen, &check(&mut oracle, &absent, NOW, uid));
    let wide = fresh_dir(&oracle.home, &mut n);
    set_mode(&wide, 0o755);
    absorb(&mut seen, &check(&mut oracle, &wide, NOW, uid));
    let real = fresh_dir(&oracle.home, &mut n);
    store_events(
        &real,
        true,
        Value::object(vec![]),
        one_event("e", event_with("e", "READY", 1000, None, None)),
    );
    let link = oracle.home.join(format!("sym{n}"));
    n += 1;
    symlink(&real, &link).unwrap();
    absorb(&mut seen, &check(&mut oracle, &link, NOW, uid));
    let missing = fresh_dir(&oracle.home, &mut n);
    absorb(&mut seen, &check(&mut oracle, &missing, NOW, uid));
    let loose = fresh_dir(&oracle.home, &mut n);
    store_events(&loose, true, Value::object(vec![]), Value::object(vec![]));
    set_mode(&loose.join("state.json"), 0o644);
    absorb(&mut seen, &check(&mut oracle, &loose, NOW, uid));
    assert_rejected(&seen);
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn schema_rejections() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let mut seen = Seen::default();
    for body in ["not-json", "[]", "null", "0", "\"ledger\""] {
        let dir = fresh_dir(&oracle.home, &mut n);
        write_text(&dir, body, 0o600);
        absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    }
    for body in [
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd","extra":1}"#,
        r#"{"schema":1.0,"config":{},"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":true,"config":{},"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":2,"config":{},"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":1,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":"yes","events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":[],"configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":true,"events":[],"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":"cfg","configHash":"ab","enabled":true,"events":{},"integrityHash":"cd"}"#,
        r#"{"schema":1,"config":{},"configHash":"ab","enabled":true,"events":null,"integrityHash":"cd"}"#,
    ] {
        let dir = fresh_dir(&oracle.home, &mut n);
        write_text(&dir, body, 0o600);
        absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    }
    let bad_config = fresh_dir(&oracle.home, &mut n);
    let mut state = seal(Value::object(vec![]), true, Value::object(vec![]));
    corrupt(&mut state, "configHash");
    write_state(&bad_config, &state);
    absorb(&mut seen, &check(&mut oracle, &bad_config, NOW, uid));
    let bad_integrity = fresh_dir(&oracle.home, &mut n);
    let mut state = seal(
        Value::object(vec![("k", Value::integer(1))]),
        false,
        Value::object(vec![]),
    );
    corrupt(&mut state, "integrityHash");
    write_state(&bad_integrity, &state);
    absorb(&mut seen, &check(&mut oracle, &bad_integrity, NOW, uid));
    need(seen.error, "source.state error");
    need(
        seen.detail_error,
        "detail Canary ledger invalid or unreadable; scheduler status unknown",
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn event_rejections() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let mut seen = Seen::default();
    let created = [
        ("zero", Value::integer(0)),
        ("negative", Value::integer(-3)),
        ("bool", Value::Bool(true)),
        ("float", Value::Float(1.5)),
    ];
    for (id, stamp) in created {
        let dir = fresh_dir(&oracle.home, &mut n);
        let event = Value::object(vec![
            ("eventId", Value::string(id)),
            ("state", Value::string("READY")),
            ("createdAt", stamp),
        ]);
        store_events(&dir, true, Value::object(vec![]), one_event(id, event));
        absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    }
    let missing_stamp = fresh_dir(&oracle.home, &mut n);
    store_events(
        &missing_stamp,
        true,
        Value::object(vec![]),
        one_event(
            "e",
            Value::object(vec![
                ("eventId", Value::string("e")),
                ("state", Value::string("READY")),
            ]),
        ),
    );
    absorb(&mut seen, &check(&mut oracle, &missing_stamp, NOW, uid));
    let missing_claim = fresh_dir(&oracle.home, &mut n);
    store_events(
        &missing_claim,
        true,
        Value::object(vec![]),
        one_event("e", event_with("e", "CLAIMED", 1000, None, None)),
    );
    absorb(&mut seen, &check(&mut oracle, &missing_claim, NOW, uid));
    let missing_held = fresh_dir(&oracle.home, &mut n);
    let mut held = event_with("e", "HELD", 1000, None, None);
    held.set("heldBlocksTarget", Value::Bool(true));
    store_events(
        &missing_held,
        true,
        Value::object(vec![]),
        one_event("e", held),
    );
    absorb(&mut seen, &check(&mut oracle, &missing_held, NOW, uid));
    let bad_blocks = fresh_dir(&oracle.home, &mut n);
    let mut held = event_with("e", "HELD", 1000, None, None);
    held.set("heldAt", Value::integer(1010));
    held.set("heldBlocksTarget", Value::integer(1));
    store_events(
        &bad_blocks,
        true,
        Value::object(vec![]),
        one_event("e", held),
    );
    absorb(&mut seen, &check(&mut oracle, &bad_blocks, NOW, uid));
    let mismatch = fresh_dir(&oracle.home, &mut n);
    store_events(
        &mismatch,
        true,
        Value::object(vec![]),
        one_event("e", event_with("other", "READY", 1000, None, None)),
    );
    absorb(&mut seen, &check(&mut oracle, &mismatch, NOW, uid));
    let not_object = fresh_dir(&oracle.home, &mut n);
    store_events(
        &not_object,
        true,
        Value::object(vec![]),
        one_event("e", Value::Array(vec![Value::integer(1)])),
    );
    absorb(&mut seen, &check(&mut oracle, &not_object, NOW, uid));
    let unknown = fresh_dir(&oracle.home, &mut n);
    store_events(
        &unknown,
        true,
        Value::object(vec![]),
        one_event("e", event_with("e", "DONE", 1000, None, None)),
    );
    absorb(&mut seen, &check(&mut oracle, &unknown, NOW, uid));
    need(seen.error, "source.state error");
    need(
        seen.detail_error,
        "detail Canary ledger invalid or unreadable; scheduler status unknown",
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn valid_ledgers() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let mut seen = Seen::default();
    for enabled in [true, false] {
        let dir = fresh_dir(&oracle.home, &mut n);
        store_events(&dir, enabled, Value::object(vec![]), Value::object(vec![]));
        absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    }
    let mut combined = Value::object(vec![]);
    for (index, phase) in PHASES.iter().enumerate() {
        let created = 900 + index as i128;
        let claim =
            matches!(*phase, "CLAIMED" | "SENT" | "RECEIVED" | "VERIFIED").then_some(created + 1);
        let held = (*phase == "HELD").then_some((created + 2, true));
        let id = format!("id{index}");
        let event = event_with(&id, phase, created, claim, held);
        combined.set(id.as_str(), event);
    }
    combined.set(
        "held-open",
        event_with("held-open", "HELD", 910, None, Some((912, true))),
    );
    combined.set(
        "held-done",
        event_with("held-done", "HELD", 920, None, Some((922, false))),
    );
    let dir = fresh_dir(&oracle.home, &mut n);
    store_events(&dir, true, Value::object(vec![]), combined);
    absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    for (phase, blocks) in [
        ("READY", false),
        ("CLAIMED", false),
        ("SENT", false),
        ("RECEIVED", false),
        ("VERIFIED", false),
        ("HELD", true),
        ("HELD", false),
    ] {
        let claim = matches!(phase, "CLAIMED" | "SENT" | "RECEIVED" | "VERIFIED").then_some(1010);
        let held = (phase == "HELD").then_some((1020, blocks));
        let dir = fresh_dir(&oracle.home, &mut n);
        store_events(
            &dir,
            true,
            Value::object(vec![]),
            one_event("e", event_with("e", phase, 1000, claim, held)),
        );
        let answer = check(&mut oracle, &dir, NOW, uid);
        if phase == "HELD" {
            note_held(&mut seen, &answer, blocks);
        }
        absorb(&mut seen, &answer);
    }
    for created in [1025_i128, 1026, 10_000_000_000] {
        let dir = fresh_dir(&oracle.home, &mut n);
        store_events(
            &dir,
            true,
            Value::object(vec![]),
            one_event("e", event_with("e", "READY", created, None, None)),
        );
        absorb(&mut seen, &check(&mut oracle, &dir, NOW, uid));
    }
    let wide = fresh_dir(&oracle.home, &mut n);
    let mut event = Value::object(vec![
        ("eventId", Value::string("e")),
        ("state", Value::string("READY")),
        ("createdAt", Value::Integer("9".repeat(40))),
    ]);
    event.set("note", Value::string("kept"));
    store_events(&wide, false, Value::object(vec![]), one_event("e", event));
    absorb(&mut seen, &check(&mut oracle, &wide, NOW, uid));
    let unicode = fresh_dir(&oracle.home, &mut n);
    store_events(
        &unicode,
        true,
        Value::object(vec![("note", Value::string("café雪"))]),
        Value::object(vec![]),
    );
    absorb(&mut seen, &check(&mut oracle, &unicode, NOW, uid));
    let floated = fresh_dir(&oracle.home, &mut n);
    store_events(
        &floated,
        true,
        Value::object(vec![("ratio", Value::Float(1.5))]),
        Value::object(vec![]),
    );
    absorb(&mut seen, &check(&mut oracle, &floated, NOW, uid));
    assert_recorded(&seen);
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn directory_owner_offset() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let dir = fresh_dir(&oracle.home, &mut n);
    plant_ready(&dir, 1000);
    let shifted = check_offset(&mut oracle, &dir, NOW, uid, 1);
    expect_source(&shifted, "error");
    assert_ne!(text_of(pair(&shifted).1.get("state").unwrap()), "recorded");
    let same = check_offset(&mut oracle, &dir, NOW, uid, 0);
    expect_source(&same, "recorded");
    let bare = fresh_dir(&oracle.home, &mut n);
    let bare_same = check_offset(&mut oracle, &bare, NOW, uid, 0);
    expect_source(&bare_same, "unavailable");
    let bare_shifted = check_offset(&mut oracle, &bare, NOW, uid, 1);
    expect_source(&bare_shifted, "error");
    assert_ne!(
        json::dumps(&bare_same, json::DUMPS_COMPACT),
        json::dumps(&bare_shifted, json::DUMPS_COMPACT)
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn directory_group_and_other_bits() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    for bits in [0o710_u32, 0o750, 0o701] {
        let dir = fresh_dir(&oracle.home, &mut n);
        plant_ready(&dir, 1000);
        set_mode(&dir, bits);
        let answer = check(&mut oracle, &dir, NOW, uid);
        if bits == 0o710 {
            expect_source(&answer, "error");
            assert_ne!(text_of(pair(&answer).1.get("state").unwrap()), "recorded");
        }
    }
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn key_set_with_recomputed_hashes() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let config = Value::object(vec![("note", Value::string("café"))]);
    let config_hash = py_digest(&mut oracle, &config);
    let mut extra = Value::object(vec![
        ("schema", Value::integer(1)),
        ("config", config.clone()),
        ("configHash", Value::string(config_hash.as_str())),
        ("enabled", Value::Bool(true)),
        ("events", Value::object(vec![])),
        ("extra", Value::integer(1)),
    ]);
    let integrity = py_digest(&mut oracle, &extra);
    extra.set("integrityHash", Value::string(integrity.as_str()));
    let extra_dir = fresh_dir(&oracle.home, &mut n);
    write_state(&extra_dir, &extra);
    let extra_answer = check(&mut oracle, &extra_dir, NOW, uid);
    expect_source(&extra_answer, "error");
    assert_ne!(
        text_of(pair(&extra_answer).1.get("state").unwrap()),
        "recorded"
    );
    let mut missing = Value::object(vec![
        ("schema", Value::integer(1)),
        ("config", config),
        ("configHash", Value::string(config_hash.as_str())),
        ("events", Value::object(vec![])),
    ]);
    let integrity = py_digest(&mut oracle, &missing);
    missing.set("integrityHash", Value::string(integrity.as_str()));
    let missing_dir = fresh_dir(&oracle.home, &mut n);
    write_state(&missing_dir, &missing);
    let missing_answer = check(&mut oracle, &missing_dir, NOW, uid);
    expect_source(&missing_answer, "error");
    assert_ne!(
        text_of(pair(&missing_answer).1.get("state").unwrap()),
        "recorded"
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn future_bound_integer_and_half() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    for now in [500.0_f64, 999.0, 500.5, 999.5] {
        let bound = (now + 1.0).floor() as i128;
        for delta in [-1_i128, 0, 1] {
            let stamp = bound + delta;
            let dir = fresh_dir(&oracle.home, &mut n);
            plant_ready(&dir, stamp);
            let answer = check(&mut oracle, &dir, now, uid);
            expect_source(&answer, "recorded");
            let within = (stamp as f64) <= now + 1.0;
            let not_future = (stamp as f64) <= now;
            expect_age_null(&answer, !(within && not_future));
            if delta == 0 {
                expect_age_null(&answer, stamp as f64 > now);
            }
            if delta == 1 {
                expect_age_null(&answer, true);
            }
        }
    }
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn isolated_hash_mismatches() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let valid = seal(
        Value::object(vec![("note", Value::string("café"))]),
        true,
        Value::object(vec![]),
    );
    let twin = fresh_dir(&oracle.home, &mut n);
    write_state(&twin, &valid);
    expect_source(&check(&mut oracle, &twin, NOW, uid), "recorded");
    let mut bad_config = valid.clone();
    bad_config.set("configHash", Value::string("ab".repeat(32).as_str()));
    let integrity = py_digest(&mut oracle, &without_integrity(&bad_config));
    bad_config.set("integrityHash", Value::string(integrity.as_str()));
    let config_dir = fresh_dir(&oracle.home, &mut n);
    write_state(&config_dir, &bad_config);
    let config_answer = check(&mut oracle, &config_dir, NOW, uid);
    expect_source(&config_answer, "error");
    assert_ne!(
        text_of(pair(&config_answer).1.get("state").unwrap()),
        "recorded"
    );
    let twin = fresh_dir(&oracle.home, &mut n);
    write_state(&twin, &valid);
    expect_source(&check(&mut oracle, &twin, NOW, uid), "recorded");
    let mut bad_integrity = valid;
    bad_integrity.set("integrityHash", Value::string("cd".repeat(32).as_str()));
    let integrity_dir = fresh_dir(&oracle.home, &mut n);
    write_state(&integrity_dir, &bad_integrity);
    let integrity_answer = check(&mut oracle, &integrity_dir, NOW, uid);
    expect_source(&integrity_answer, "error");
    assert_ne!(
        text_of(pair(&integrity_answer).1.get("state").unwrap()),
        "recorded"
    );
}

#[test]
// telemetry.py: def _canary(now: float) -> tuple[dict[str, Any], dict[str, Any]]
fn fuzz_ledgers() {
    let (mut oracle, uid) = open();
    let mut n = 0u32;
    let (mut rng, count) = corpus(64);
    let nows = [0.5, 1.5, 1024.125, 1700000000.5, -3.25];
    for _ in 0..count {
        let dir = fresh_dir(&oracle.home, &mut n);
        fuzz_one(&mut rng, &dir);
        check(&mut oracle, &dir, *rng.choice(&nows), uid);
    }
}
