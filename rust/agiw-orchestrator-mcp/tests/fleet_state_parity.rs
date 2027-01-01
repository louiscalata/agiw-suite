mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::fleet_state as fleet;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::time::{SystemTime, UNIX_EPOCH};
use Value::{Array, Bool, Float, Null};

const ORACLE: &str = r#"
import json, pathlib, sys
root = pathlib.Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root))
import fleet_state as fleet
assert pathlib.Path(fleet.__file__).resolve() == root / 'fleet_state.py'

for line in sys.stdin:
    kind, args = json.loads(line)
    try:
        answer = getattr(fleet, kind)(*args)
    except (ValueError, TypeError, OverflowError, OSError) as exc:
        answer = {"raised": type(exc).__name__.upper(), "message": str(exc)}
    print(json.dumps(answer, sort_keys=True, separators=(",", ":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
    fn add(&mut self, kind: &str, args: Vec<Value>, result: Result<Value, fleet::FleetError>) {
        let case = Array(vec![Value::string(kind), Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        let answer = result.unwrap_or_else(|error| {
            Value::object(vec![
                ("raised", Value::string(error.code)),
                ("message", Value::string(error.message)),
            ])
        });
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
        if self.answers.len() == 512 {
            std::mem::take(self).compare();
        }
    }

    // fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
    fn build(&mut self, snapshot: Value, inference: Value, now: Value) {
        let answer = fleet::build_fleet_state(&snapshot, &inference, &now);
        self.add("build_fleet_state", vec![snapshot, inference, now], answer);
    }

    // fleet_state.py: def _clock(row, now, default)
    fn clock(&mut self, row: Value, now: f64, default: f64) {
        let result = fleet::clock(&row, now, default)
            .map(|(clock, state)| Array(vec![clock, Value::string(state)]));
        self.add("_clock", vec![row, Float(now), Float(default)], result);
    }

    // fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
    fn compare(self) {
        if self.answers.is_empty() {
            return;
        }
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn parse(raw: &str) -> Value {
    match json::loads(raw, json::LOADS) {
        Parsed::Value(v) => v,
        _ => panic!("fixture {raw:?}"),
    }
}

const EPOCH: &str = "1970-01-01T00:00:00Z";

// fleet_state.py: def _stamp(value)
fn timestamp(rng: &mut XorShift64Star) -> Value {
    match rng.below(12) {
        0 => Null,
        1 => Value::string(soup(rng, 5)),
        2 => Value::string(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}{}",
            rng.below(10000),
            rng.below(14),
            rng.below(33),
            rng.below(26),
            rng.below(62),
            rng.below(62),
            rng.below(1_000_000_000),
            rng.choice(&["Z", "+00:00", "-08", "+0130", "-00:00:00.125", ""])
        )),
        3 => Value::string(format!(
            "19700101💡0000{:02},{:06}+00",
            rng.below(45),
            rng.below(1_000_000)
        )),
        _ => Value::string(rng.choice(&[
            EPOCH,
            EPOCH,
            "1970-01-01T00:00:02Z",
            "1970-01-01T00:00:02.000001Z",
            "1969-12-31T23:59:59.5Z",
            "1970-01-01T00:00:30Z",
            "1970-01-01T01:00+01:00",
            "1969-12-31T23:59:20Z",
            "1970-01-01T00:00:00",
            "bad",
        ])),
    }
}

// fleet_state.py: def _clock(row, now, default)
fn timed(rng: &mut XorShift64Star) -> Value {
    let mut row = Value::object(vec![("observedAt", timestamp(rng))]);
    if rng.below(4) == 0 {
        row.set("expiresAt", timestamp(rng));
    }
    for key in ["freshForSeconds", "probeIntervalSeconds"] {
        if rng.below(3) == 0 {
            row.set(
                key,
                parse(rng.choice(&[
                    "null", "true", "0", "-1", "3", "0.25", "30.0", "1e-7", "NaN", "Infinity",
                    r#""12""#,
                ])),
            );
        }
    }
    row
}

#[test]
// fleet_state.py: def _stamp(value)
fn stamp_colon_after_seconds_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for suffix in [
        ":",
        ":5",
        ":Z",
        ":5Z",
        ":123456Z",
        ":5+01:00",
        "+00:00:00:123456",
        ".5Z",
        ",5-01:00",
    ] {
        let input = Value::string(format!("2026-01-01T00:00:00{suffix}"));
        let result = fleet::stamp(&input).map_or(Null, Float);
        cases.add("_stamp", vec![input], Ok(result));
    }
    cases.compare();
}

#[test]
// fleet_state.py: def _clock(row, now, default)
fn clock_nan_default_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for raw in [
        "{}",
        r#"{"observedAt":"1970-01-01T00Z","expiresAt":"1970-01-01T00Z"}"#,
        r#"{"observedAt":"1970-01-01T00Z","freshForSeconds":3}"#,
        r#"{"observedAt":"1970-01-01T00Z","probeIntervalSeconds":1.5}"#,
        r#"{"observedAt":"1970-01-01T00Z"}"#,
    ] {
        cases.clock(parse(raw), 0.0, f64::NAN);
    }
    cases.compare();
}

#[test]
// fleet_state.py: def _clock(row, now, default)
fn clock_infinite_default_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for observed in [EPOCH, "0001-01-01T00:00+01:00"] {
        let mut row = Value::object(vec![("observedAt", Value::string(observed))]);
        for interval in [
            Value::integer(0),
            Value::integer(-1),
            Value::Integer(format!("1{}", "0".repeat(309))),
            Value::Integer(format!("1{}", "0".repeat(308))),
            Float(1e308),
        ] {
            row.set("probeIntervalSeconds", interval);
            cases.clock(row.clone(), 0.0, f64::INFINITY);
            cases.clock(row.clone(), 0.0, f64::NEG_INFINITY);
        }
    }
    cases.compare();
}

#[test]
// fleet_state.py: def _clock(row, now, default)
fn producer_clocks_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for raw in [
        "",
        EPOCH,
        "1970-01-01T00:00:00",
        "1970-01-01",
        "19700101T00Z",
        "1970-W01-4T00Z",
        "1970-01-01T00:00:00.125-00:00:00.25",
        "1970-01-01T00:00:00.123456789+00:30",
        "2024-02-29 12:34:56+05:30",
        "2023-02-29T00Z",
        "1970-01-01T24:00Z",
        "9999-12-31T23:59:59.999999Z",
        "0001-01-01T00:00+23:59",
        "9999-W52-7T00Z",
        "1969-12-31T23:59:59.999999Z",
        "2000-01-01🐈01:02:03,4-0200",
    ] {
        let stamp = Value::string(raw);
        cases.add(
            "_stamp",
            vec![stamp.clone()],
            Ok(fleet::stamp(&stamp).map_or(Null, Float)),
        );
    }
    for _ in 0..count {
        let input = timestamp(&mut rng);
        let result = fleet::stamp(&input).map_or(Null, Float);
        cases.add("_stamp", vec![input], Ok(result));
    }
    for raw in [
        "{}",
        r#"{"observedAt":42,"ageSeconds":1,"expiresAt":"1970-01-01T00:00:05Z"}"#,
        r#"{"observedAt":"1970-01-01T00Z"}"#,
        r#"{"observedAt":"1970-01-01T00Z","freshForSeconds":false,"probeIntervalSeconds":1.5}"#,
        r#"{"observedAt":"1970-01-01T00Z","expiresAt":"1969-12-31T23:59:59Z"}"#,
        r#"{"observedAt":"1970-01-01T00Z","expiresAt":"1970-01-01T00Z"}"#,
        r#"{"observedAt":"9999-12-31T23:59:59Z"}"#,
        r#"{"observedAt":"0001-01-01T00:00+01:00"}"#,
        r#"{"observedAt":"1970-01-01T00Z","probeIntervalSeconds":1e308}"#,
    ] {
        for now in [-2.000001, -2.0, -0.0, 0.0, 3.0, 3.000001, 30.0, 30.000001] {
            cases.clock(parse(raw), now, 3.0);
        }
    }
    cases.clock(
        Value::object(vec![
            ("observedAt", Value::string(EPOCH)),
            (
                "probeIntervalSeconds",
                Value::Integer(format!("1{}", "0".repeat(308))),
            ),
        ]),
        0.0,
        3.0,
    );
    for _ in 0..count {
        let row = timed(&mut rng);
        cases.clock(row, rng.below(45) as f64 - 5.5, *rng.choice(&[3.0, 30.0]));
    }
    cases.compare();
}

