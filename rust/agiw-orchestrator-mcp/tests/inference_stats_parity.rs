mod fuzz_support;
mod leaf_oracle;
mod python_version;

use agiw_orchestrator_mcp::inference_stats::{self as stats, StatsError};
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use agiw_orchestrator_mcp::machine_state::utc_iso;
use fuzz_support::{soup, XorShift64Star};
use Value::{Array, Bool, Float, Null};

const ORACLE: &str = r#"
import json, pathlib, sys
root = pathlib.Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root))
import inference_stats as s
assert pathlib.Path(s.__file__).resolve() == root / "inference_stats.py"

names = dict(modelId="model_id", observedAt="observed_at",
             promptTokensPerSecond="prompt_tokens_per_second",
             generationTokensPerSecond="generation_tokens_per_second",
             latencyMs="latency_ms", queueDepth="queue_depth", slotsBusy="slots_busy",
             slotsTotal="slots_total", contextUsed="context_used", contextLimit="context_limit",
             vramUsedMiB="vram_used_mib", vramTotalMiB="vram_total_mib")

def run(kind, args):
    if kind == "make_node":
        return s.make_node(**{names.get(k,k): v for k,v in args[0].items()})
    if kind == "machine_node":
        machine, label, children, stamp, vram, reason = args
        return s.machine_node(machine, label, children, observed_at=stamp, vram=vram, reason=reason)
    return getattr(s, kind)(*args)

for line in sys.stdin:
    kind, args = json.loads(line)
    try:
        result = {"ok": run(kind, args)}
    except (ValueError, TypeError, AttributeError, KeyError, OverflowError) as exc:
        result = {"error": type(exc).__name__.upper(), "args": exc.args}
    if kind in ("expire_map", "apply_rates"):
        result["after"] = args[0]
    print(json.dumps(result, sort_keys=True, separators=(",",":")))
"#;

#[derive(Default)]
struct Cases {
    input: String,
    answers: Vec<String>,
}

impl Cases {
    // inference_stats.py: def public_map(document)
    fn add(&mut self, kind: &str, args: Vec<Value>, result: Result<Value, StatsError>) {
        self.record(kind, args, result, None);
    }

    // inference_stats.py: def expire_map(document, now)
    fn record(
        &mut self,
        kind: &str,
        args: Vec<Value>,
        result: Result<Value, StatsError>,
        after: Option<Value>,
    ) {
        let case = Array(vec![Value::string(kind), Array(args)]);
        self.input
            .push_str(&json::dumps(&case, json::DUMPS_COMPACT));
        self.input.push('\n');
        let mut answer = match result {
            Ok(value) => Value::object(vec![("ok", value)]),
            Err(error) => {
                let name = error.code();
                let detail = match error {
                    StatsError::ValueError(message)
                    | StatsError::TypeError(message)
                    | StatsError::AttributeError(message) => message.into(),
                    StatsError::UnexpectedKeyword(message) => message,
                    StatsError::KeyError(key) => key.into(),
                    StatsError::OverflowError => "int too large to convert to float".into(),
                };
                Value::object(vec![
                    ("error", Value::string(name)),
                    ("args", Array(vec![Value::string(detail)])),
                ])
            }
        };
        if let Some(value) = after {
            answer.set("after", value);
        }
        self.answers
            .push(json::dumps(&answer, json::DUMPS_COMPACT_SORTED));
    }

    // inference_stats.py: def public_map(document)
    fn compare(self) {
        leaf_oracle::compare(ORACLE, &self.input, self.answers);
    }
}