#[test]
// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn shared_fixture_and_errors_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let fixture = parse(include_str!("../../../test_support/fleet-state.json"));
    let snapshot = fixture.get("snapshot").expect("fixture snapshot");
    let now = fixture.get("now").expect("fixture time");
    let projected = fleet::build_fleet_state(snapshot, &Null, now).expect("fixture projection");
    assert_eq!(
        json::dumps(&projected, json::DUMPS_COMPACT_SORTED),
        json::dumps(
            fixture.get("fleetState").expect("shared fleet"),
            json::DUMPS_COMPACT_SORTED
        )
    );
    cases.build(snapshot.clone(), Null, now.clone());
    for delta in [-10.0, 0.0, 2.0, 2.000001, 5.0, 30.0, 60.0] {
        let Float(t) = now else {
            panic!("fixture seconds")
        };
        cases.build(snapshot.clone(), Bool(false), Float(t + delta));
        cases.build(snapshot.clone(), parse("{}"), Float(t + delta));
    }
    for invalid in [
        "true",
        "false",
        "[]",
        "{}",
        r#""1""#,
        "NaN",
        "Infinity",
        "-Infinity",
        "-62135596801",
        "9467023432780799",
        "-9467147767219201",
        "-67768040609740800",
        "-67768040609740801",
        "67767976233532799",
        "67767976233532800",
        "67768036191676799",
        "67768036191676800",
        "253402300800",
        "1e17",
        "1e300",
        "9223372036854775808",
        "-9223372036854775808",
    ] {
        cases.build(Null, Null, parse(invalid));
    }
    cases.build(Null, Null, Value::Integer("9".repeat(1000)));
    for raw in [
        "null",
        "false",
        "[]",
        "{}",
        r#"{"machines":1}"#,
        r#"{"sources":true}"#,
        r#"{"inference":{"nodes":1.5}}"#,
        r#"{"machines":[null,"x",42,{},{"platform":"windows","id":[1]}]}"#,
        r#"{"machines":[{"id":"mac","host":{}}]}"#,
        r#"{"machines":[{"id":"mac"}],"models":[{"host":[]}]}"#,
        r#"{"inference":{"nodes":[{"id":"l","observedAt":"1970-01-01T00Z","reason":{}}]}}"#,
        r#"{"inference":{"nodes":[{"id":"l","observedAt":"1970-01-01T00Z","reason":[],"health":"ok","modelId":"x"}]}}"#,
        r#"{"host":"windows","machines":"skip","sources":{"key":{}},"inference":[1]}"#,
    ] {
        cases.build(parse(raw), Null, Float(0.0));
    }
    let wall = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after epoch")
            .as_secs_f64()
    };
    let before = wall();
    let live = fleet::build_fleet_state(&Null, &Null, &Null).expect("wall clock");
    let after = wall();
    let seconds =
        fleet::stamp(live.get("observedAt").expect("wall clock stamp")).expect("timestamp");
    assert!((before - 0.000001..=after + 0.000001).contains(&seconds));
    cases.add(
        "build_fleet_state",
        vec![Null, Null, Float(seconds)],
        Ok(live),
    );
    cases.compare();
}

// fleet_state.py: def _build_lane_facts(nodes, now)
fn lane(rng: &mut XorShift64Star) -> Value {
    let mut node = timed(rng);
    node.set(
        "id",
        Value::string(rng.choice(&["a", "b", "c", "d", "e", ""])),
    );
    node.set(
        "machine",
        Value::string(rng.choice(&["pc", "mac", "rack", "other", "orphan"])),
    );
    node.set(
        "role",
        Value::string(rng.choice(&["llama", "endpoint", "lane", "client"])),
    );
    node.set(
        "reason",
        Value::string(rng.choice(&[
            "stale",
            "not_configured",
            "failed",
            "timeout",
            "tunnel_down",
            "no_models",
            "identity_unknown",
            "",
            "model_not_loaded",
            "model_unreported",
            "unavailable",
            "refused",
            "unknown",
        ])),
    );
    node.set("label", Value::string(soup(rng, 5)));
    node.set(
        "health",
        Value::string(rng.choice(&["ok", "degraded", "down", "not_measured"])),
    );
    node.set(
        "modelId",
        rng.choice(&[Value::string("m"), Null, Value::string(""), Bool(true)])
            .clone(),
    );
    if rng.below(3) == 0 {
        node.set("observationSource", Value::string("registry"));
    }
    if rng.below(6) == 0 {
        node.set("endpointAnswered", Bool(true));
    }
    node
}