// inference_stats.py: def public_map(document)
fn corpus() -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// inference_stats.py: def public_map(document)
fn parse(text: &str) -> Value {
    match json::loads(text, json::LOADS) {
        Parsed::Value(value) => value,
        _ => panic!("fixture {text:?}"),
    }
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn lane(id: &str, machine: &str, role: &str) -> Value {
    Value::object(vec![
        ("id", Value::string(id)),
        ("machine", Value::string(machine)),
        ("role", Value::string(role)),
        ("health", Value::string("ok")),
        ("label", Value::string("Model 😀")),
    ])
}

// inference_stats.py: def public_map(document)
fn document(nodes: Vec<Value>, edges: Vec<Value>) -> Value {
    Value::object(vec![
        ("schema", Value::string(stats::MAP_SCHEMA)),
        ("nodes", Array(nodes)),
        ("edges", Array(edges)),
    ])
}

// inference_stats.py: def public_map(document)
fn public(cases: &mut Cases, doc: Value) {
    let answer = stats::public_map(&doc).unwrap_or(Null);
    cases.add("public_map", vec![doc], Ok(answer));
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn check_node(cases: &mut Cases, node: Value) {
    cases.add("make_node", vec![node.clone()], stats::make_node(&node));
    public(cases, document(vec![node], vec![]));
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, ...)
fn reading(rng: &mut XorShift64Star) -> Value {
    match rng.below(12) {
        0 => Value::integer(rng.next_u64() as i128),
        1 => Float(f64::from_bits(rng.next_u64())),
        2 => Value::Integer("9".repeat(400)),
        3 => Value::string(soup(rng, 5)),
        _ => parse(rng.choice(&[
            "null",
            "-0.0",
            "0",
            "1",
            "true",
            "false",
            "0.5",
            "-1",
            "[]",
            "{}",
            "NaN",
            "Infinity",
            "-Infinity",
            "1e308",
        ])),
    }
}

#[test]
// inference_stats.py: def _text(value, limit)
fn validation_matches_python() {
    python_version::require_python();
    let (mut rng, n) = corpus();
    let mut cases = Cases::default();
    let base = lane("lane", "pc", "llama");
    for raw in [
        "{}",
        r#"{"extra":true}"#,
        r#"{"x\ud800":true}"#,
        r#"{"id":"n","label":"x","role":"client"}"#,
        r#"{"id":"n","label":"x","role":"client","machine":"pc"}"#,
    ] {
        check_node(&mut cases, parse(raw));
    }
    for (name, limit) in [
        ("id", 80),
        ("machine", 32),
        ("label", 80),
        ("endpoint", 80),
        ("modelId", 1024),
        ("upstream", 200),
        ("reason", 64),
        ("observedAt", 40),
        ("detail", 240),
    ] {
        for value in [
            Null,
            Bool(true),
            Value::string(""),
            Value::string(" \t "),
            Value::string("bad\0text"),
            Value::string("😀".repeat(limit)),
            Value::string("é".repeat(limit + 1)),
        ] {
            cases.add(
                "_text",
                vec![value.clone(), Value::integer(limit as i128)],
                stats::text(&value, limit),
            );
            let mut node = base.clone();
            node.set(name, value);
            check_node(&mut cases, node);
        }
    }
    let fields = [
        "promptTokensPerSecond",
        "generationTokensPerSecond",
        "latencyMs",
        "queueDepth",
        "slotsBusy",
        "slotsTotal",
        "contextUsed",
        "contextLimit",
        "vramUsedMiB",
        "vramTotalMiB",
        "health",
        "role",
    ];
    for name in fields {
        for v in [
            "null",
            "0",
            "-0.0",
            "1.0",
            "1",
            "-1",
            "true",
            "NaN",
            "Infinity",
            "-Infinity",
            "{}",
            "[]",
        ] {
            let mut node = base.clone();
            node.set(name, parse(v));
            check_node(&mut cases, node);
        }
    }
    for (name, limit) in [("callers", 8), ("models", 16)] {
        for len in [0, 1, limit, limit + 1] {
            let mut node = base.clone();
            node.set(
                name,
                Array(vec![
                    parse(
                        r#"{"id":"i","upstream":"s","label":"l","ignored":true}"#
                    );
                    len
                ]),
            );
            check_node(&mut cases, node);
        }
    }
    for _ in 0..n {
        let value = reading(&mut rng);
        let mut node = base.clone();
        node.set(rng.choice(&fields), value.clone());
        if rng.below(3) == 0 {
            node.set("detail", Value::string(soup(&mut rng, 8)));
        }
        check_node(&mut cases, node);
        let limit = rng.below(40);
        let text = Value::string(soup(&mut rng, 8));
        cases.add(
            "_text",
            vec![text.clone(), Value::integer(limit as i128)],
            stats::text(&text, limit),
        );
        let items = match rng.below(6) {
            0 => value,
            1 => Array(vec![value]),
            2 => Array(vec![Value::object(vec![("id", value)])]),
            3 => Array(vec![Value::object(vec![
                ("label", value.clone()),
                ("upstream", value),
            ])]),
            _ => Array(vec![Value::object(vec![
                ("id", text),
                ("label", value.clone()),
                ("upstream", value),
            ])]),
        };
        cases.add("_models", vec![items.clone()], stats::models(&items));
        cases.add("_callers", vec![items.clone()], stats::callers(&items));
    }
    cases.compare();
}

#[test]
// inference_stats.py: def public_map(document)
fn projected_edge_limit() {
    python_version::require_python();
    let mut cases = Cases::default();
    let mut router = lane("pc:router", "pc", "router");
    let model = parse(r#"{"id":"m","upstream":"http://host:19196"}"#);
    router.set("models", Array(vec![model; 16]));
    let mut nodes = vec![router];
    for i in 1..=17 {
        let mut node = lane(&i.to_string(), "pc", "llama");
        node.set("endpoint", Value::string("host:19196"));
        nodes.push(node);
        if i >= 16 {
            public(&mut cases, document(nodes.clone(), vec![]));
        }
    }
    cases.compare();
}

#[test]
// inference_stats.py: def public_map(document)
fn public_map_matches_python() {
    python_version::require_python();
    let (mut rng, n) = corpus();
    let mut cases = Cases::default();
    let caller = parse(
        r#"{"id":"m:caller:\ud800","role":"client","machine":"pc","label":"a","health":"ok"}"#,
    );
    for nodes in [
        vec![caller.clone()],
        vec![lane("m", "pc", "machine"), caller],
    ] {
        cases.add(
            "edges_for",
            vec![Array(nodes.clone())],
            stats::edges_for(&nodes).map(Array),
        );
        public(&mut cases, document(nodes, vec![]));
    }
    let mut base = lane("pc", "pc", "machine");
    base.set("observationSource", Value::string("registry"));
    base.set("private", Value::string("omitted"));
    for raw in [
        "null",
        "[]",
        "{}",
        r#"{"schema":"other","nodes":[],"edges":[]}"#,
        r#"{"schema":"agiw.inference-map.v1","nodes":null,"edges":[]}"#,
        r#"{"schema":"agiw.inference-map.v1","nodes":[],"edges":{}}"#,
    ] {
        public(&mut cases, parse(raw));
    }
    for value in [Null, parse("{}"), parse(r#"{"id":"lane"}"#), Bool(false)] {
        public(&mut cases, document(vec![value], vec![]));
    }
    for (nodes, edges) in [(0, 0), (128, 256), (129, 0), (1, 257)] {
        public(
            &mut cases,
            document(vec![base.clone(); nodes], vec![Null; edges]),
        );
    }
    let fields = [
        "probeIntervalSeconds",
        "ageSeconds",
        "configuredEndpoint",
        "probeState",
        "probeStartedAt",
        "lastProbeAt",
        "lastSuccessAt",
        "lastSuccessModelId",
        "probeTimeoutSeconds",
        "inventoryScope",
        "replaces",
        "contextTokens",
        "thinking",
    ];
    for field in fields {
        for v in [
            Null,
            Float(-0.0),
            Value::integer(6),
            Float(6.0001),
            Bool(true),
            Value::string("legacy-pc"),
            Value::string("configured-lanes"),
            Value::string("unknown"),
            Value::string("a".repeat(81)),
            Value::string("é".repeat(1025)),
        ] {
            let mut node = base.clone();
            node.set(field, v);
            public(&mut cases, document(vec![node], vec![]));
        }
    }
    for _ in 0..n {
        let mut node = base.clone();
        if rng.below(4) == 0 {
            node.set("observationSource", Value::string("other"));
        }
        if rng.below(2) == 0 {
            node.set("role", Value::string("llama"));
        }
        for _ in 0..=rng.below(5) {
            let name = *rng.choice(&fields);
            let value = match rng.below(4) {
                0 => Value::string(rng.choice(&[
                    "on",
                    "off",
                    "unknown",
                    "configured-lanes",
                    "legacy-pc",
                ])),
                1 => Value::string(soup(&mut rng, 7)),
                2 => Float(rng.below(100) as f64 / 10.0),
                _ => reading(&mut rng),
            };
            node.set(name, value);
        }
        public(
            &mut cases,
            document(vec![node], vec![parse(r#"{"kind":"discard"}"#)]),
        );
    }
    cases.compare();
}

// inference_stats.py: def edges_for(nodes)
fn graph(cases: &mut Cases, mut nodes: Vec<Value>) {
    let original = nodes.clone();
    let extra = stats::client_nodes(&nodes);
    if let Ok(clients) = &extra {
        nodes.extend_from_slice(clients);
    }
    cases.add("client_nodes", vec![Array(original)], extra.map(Array));
    cases.add(
        "edges_for",
        vec![Array(nodes.clone())],
        stats::edges_for(&nodes).map(Array),
    );
    public(cases, document(nodes, vec![Null]));
}

#[test]
// inference_stats.py: def edges_for(nodes)
fn nan_parent_edges_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let nodes = vec![
        parse(r#"{"id":NaN,"role":"machine"}"#),
        parse(r#"{"id":"l","machine":NaN,"role":"llama"}"#),
    ];
    let result = stats::edges_for(&nodes).map(Array);
    cases.add("edges_for", vec![Array(nodes)], result);
    cases.compare();
}

#[test]
// inference_stats.py: def machine_node(machine, label, children, *, observed_at=None, vram=None, reason=None)
fn nan_child_reasons_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let child = parse(r#"{"health":"down","reason":NaN}"#);
    let children = vec![child.clone(), child];
    let machine = Value::string("pc");
    let label = Value::string("PC");
    let result = stats::machine_node(&machine, &label, &children, &Null, &Null, &Null);
    cases.add(
        "machine_node",
        vec![machine, label, Array(children), Null, Null, Null],
        result,
    );
    cases.compare();
}

#[test]
// inference_stats.py: def _url_port(url)
fn ports_and_graphs_match_python() {
    python_version::require_python();
    let (mut rng, n) = corpus();
    let mut cases = Cases::default();
    for url in [r#""http://host:15/\udcff""#, r#""http://\ud800:16""#] {
        let value = parse(url);
        let result = stats::url_port(&value).map(|p| p.map_or(Null, |n| Value::integer(n.into())));
        cases.add("_url_port", vec![value], result);
    }
    graph(
        &mut cases,
        vec![parse(
            r#"{"id":"m","machine":"pc","callers":[{"id":"\ud800"},{"id":"\\ud800"}]}"#,
        )],
    );
    let nodes = vec![
        parse(
            r#"{"id":"pc:router","role":"router","machine":"pc","models":[{"id":"z","upstream":"http://x\ud800:18/path"}]}"#,
        ),
        parse(r#"{"id":"pc:test","role":"llama","machine":"pc","endpoint":"x\ud800:18"}"#),
    ];
    cases.add(
        "edges_for",
        vec![Array(nodes.clone())],
        stats::edges_for(&nodes).map(Array),
    );
    for port in [
        "",
        "0",
        "1",
        "65535",
        "65536",
        "00001",
        " 2",
        "3\n",
        "+1",
        "-1",
        "0_2",
        "３٣",
        "²",
        "2#",
        "2]",
        "2?x",
        &"0".repeat(4301),
    ] {
        let url = Value::string(format!("http://[::1]:{port}/path"));
        cases.add(
            "_url_port",
            vec![url.clone()],
            stats::url_port(&url).map(|v| v.map_or(Null, |p| Value::integer(p.into()))),
        );
    }
    for invalid in [
        "null",
        "[]",
        "1",
        r#""abc""#,
        "{}",
        r#"{"id":[]}"#,
        r#"{"id":4,"role":"client"}"#,
        r#"{"id":"a","role":"client"}"#,
        r#"{"id":"t","role":"llama","callers":[{}]}"#,
        r#"{"id":"t","role":"llama","callers":true}"#,
    ] {
        graph(&mut cases, vec![parse(invalid)]);
    }
    let long_id = "x".repeat(80);
    for i in 0..=n {
        let port = if i == 0 { 123 } else { rng.below(65536) };
        let raw = match rng.below(8) {
            0 => soup(&mut rng, 4),
            1 => format!("{port}?q"),
            2 => format!("{port}]"),
            3 => format!("{port:06}"),
            _ => port.to_string(),
        };
        let host = rng.choice(&[
            "http://[::1]",
            "custom://user:p@host",
            "//h",
            "x://",
            "http://h:42/path",
            "https://h",
        ]);
        let url = if i == 0 {
            Value::string("http://host:00123/path")
        } else if rng.below(10) == 0 {
            reading(&mut rng)
        } else {
            Value::string(format!("{host}:{raw}/v1"))
        };
        cases.add(
            "_url_port",
            vec![url.clone()],
            stats::url_port(&url).map(|v| v.map_or(Null, |p| Value::integer(p.into()))),
        );
        let mut router = lane("pc:router", "pc", "router");
        router.set(
            "models",
            Array(vec![
                Value::object(vec![("id", Value::string("a")), ("upstream", url)]),
                Value::object(vec![
                    ("id", Value::string("alias")),
                    ("upstream", Value::string(format!("x://h:{port}"))),
                ]),
            ]),
        );
        let mut nodes = vec![lane("pc", "pc", "machine"), router];
        if i != 0 && rng.below(6) == 0 {
            nodes.push(lane("pc:router", "pc", "router"));
        }
        let width = if i == 0 { 3 } else { rng.below(6) };
        for j in 0..width {
            let mut node = lane(&format!("lane:{j}"), "pc", "llama");
            node.set("endpoint", Value::string(format!("h:{port}")));
            if j > 0 {
                node.set(
                    "upstream",
                    Value::string(rng.choice(&["h:123", "h:0123", "h:0", "missing", ":123"])),
                );
            }
            let id = if i == 0 {
                "editor"
            } else {
                *rng.choice(&["a", "nested:caller:x", "😀", "", "client", &long_id])
            };
            node.set(
                "callers",
                Array(vec![Value::object(vec![
                    ("id", Value::string(id)),
                    ("label", Null),
                ])]),
            );
            nodes.push(node);
        }
        graph(&mut cases, nodes);
    }
    cases.compare();
}

// inference_stats.py: def machine_node(machine, label, children, *, observed_at=None, vram=None, reason=None)
fn rollup(
    cases: &mut Cases,
    machine: &str,
    nodes: &[Value],
    vram: Value,
    reason: Value,
    rows: Value,
) {
    let machine = Value::string(machine);
    let label = Value::string("Host");
    let stamp = Value::string(utc_iso(&Float(1000.25)).expect("valid time"));
    for name in ["generationTokensPerSecond", "promptTokensPerSecond"] {
        cases.add(
            "_sum",
            vec![Array(nodes.to_vec()), machine.clone(), Value::string(name)],
            stats::sum(nodes, &machine, name),
        );
    }
    let result = stats::machine_node(&machine, &label, nodes, &stamp, &vram, &reason);
    cases.add(
        "machine_node",
        vec![machine, label, Array(nodes.to_vec()), stamp, vram, reason],
        result,
    );
    let mut after = rows.clone();
    let result = stats::apply_rates(&mut after, nodes);
    cases.record(
        "apply_rates",
        vec![rows, Array(nodes.to_vec())],
        result.map(|()| Null),
        Some(after),
    );
}

// inference_stats.py: def _sum(nodes, machine, key)
fn sum_for_machines(cases: &mut Cases, machine: &str, child: &str) {
    let machine = parse(machine);
    let rate = "promptTokensPerSecond";
    let nodes = vec![Value::object(vec![
        ("machine", parse(child)),
        (rate, Value::integer(5)),
    ])];
    let result = stats::sum(&nodes, &machine, rate);
    cases.add(
        "_sum",
        vec![Array(nodes), machine, Value::string(rate)],
        result,
    );
}

#[test]
// inference_stats.py: def _sum(nodes, machine, key)
fn machine_equality_in_sums_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for (machine, child) in [
        ("1", "1.0"),
        ("true", "1"),
        ("1.0", "true"),
        ("false", "-0.0"),
        ("9007199254740993", "9007199254740992.0"),
        (r#"{"a":1,"b":2}"#, r#"{"b":2,"a":1}"#),
        (r#"{"a":[1],"b":2}"#, r#"{"b":2.0,"a":[true]}"#),
        (r#"{"a":null}"#, r#"{"b":null}"#),
        ("[1,2]", "[2,1]"),
    ] {
        sum_for_machines(&mut cases, machine, child);
    }
    cases.compare();
}

#[test]
// inference_stats.py: def _sum(nodes, machine, key)
fn nan_machines_in_sums_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for machine in ["NaN", "[NaN]", r#"{"a":NaN}"#, r#"{"a":[NaN]}"#] {
        sum_for_machines(&mut cases, machine, machine);
    }
    for (machine, child) in [
        ("[NaN]", "[1.0]"),
        ("[1.0]", "[NaN]"),
        (r#"{"a":NaN}"#, r#"{"a":1.0}"#),
    ] {
        sum_for_machines(&mut cases, machine, child);
    }
    cases.compare();
}

#[test]
// inference_stats.py: def apply_rates(machines, nodes)
fn totals_and_local_rows_match_python() {
    python_version::require_python();
    let (mut rng, n) = corpus();
    let mut cases = Cases::default();
    let rows = parse(r#"[{"platform":"windows","state":"up"},{"platform":"mac","state":"up"}]"#);
    for raw in [
        "[]",
        "[null]",
        "[{}]",
        r#"[{"machine":"pc","health":"down","reason":[]}]"#,
        r#"[{"machine":"pc","health":"ok","generationTokensPerSecond":3},{"machine":"pc","health":"not_measured","role":"llama","reason":"timeout"}]"#,
    ] {
        let Array(nodes) = &parse(raw) else {
            panic!("array")
        };
        rollup(&mut cases, "pc", nodes, Null, Null, rows.clone());
    }
    for extra in [Null, Float(0.5), Value::integer(1), Float(f64::MAX)] {
        let mut nodes = vec![lane("x", "pc", "llama"); 3];
        nodes[0].set(
            "promptTokensPerSecond",
            Value::Integer(format!("1{}", "0".repeat(308))),
        );
        nodes[1] = nodes[0].clone();
        nodes[2].set("promptTokensPerSecond", extra);
        rollup(&mut cases, "pc", &nodes, Null, Null, rows.clone());
    }
    for _ in 0..n {
        let host = *rng.choice(&["pc", "mac", "registry:x"]);
        let mut nodes = Vec::new();
        for i in 0..rng.below(9) {
            let machine = if rng.below(4) == 0 { "mac" } else { host };
            let mut node = lane(
                &format!("n{i}"),
                machine,
                rng.choice(&[
                    "llama", "llama", "router", "machine", "client", "veritas", "lmstudio",
                ]),
            );
            node.set("health", Value::string(rng.choice(&stats::HEALTH)));
            node.set(
                "reason",
                parse(rng.choice(&["null", r#""timeout""#, r#""ok""#, r#""stale""#])),
            );
            node.set(
                "slotsBusy",
                parse(rng.choice(&["null", "true", "0", "1", "-1", "1.0"])),
            );
            for name in ["generationTokensPerSecond", "promptTokensPerSecond"] {
                let value = match rng.below(4) {
                    0 => Value::integer(rng.next_u64() as i128),
                    1 => Float(rng.below(2000) as f64 / 17.0),
                    2 => Null,
                    _ => reading(&mut rng),
                };
                node.set(name, value);
            }
            nodes.push(node);
        }
        let mut rows = vec![Null];
        for _ in 0..rng.below(8) {
            let mut row = Value::object(vec![
                (
                    "platform",
                    Value::string(rng.choice(&["windows", "mac", "macos", "linux"])),
                ),
                (
                    "state",
                    Value::string(rng.choice(&["up", "unknown", "down", "up"])),
                ),
                ("promptTokensPerSecond", Value::integer(17)),
            ]);
            for (k, v) in [
                ("role", "this-machine"),
                ("trust", "local"),
                ("source", "local"),
                ("host", "mac"),
            ] {
                if rng.below(5) == 0 {
                    row.set(k, Value::string(v));
                }
            }
            rows.push(row);
        }
        let vram = Value::object(vec![
            (
                "usedMiB",
                parse(rng.choice(&[
                    "2",
                    "-1",
                    "true",
                    "2.0",
                    "0",
                    "10",
                    "100000000000000000000000000000000000001",
                ])),
            ),
            (
                "totalMiB",
                parse(rng.choice(&[
                    "0",
                    "2",
                    "10",
                    "null",
                    "100000000000000000000000000000000000000",
                ])),
            ),
        ]);
        let reason = parse(rng.choice(&["null", "null", r#""custom""#]));
        rollup(
            &mut cases,
            host,
            &nodes,
            vram,
            reason,
            if rng.below(9) == 0 { Null } else { Array(rows) },
        );
    }
    cases.compare();
}

// inference_stats.py: def expire_map(document, now)
fn expire(cases: &mut Cases, doc: Value, now: Value) {
    let mut after = doc.clone();
    let result = stats::expire_map(&mut after, &now);
    cases.record(
        "expire_map",
        vec![doc, now],
        result.map(|()| Null),
        Some(after),
    );
}

// inference_stats.py: def expire_map(document, now)
fn snapshot(machine: &str, stamp: Value, registry: bool, interval: Value) -> Value {
    let mut root = lane(machine, machine, "machine");
    let mut child = lane("slow", machine, "llama");
    let mut fresh = lane("fast", machine, "llama");
    let mut client = lane("slow:caller:a", machine, "client");
    let mut router = lane("pc:router", machine, "router");
    for entry in [&mut fresh, &mut client, &mut router] {
        entry.set("observedAt", Value::string("1970-01-01T00:16:40Z"));
        entry.set("promptTokensPerSecond", Value::integer(4));
        entry.set("generationTokensPerSecond", Float(0.25));
    }
    router.set(
        "models",
        parse(r#"[{"id":"a","upstream":"http://host:42/v1"}]"#),
    );
    if registry {
        root.set("inventoryScope", Value::string("configured-lanes"));
        child.set("observationSource", Value::string("registry"));
        child.set("probeIntervalSeconds", interval);
    }
    child.set("observedAt", stamp);
    child.set("modelId", Value::string("a"));
    child.set("upstream", Value::string("host:42"));
    child.set("models", parse(r#"[{"id":"a"}]"#));
    child.set("detail", Value::string("detail"));
    child.set("callers", parse(r#"[{"id":"a"}]"#));
    child.set("ageSeconds", Value::integer(999));
    for name in [
        "promptTokensPerSecond",
        "generationTokensPerSecond",
        "latencyMs",
        "queueDepth",
        "slotsBusy",
        "slotsTotal",
        "contextUsed",
        "contextLimit",
        "vramUsedMiB",
        "vramTotalMiB",
    ] {
        child.set(name, Value::integer(3));
    }
    let nodes = vec![root, child, fresh, client, router];
    let mut edges = stats::edges_for(&nodes).expect("snapshot graph");
    edges.push(parse(r#"{"from":"slow","to":"fast","kind":"other"}"#));
    let mut doc = document(nodes, edges);
    doc.set("observedAt", Value::string("1970-01-01T00:16:40Z"));
    doc.set("tunnel", parse(r#"{"state":"ok"}"#));
    doc
}

#[test]
// inference_stats.py: def expire_map(document, now)
fn machine_equality_in_expiry_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let doc = parse(
        r#"{"observedAt":"1970-01-01T00:16:40Z","nodes":[
            {"role":"machine","machine":{"a":1,"b":2},"label":"Host"},
            {"role":"llama","machine":{"b":2,"a":1}}
        ]}"#,
    );
    expire(&mut cases, doc, Float(1000.0));
    cases.compare();
}

#[test]
// inference_stats.py: def expire_map(document, now)
fn nan_expired_ids_match_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    let doc = document(
        vec![parse(r#"{"id":NaN,"role":"llama"}"#)],
        vec![
            parse(r#"{"kind":"caller","from":NaN,"to":"x"}"#),
            parse(r#"{"kind":"upstream","from":"x","to":NaN}"#),
        ],
    );
    expire(&mut cases, doc, Float(1000.0));
    cases.compare();
}

#[test]
// inference_stats.py: def expire_map(document, now)
fn expiry_colon_after_seconds_matches_python() {
    python_version::require_python();
    let mut cases = Cases::default();
    for suffix in [":", ":5", ":Z", ":5Z", ":123456Z", "+00:00:00:123456"] {
        let stamp = Value::string(format!("2026-01-01T00:00:00{suffix}"));
        let mut doc = snapshot("mac", stamp.clone(), true, Float(1.5));
        doc.set("observedAt", stamp);
        expire(&mut cases, doc, Float(1_767_225_601.0));
    }
    cases.compare();
}

#[test]
// inference_stats.py: def expire_map(document, now)
fn expiry_and_rollups_match_python() {
    python_version::require_python();
    let (mut rng, n) = corpus();
    let mut cases = Cases::default();
    for raw in [
        "null",
        "true",
        "[]",
        "{}",
        r#"{"nodes":null,"edges":[]}"#,
        r#"{"nodes":[null]}"#,
        r#"{"nodes":[{"role":"machine"}]}"#,
        r#"{"nodes":[{"role":"machine","machine":"pc"}]}"#,
        r#"{"nodes":[{"id":[]}],"edges":[]}"#,
        r#"{"tunnel":true,"nodes":true}"#,
        r#"{"edges":null}"#,
        r#"{"edges":[{"kind":"caller","from":[]}]}"#,
        r#"{"nodes":[{"id":"a"}],"edges":[{"kind":"caller","from":"a","to":[]}]}"#,
        r#"{"nodes":[{"id":"a"},{"id":"b"}],"edges":[{"kind":"caller","from":"a","to":[]}]}"#,
        r#"{"nodes":[{}],"edges":[{"kind":"caller"}]}"#,
        r#"{"observedAt":"1970-01-01T00:16:40Z","nodes":[{"id":"p","observedAt":null,"observationSource":"registry","modelId":null,"health":"not_measured","reason":"pending","ageSeconds":1},{"id":"y","observationSource":"registry","observedAt":"1970-01-01T00:16:33Z","health":"ok"}]}"#,
    ] {
        expire(&mut cases, parse(raw), Float(1000.0));
    }
    for machine in ["pc", "mac", "worker"] {
        for registry in [true, false] {
            for delta in [
                -2.000001, -2.0, -0.5, 0.0, 3.0, 3.000001, 6.0, 6.000001, 8.0, 8.000001, 30.0,
                30.000001,
            ] {
                let doc = snapshot(
                    machine,
                    Value::string("1970-01-01T00:16:40Z"),
                    registry,
                    Value::integer(4),
                );
                expire(&mut cases, doc, Float(1000.0 + delta));
            }
        }
    }
    for stamp in [
        "1970-01-01T01:16:39.123456+01:00",
        "1969-12-31T23:16:40-01",
        "19700101T001640Z",
        "1970-W01-4T00:16:40Z",
        "1970-01-01 00:16:40",
        "1970-01-01",
        "1970-01-01T00:16:40,9999999Z",
        "bad",
        "",
    ] {
        let mut doc = snapshot("worker", Value::string(stamp), true, Value::integer(1));
        doc.set("observedAt", Value::string(stamp));
        expire(&mut cases, doc, Float(1000.0));
    }
    for now in [
        Null,
        Bool(false),
        Float(f64::NAN),
        Float(f64::NEG_INFINITY),
        Float(f64::INFINITY),
        Float(-0.0),
        Float(18_014_398_509_481_992.0),
    ] {
        let doc = snapshot(
            "pc",
            Value::string("1970-01-01T00:00:00Z"),
            true,
            Value::integer(9_007_199_254_740_995),
        );
        expire(&mut cases, doc, now.clone());
        let overflow = snapshot(
            "pc",
            Value::string("1970-01-01T00:00:00Z"),
            true,
            Float(1e308),
        );
        expire(&mut cases, overflow, now);
    }
    for _ in 0..n {
        let stamp = match rng.below(8) {
            0 => Null,
            1 => Value::string(soup(&mut rng, 6)),
            2 => reading(&mut rng),
            _ => Value::string(
                utc_iso(&Float(1003.0 - rng.below(35000) as f64 / 1000.0)).expect("time"),
            ),
        };
        let interval = if rng.below(2) == 0 {
            reading(&mut rng)
        } else {
            Float(rng.below(150) as f64 / 10.0)
        };
        let machine = *rng.choice(&["pc", "mac", "registry:pc"]);
        let mut doc = snapshot(machine, stamp, rng.below(2) == 0, interval);
        if rng.below(4) == 0 {
            doc.set("observedAt", reading(&mut rng));
        }
        let Array(nodes) = doc.get("nodes").expect("nodes") else {
            unreachable!()
        };
        let mut nodes = nodes.clone();
        nodes[1].set("health", Value::string(rng.choice(&stats::HEALTH)));
        if rng.below(3) == 0 {
            nodes[1].set("modelId", Null);
        }
        if rng.below(3) == 0 {
            nodes[0].set("inventoryScope", Value::string("configured-lanes"));
        }
        if rng.below(4) == 0 {
            nodes.swap(0, 2);
        }
        doc.set("nodes", Array(nodes));
        expire(&mut cases, doc, Float(1000.0));
    }
    cases.compare();
}