// fleet_state.py: def _build_registry(status, document, now)
fn document(rng: &mut XorShift64Star, nodes: Vec<Value>) -> Value {
    let mut doc = Value::object(vec![
        ("nodes", Array(nodes)),
        ("observedAt", timestamp(rng)),
    ]);
    let status = match rng.below(7) {
        0 => Bool(false),
        1 => parse(r#"{"state":"invalid"}"#),
        2 => parse("{}"),
        3 | 4 => {
            let mut status = timed(rng);
            status.set("state", Value::string("configured"));
            status
        }
        _ => Null,
    };
    doc.set("remoteMachines", status);
    doc
}

#[test]
// fleet_state.py: def _build_lane_facts(nodes, now)
fn endpoint_evidence_and_coverage_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let node = parse(
        r#"{"id":"lane","machine":"pc","health":"ok","modelId":"demo","observedAt":"1970-01-01T00:00:00Z","expiresAt":"1970-01-01\ud80000:00:01Z"}"#,
    );
    cases.clock(node.clone(), 2.0, 30.0);
    let lanes = fleet::build_lane_facts(&[&node], 2.0).expect("valid lane");
    cases.add(
        "_build_lane_facts",
        vec![Array(vec![node.clone()]), Float(2.0)],
        Ok(Array(lanes)),
    );
    cases.build(
        Null,
        Value::object(vec![("nodes", Array(vec![node]))]),
        Float(2.0),
    );
    for reason in [
        "refused",
        "timeout",
        "unavailable",
        "upstream_error",
        "tunnel_down",
        "load_state_unreported",
        "identity_unknown",
        "multiple_loaded",
        "model_unreported",
        "model_id_too_long",
        "models_unreadable",
        "model_not_loaded",
        "no_models",
        "new_failure",
        "not_configured",
        "stale",
        "",
    ] {
        let mut node = parse(
            r#"{"id":"lane","machine":"mac","label":["α",true],"observedAt":"1970-01-01T00Z","reasonCode":"fallback"}"#,
        );
        node.set("reason", Value::string(reason));
        for status in [
            "null",
            r#"{"state":"configured"}"#,
            r#"{"state":"invalid"}"#,
        ] {
            let doc = Value::object(vec![
                ("nodes", Array(vec![node.clone()])),
                ("observedAt", Value::string(EPOCH)),
                ("remoteMachines", parse(status)),
            ]);
            cases.build(Null, doc, Float(0.0));
        }
    }
    for _ in 0..count {
        let mut nodes: Vec<_> = (0..rng.below(9)).map(|_| lane(&mut rng)).collect();
        let now = *rng.choice(&[
            -2.000001, -2.0, 0.0, 0.5, 3.0, 3.000001, 3.5, 30.0, 30.000001,
        ]);
        let lanes =
            fleet::build_lane_facts(&nodes.iter().collect::<Vec<_>>(), now).expect("valid nodes");
        cases.add(
            "_coverage",
            vec![Array(lanes.clone())],
            Ok(fleet::coverage(&lanes)),
        );
        cases.add(
            "_build_lane_facts",
            vec![Array(nodes.clone()), Float(now)],
            Ok(Array(lanes)),
        );
        nodes.push(Null);
        let doc = document(&mut rng, nodes);
        let status = doc.get("remoteMachines").expect("status");
        let registry = fleet::build_registry(status, &doc, now).map(|r| r.unwrap_or(Null));
        cases.add(
            "_build_registry",
            vec![status.clone(), doc.clone(), Float(now)],
            registry,
        );
        cases.build(Null, doc, Float(now));
    }
    cases.compare();
}

// fleet_state.py: def _report_metadata(row, sources)
fn attribution(rng: &mut XorShift64Star, row: &mut Value) {
    if rng.below(3) == 0 {
        let key = rng.choice(&["attributedMachineId", "registryMachineId", "machineId"]);
        row.set(
            key,
            Value::string(rng.choice(&["rack", "other", "mac", "missing", ""])),
        );
    }
    if rng.below(5) == 0 {
        row.set(
            "legacy",
            rng.choice(&[Bool(true), Value::integer(1)]).clone(),
        );
    }
}

// fleet_state.py: def _merge_root_rows(snapshot, rows, roots, metadata, local_id, legacy_peer_id)
fn peer(rng: &mut XorShift64Star) -> Value {
    let mut row = timed(rng);
    row.set(
        "platform",
        Value::string(rng.choice(&["windows", "windows", "windows", "mac", "macos"])),
    );
    row.set(
        "id",
        Value::string(rng.choice(&[
            "pc",
            "windows",
            "peer",
            "spare",
            "other",
            "rack",
            "",
            "legacy-pc",
        ])),
    );
    row.set("host", Value::string(rng.choice(&["peer", "spare", "pc"])));
    row.set(
        "label",
        Value::string(rng.choice(&["Configured PC", "duplicate", ""])),
    );
    row.set(
        "sourceId",
        Value::string(rng.choice(&["s1", "s2", "s3", "legacy-pc"])),
    );
    row.set(
        "state",
        Value::string(rng.choice(&["up", "down", "unknown"])),
    );
    row.set(
        "modelsComplete",
        rng.choice(&[Bool(true), Bool(false), Value::integer(1)])
            .clone(),
    );
    row.set(
        "reasonCode",
        Value::string(rng.choice(&["stale", "not_observed", "observed", ""])),
    );
    match rng.below(9) {
        0 => row.set("observationSource", Value::string("registry")),
        1 => row.set("inventoryScope", Value::string("configured-lanes")),
        2 => row.set("trust", Value::string("local")),
        3 => row.set("role", Value::string("this-machine")),
        4 => row.set("source", Value::string("local")),
        5 => row.set("source", Value::string("legacy-pc")),
        _ => {
            let mut source = parse("{}");
            attribution(rng, &mut source);
            row.set("source", source);
        }
    }
    attribution(rng, &mut row);
    row
}

#[test]
// fleet_state.py: def _prepare_reports(snapshot, rows, roots)
fn peer_attribution_and_legacy_joins_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let (mut rng, count) = corpus();
    let rack = parse(
        r#"{"id":"rack","role":"machine","replaces":"legacy-pc","label":"Configured PC","observationSource":"registry"}"#,
    );
    let other = parse(r#"{"id":"other","role":"machine"}"#);
    for raw in [
        r#"{"machines":[{"id":"pc","platform":"windows"}]}"#,
        r#"{"host":"pc","machines":[{"id":"pc","platform":"windows"}]}"#,
        r#"{"machines":[{"id":"pc","platform":"windows","trust":null}]}"#,
        r#"{"machines":[{"id":"peer","platform":"windows","observedAt":"1970-01-01T00Z","state":"up"},{"id":"peer","platform":"windows","state":"down","observedAt":"1969-12-31T23:59Z"}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows"},{"id":"b","platform":"windows"}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows"},{"id":"b","platform":"windows","sourceId":"s"}],"sources":[{"id":"s","legacy":true}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows","source":{"machineId":"other"}}],"sources":[{"node":"a","machineId":"rack"}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows","host":"peer"}],"sources":[{"node":"a","machineId":"rack"},{"host":"peer","registryMachineId":"other"}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows","sourceId":1}],"sources":[{"id":true,"machineId":"other"}]}"#,
        r#"{"machines":[{"id":"a","observationSource":"registry","label":"A"},{"id":"b","machineId":"a","label":"B"}]}"#,
        r#"{"machines":[{"id":"a","platform":"windows","machineId":"missing","legacy":true}]}"#,
    ] {
        cases.build(
            parse(raw),
            Value::object(vec![("nodes", Array(vec![rack.clone(), other.clone()]))]),
            Float(0.0),
        );
    }
    for _ in 0..count {
        let mut nodes = vec![rack.clone(), other.clone()];
        match rng.below(5) {
            0 => nodes[1].set("replaces", Value::string("legacy-pc")),
            1 => nodes.push(parse(r#"{"id":"rack","role":"machine","label":"last"}"#)),
            2 => nodes.clear(),
            _ => (),
        }
        for _ in 0..rng.below(5) {
            nodes.push(lane(&mut rng));
        }
        let sources: Vec<_> = (0..rng.below(5))
            .map(|_| {
                let mut s = Value::object(vec![
                    (
                        "node",
                        Value::string(rng.choice(&["peer", "pc", "spare", "other"])),
                    ),
                    ("id", Value::string(rng.choice(&["s1", "s2", "legacy-pc"]))),
                    (
                        "host",
                        Value::string(rng.choice(&["peer", "spare", "other"])),
                    ),
                ]);
                attribution(&mut rng, &mut s);
                s
            })
            .collect();
        let mut rows: Vec<_> = (0..=rng.below(5)).map(|_| peer(&mut rng)).collect();
        let info = fleet::report_metadata(&rows[0], &sources.iter().collect::<Vec<_>>());
        cases.add(
            "_report_metadata",
            vec![rows[0].clone(), Array(sources.clone())],
            Ok(Array(vec![
                info.declared.map_or(Null, Value::string),
                Bool(info.has_attribution),
                Bool(info.marked),
            ])),
        );
        cases.add(
            "_identity_only",
            vec![rows[0].clone()],
            Ok(Bool(fleet::identity_only(&rows[0]))),
        );
        rows.push(Bool(false));
        let mut snapshot = Value::object(vec![
            ("host", Value::string(rng.choice(&["mac", "pc", "windows"]))),
            ("machines", Array(rows)),
            ("sources", Array(sources)),
        ]);
        let mut doc = document(&mut rng, nodes);
        if rng.below(2) == 0 {
            snapshot.set("inference", doc);
            doc = Null;
        }
        cases.build(snapshot, doc, Float(*rng.choice(&[0.0, 3.5, 30.0, 60.0])));
    }
    cases.compare();
}

#[test]
fn slot_expiry_matches_python() {
    let mut cases = Cases::default();
    let snapshot = parse(
        r#"{"host":"mac","machines":[{"host":"pc","platform":"windows","state":"up","trust":"authenticated","observedAt":"1970-01-01T00:16:40Z","slotObservedUnix":996,"loadedCount":1,"busyCount":0,"modelsComplete":true}]}"#,
    );
    for now in [1011., 1012.] {
        cases.build(snapshot.clone(), Null, Float(now));
    }
    cases.compare();
}

#[test]
// fleet_state.py: def _build_machine_facts(snapshot, roots, lanes, by_id, peer_reports, local_id, now)
fn inventory_and_activity_totals_match_python() {
    python_version::require_python();
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    let local = parse(
        r#"{"id":"observer","trust":"local","platform":"macos","host":"self","state":"up","observedAt":"1970-01-01T00Z","modelsComplete":true,"loadedCount":1,"busyCount":0}"#,
    );
    let remote = parse(
        r#"{"id":"other","state":"up","observedAt":"1970-01-01T00Z","modelsComplete":true,"loadedCount":2,"busyCount":1}"#,
    );
    for models in [
        "null",
        "[]",
        "{}",
        r#"[{"host":"mac","loaded":false}]"#,
        r#"[{"host":"mac","loaded":true},{"host":"mac","loaded":true}]"#,
        r#"[{"host":"self","loaded":1}]"#,
        r#"[{"host":"observer","loaded":true,"inventoryComplete":false}]"#,
        r#"[{"host":"alias","loaded":true},{"host":"other","loaded":null}]"#,
    ] {
        for flags in [
            "{}",
            r#"{"activityKnown":false}"#,
            r#"{"inventoryComplete":false}"#,
            r#"{"inventoryComplete":0,"activityKnown":0}"#,
        ] {
            let mut snapshot = parse(flags);
            snapshot.set("host", Value::string("alias"));
            snapshot.set("models", parse(models));
            snapshot.set("machines", Array(vec![local.clone(), remote.clone()]));
            cases.build(snapshot, Null, Float(0.0));
        }
    }
    for raw in [
        "0",
        "1",
        "-1",
        "null",
        "true",
        "false",
        "1.0",
        r#""2""#,
        &"9".repeat(100),
    ] {
        for field in ["busyCount", "loadedCount", "modelsComplete"] {
            let mut row = local.clone();
            row.set(field, parse(raw));
            cases.build(
                Value::object(vec![("machines", Array(vec![row, remote.clone()]))]),
                Null,
                Float(0.0),
            );
        }
    }
    for _ in 0..count {
        let mut row = local.clone();
        row.set(
            "platform",
            Value::string(rng.choice(&["windows", "mac", "macos", "other"])),
        );
        let mut other = remote.clone();
        for machine in [&mut row, &mut other] {
            for key in ["loadedCount", "busyCount"] {
                let value = if rng.below(6) == 0 {
                    parse(rng.choice(&["-1", "true", "1.0", "null"]))
                } else {
                    Value::integer(rng.below(5) as i128)
                };
                machine.set(key, value);
            }
            match rng.below(10) {
                0 => machine.set("state", Value::string("down")),
                1 => machine.set("modelsComplete", Bool(false)),
                2 => machine.set("reasonCode", Value::string("stale")),
                3 => machine.set("inventoryScope", Value::string("configured-lanes")),
                _ => (),
            }
        }
        let models = (0..rng.below(5))
            .map(|_| {
                Value::object(vec![
                    (
                        "host",
                        Value::string(
                            rng.choice(&["mac", "pc", "windows", "observer", "self", "other"]),
                        ),
                    ),
                    (
                        "loaded",
                        parse(rng.choice(&["true", "true", "false", "null", "1"])),
                    ),
                    ("inventoryComplete", Bool(rng.below(5) != 0)),
                ])
            })
            .collect();
        let mut snapshot = Value::object(vec![
            ("machines", Array(vec![row, other])),
            ("inventoryComplete", Bool(rng.below(6) != 0)),
            ("activityKnown", Bool(rng.below(4) != 0)),
        ]);
        if rng.below(3) != 0 {
            snapshot.set("models", Array(models));
        }
        let doc = if rng.below(4) == 0 {
            document(&mut rng, Vec::new())
        } else {
            Null
        };
        cases.build(
            snapshot,
            doc,
            Float(*rng.choice(&[0.0, 0.0, 1.0, 3.0, 3.000001])),
        );
    }
    cases.compare();
}

#[test]
// fleet_state.py: def build_fleet_state(snapshot, inference=None, now=None)
fn surrogate_machine_and_lane_identities() {
    let (mut rng, count) = corpus();
    let mut cases = Cases::default();
    for i in 0..count + 2 {
        let mut id = json::PyStr::from("machine");
        id.push_codepoint(match i {
            0 => 0xd800,
            1 => 0xdcff,
            _ => 0xd800 + rng.below(2048) as u32,
        });
        let peer = Value::string(id.clone() + "-peer");
        let local = Value::string(id.clone() + "-local");
        let machine = Value::string(&id);
        let mut report = Value::object(vec![("id", peer), ("platform", Value::string("windows"))]);
        if i % 2 == 0 {
            report.set("attributedMachineId", machine.clone());
        }
        let metadata = fleet::report_metadata(&report, &[]);
        cases.add(
            "_report_metadata",
            vec![report.clone(), Array(vec![])],
            Ok(Array(vec![
                metadata.declared.map_or(Null, Value::string),
                Bool(metadata.has_attribution),
                Bool(metadata.marked),
            ])),
        );
        let snapshot = Value::object(vec![(
            "machines",
            Array(vec![
                Value::object(vec![("id", local), ("trust", Value::string("local"))]),
                report,
            ]),
        )]);
        let mut first = Value::object(vec![
            ("id", Value::string(id.clone() + "-lane")),
            ("machine", machine.clone()),
            ("label", machine.clone()),
        ]);
        let second = first.clone();
        first.set("id", Value::string(id.clone() + "-other"));
        first.set("modelId", Value::string(&id));
        first.set("health", Value::string("ok"));
        first.set("observedAt", Value::string(EPOCH));
        let root = Value::object(vec![
            ("id", machine),
            ("role", Value::string("machine")),
            ("replaces", Value::string("legacy-pc")),
        ]);
        let mut nodes = vec![first, second.clone(), second];
        if i % 3 != 0 {
            nodes.insert(0, root);
        }
        cases.build(
            snapshot,
            Value::object(vec![("nodes", Array(nodes))]),
            Float(1.0),
        );
    }
    cases.compare();
}
