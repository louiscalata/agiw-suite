mod fuzz_support;
mod python_version;

use agiw_orchestrator_mcp::inference_stats;
use agiw_orchestrator_mcp::json::{self, Parsed, Value};
use fuzz_support::{soup, XorShift64Star};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import inference_stats as m
for line in sys.stdin:
    c=json.loads(line)
    try:
        k=c['kind']
        if k=='url': a=m._url_port(c['url'])
        elif k=='node':
            kw=c['node']; a=m.make_node(**kw)
        elif k=='sum': a=m._sum(c['nodes'],c['machine'],c['key'])
        elif k=='edges': a=m.edges_for(c['nodes'])
        elif k=='rates': m.apply_rates(c['machines'],c['nodes']); a=c['machines']
        elif k=='clients': a=m.client_nodes(c['nodes'])
        elif k=='expire': m.expire_map(c['document'],c['now']); a=c['document']
        elif k=='machine': a=m.machine_node(c['machine'],c['label'],c['children'],observed_at=c['observed_at'],vram=c['vram'],reason=c['reason'])
        else: raise RuntimeError(k)
    except Exception as e: r={'error':type(e).__name__.upper()}
    else: r={'ok':a}
    print(json.dumps(r,separators=(',',':')))
"#;

// inference_stats.py: def _url_port(url)
fn oracle(cases: &[Value]) -> Vec<Value> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", ORACLE])
        .arg(root.to_str().expect("UTF-8 repository root"))
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3");
    let mut input = String::new();
    for c in cases {
        input.push_str(&json::dumps(c, json::DUMPS_COMPACT));
        input.push('\n');
    }
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("feed oracle");
    let out = child.wait_with_output().expect("oracle output");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .lines()
        .map(|line| match json::loads(line, json::LOADS) {
            Parsed::Value(v) => v,
            other => panic!("oracle JSON {other:?}"),
        })
        .collect()
}

// inference_stats.py: def _url_port(url)
fn compare(cases: &[Value], answers: &[Value]) {
    let expected = oracle(cases);
    assert_eq!(expected.len(), cases.len());
    for ((case, expected), actual) in cases.iter().zip(expected).zip(answers) {
        assert_eq!(
            json::dumps(actual, json::DUMPS_COMPACT),
            json::dumps(&expected, json::DUMPS_COMPACT),
            "case {}",
            json::dumps(case, json::DUMPS_COMPACT_SORTED)
        );
    }
}

#[test]
// inference_stats.py: def _url_port(url)
fn seeded_url_and_rollup_parity() {
    python_version::require_python();
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x1AFE_57A7, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(500, |s| s.parse().expect("cases"));
    let mut rng = XorShift64Star::new(seed);
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    for url in [
        "http://localhost:1234/v1",
        "http://[::1]:1234/x",
        "http://[::1]/",
        "http://host:0",
        "http://host:65535",
        "http://host:65536",
        "http://host:+1",
        "http://host:１２３",
        "relative",
        "x://host:00001",
        "x://host:01/path:9",
    ] {
        let value = Value::string(url);
        cases.push(Value::object(vec![
            ("kind", Value::string("url")),
            ("url", value.clone()),
        ]));
        answers.push(Value::object(vec![(
            "ok",
            inference_stats::url_port(Some(&value))
                .map_or(Value::Null, |p| Value::integer(p.into())),
        )]));
    }
    for _ in 0..count {
        let url = soup(&mut rng, 8);
        let v = Value::string(&url);
        cases.push(Value::object(vec![
            ("kind", Value::string("url")),
            ("url", v.clone()),
        ]));
        answers.push(Value::object(vec![(
            "ok",
            inference_stats::url_port(Some(&v)).map_or(Value::Null, |p| Value::integer(p.into())),
        )]));
        let rate = if rng.below(5) == 0 {
            Value::Null
        } else {
            Value::Float(rng.below(1000) as f64 / 7.0)
        };
        let busy = if rng.below(4) == 0 {
            Value::integer(1)
        } else {
            Value::Null
        };
        let node = Value::object(vec![
            ("machine", Value::string("pc")),
            ("role", Value::string("llama")),
            ("promptTokensPerSecond", rate.clone()),
            ("slotsBusy", busy.clone()),
            ("reason", Value::string("timeout")),
        ]);
        let nodes = Value::Array(vec![node]);
        cases.push(Value::object(vec![
            ("kind", Value::string("sum")),
            ("nodes", nodes.clone()),
            ("machine", Value::string("pc")),
            ("key", Value::string("promptTokensPerSecond")),
        ]));
        answers.push(Value::object(vec![(
            "ok",
            inference_stats::sum(
                match &nodes {
                    Value::Array(x) => x,
                    _ => unreachable!(),
                },
                "pc",
                "promptTokensPerSecond",
            ),
        )]));
    }
    compare(&cases, &answers);
}

#[test]
// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn node_validation_parity() {
    python_version::require_python();
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    for (id, role, rate) in [
        ("n", "llama", Value::Null),
        ("", "llama", Value::Null),
        ("n", "bad", Value::Null),
        ("n", "llama", Value::Float(-1.0)),
        ("n", "llama", Value::integer(5)),
    ] {
        let node = Value::object(vec![
            ("id", Value::string(id)),
            ("machine", Value::string("pc")),
            ("role", Value::string(role)),
            ("label", Value::string("node")),
            ("health", Value::string("ok")),
            ("promptTokensPerSecond", rate.clone()),
        ]);
        let mut kwargs = Value::object(vec![
            ("id", Value::string(id)),
            ("machine", Value::string("pc")),
            ("role", Value::string(role)),
            ("label", Value::string("node")),
            ("health", Value::string("ok")),
            ("prompt_tokens_per_second", rate),
        ]);
        kwargs.set(
            "prompt_tokens_per_second",
            kwargs
                .get("prompt_tokens_per_second")
                .cloned()
                .unwrap_or(Value::Null),
        );
        cases.push(Value::object(vec![
            ("kind", Value::string("node")),
            ("node", kwargs),
        ]));
        answers.push(match inference_stats::make_node(&node) {
            Ok(v) => Value::object(vec![("ok", v)]),
            Err(_) => Value::object(vec![("error", Value::string("VALUEERROR"))]),
        });
    }
    compare(&cases, &answers);
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn standard_node(id: Option<Value>, role: &str, health: &str) -> Value {
    let mut node = Value::object(vec![
        ("machine", Value::string("pc")),
        ("role", Value::string(role)),
        ("label", Value::string("sample")),
        ("health", Value::string(health)),
    ]);
    if let Some(id) = id {
        node.set("id", id);
    }
    node
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn success(value: Value) -> Value {
    Value::object(vec![("ok", value)])
}

// inference_stats.py: def make_node(*, id, machine, role, label, health, endpoint=None, model_id=None, upstream=None, reason=None, observed_at=None, prompt_tokens_per_second=None, generation_tokens_per_second=None, latency_ms=None, queue_depth=None, slots_busy=None, slots_total=None, context_used=None, context_limit=None, vram_used_mib=None, vram_total_mib=None, detail=None, models=None, callers=None)
fn python_error(name: &str) -> Value {
    Value::object(vec![("error", Value::string(name))])
}

#[test]
// inference_stats.py: def apply_rates(machines, nodes)
fn rates_and_sum_preserve_python_behavior() {
    python_version::require_python();
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    let rows = Value::Array(vec![
        Value::object(vec![
            ("platform", Value::string("mac")),
            ("state", Value::string("up")),
        ]),
        Value::object(vec![
            ("platform", Value::string("macos")),
            ("state", Value::string("up")),
        ]),
    ]);
    let rates = vec![Value::object(vec![
        ("machine", Value::string("mac")),
        ("role", Value::string("llama")),
        ("promptTokensPerSecond", Value::integer(7)),
        ("generationTokensPerSecond", Value::Float(-0.0)),
    ])];
    cases.push(Value::object(vec![
        ("kind", Value::string("rates")),
        ("machines", rows.clone()),
        ("nodes", Value::Array(rates.clone())),
    ]));
    let mut got = rows;
    inference_stats::apply_rates(&mut got, &rates);
    answers.push(success(got));
    let mut one_local = Value::Array(vec![
        Value::object(vec![
            ("platform", Value::string("mac")),
            ("state", Value::string("up")),
            ("trust", Value::string("local")),
        ]),
        Value::object(vec![
            ("platform", Value::string("macos")),
            ("state", Value::string("up")),
        ]),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("rates")),
        ("machines", one_local.clone()),
        ("nodes", Value::Array(rates.clone())),
    ]));
    inference_stats::apply_rates(&mut one_local, &rates);
    answers.push(success(one_local));
    for (left, right) in [
        (Value::integer(5), Value::integer(2)),
        (
            Value::Integer("9007199254740993".to_string()),
            Value::integer(2),
        ),
        (Value::Float(-0.0), Value::Null),
        (Value::integer(2), Value::Float(0.5)),
    ] {
        let first = Value::object(vec![
            ("machine", Value::string("pc")),
            ("role", Value::string("llama")),
            ("promptTokensPerSecond", left),
        ]);
        let mut nodes = vec![first];
        if !matches!(right, Value::Null) {
            let mut second = Value::object(vec![
                ("machine", Value::string("pc")),
                ("role", Value::string("llama")),
                ("promptTokensPerSecond", right),
            ]);
            second.set("slotsBusy", Value::Null);
            nodes.push(second);
        }
        cases.push(Value::object(vec![
            ("kind", Value::string("sum")),
            ("nodes", Value::Array(nodes.clone())),
            ("machine", Value::string("pc")),
            ("key", Value::string("promptTokensPerSecond")),
        ]));
        answers.push(success(inference_stats::sum(
            &nodes,
            "pc",
            "promptTokensPerSecond",
        )));
    }
    compare(&cases, &answers);
}

#[test]
// inference_stats.py: def client_nodes(nodes)
fn clients_and_edges_cover_validation_fallbacks() {
    python_version::require_python();
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    let long = "x".repeat(72);
    let parent = standard_node(Some(Value::string(&long)), "llama", "ok");
    let callers = Value::Array(vec![Value::object(vec![("id", Value::string("caller"))])]);
    let mut bad_parent = parent.clone();
    bad_parent.set("callers", callers.clone());
    cases.push(Value::object(vec![
        ("kind", Value::string("clients")),
        ("nodes", Value::Array(vec![bad_parent])),
    ]));
    answers.push(python_error("VALUEERROR"));

    let mut bad_label = standard_node(Some(Value::string("node")), "llama", "ok");
    let invalid_caller = Value::object(vec![
        ("id", Value::string("c")),
        ("label", Value::integer(3)),
    ]);
    bad_label.set("callers", Value::Array(vec![invalid_caller]));
    cases.push(Value::object(vec![
        ("kind", Value::string("clients")),
        ("nodes", Value::Array(vec![bad_label])),
    ]));
    answers.push(python_error("VALUEERROR"));

    let mut valid_parent = standard_node(Some(Value::string("p")), "llama", "ok");
    valid_parent.set("endpoint", Value::string("http://host:5001"));
    valid_parent.set(
        "callers",
        Value::Array(vec![Value::object(vec![
            ("id", Value::string("c")),
            ("label", Value::string("Client")),
        ])]),
    );
    cases.push(Value::object(vec![
        ("kind", Value::string("clients")),
        ("nodes", Value::Array(vec![valid_parent.clone()])),
    ]));
    answers.push(match inference_stats::client_nodes(&[valid_parent]) {
        Ok(nodes) => success(Value::Array(nodes)),
        Err(_) => python_error("VALUEERROR"),
    });

    let mut lone_client = standard_node(Some(Value::string("self")), "client", "ok");
    lone_client.set("machine", Value::string("self"));
    cases.push(Value::object(vec![
        ("kind", Value::string("edges")),
        ("nodes", Value::Array(vec![lone_client.clone()])),
    ]));
    answers.push(success(Value::Array(
        inference_stats::edges_for(&[lone_client]).unwrap(),
    )));

    let mut router = standard_node(Some(Value::string("pc:router")), "router", "ok");
    router.set("machine", Value::string("pc"));
    router.set(
        "models",
        Value::Array(vec![Value::object(vec![
            ("id", Value::string("m")),
            ("upstream", Value::string("http://host:5001")),
        ])]),
    );
    let mut llama = standard_node(Some(Value::string("lane")), "llama", "ok");
    llama.set("machine", Value::string("pc"));
    llama.set("upstream", Value::string(""));
    llama.set("endpoint", Value::string("http://host:5001"));
    let nodes = vec![router.clone(), llama.clone()];
    cases.push(Value::object(vec![
        ("kind", Value::string("edges")),
        ("nodes", Value::Array(nodes.clone())),
    ]));
    answers.push(match inference_stats::edges_for(&nodes) {
        Ok(edges) => success(Value::Array(edges)),
        Err(_) => python_error("TYPEERROR"),
    });

    let mut missing_model_id = router;
    missing_model_id.set(
        "models",
        Value::Array(vec![Value::object(vec![(
            "upstream",
            Value::string("http://host:5001"),
        )])]),
    );
    let missing_id_nodes = vec![missing_model_id, llama];
    cases.push(Value::object(vec![
        ("kind", Value::string("edges")),
        ("nodes", Value::Array(missing_id_nodes.clone())),
    ]));
    answers.push(match inference_stats::edges_for(&missing_id_nodes) {
        Ok(edges) => success(Value::Array(edges)),
        Err("model id") => python_error("KEYERROR"),
        Err(_) => python_error("TYPEERROR"),
    });

    let mut bad_models = standard_node(Some(Value::string("pc:router")), "router", "ok");
    bad_models.set("machine", Value::string("pc"));
    bad_models.set("models", Value::integer(1));
    cases.push(Value::object(vec![
        ("kind", Value::string("edges")),
        ("nodes", Value::Array(vec![bad_models])),
    ]));
    answers.push(
        match inference_stats::edges_for(match cases.last().unwrap().get("nodes") {
            Some(Value::Array(nodes)) => nodes,
            _ => unreachable!(),
        }) {
            Ok(edges) => success(Value::Array(edges)),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    let mut bad_callers = standard_node(Some(Value::string("p")), "llama", "ok");
    bad_callers.set("callers", Value::integer(1));
    cases.push(Value::object(vec![
        ("kind", Value::string("clients")),
        ("nodes", Value::Array(vec![bad_callers])),
    ]));
    answers.push(
        match inference_stats::client_nodes(match cases.last().unwrap().get("nodes") {
            Some(Value::Array(nodes)) => nodes,
            _ => unreachable!(),
        }) {
            Ok(nodes) => success(Value::Array(nodes)),
            Err(_) => python_error("TYPEERROR"),
        },
    );
    compare(&cases, &answers);
}

#[test]
// inference_stats.py: def expire_map(document, now)
fn expiry_and_rollup_regressions_match_python() {
    python_version::require_python();
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    let future = "2026-12-15T12:00:00+00:00";
    let mut pending = standard_node(Some(Value::string("pending")), "llama", "not_measured");
    pending.set("observationSource", Value::string("registry"));
    pending.set("probeState", Value::string("pending"));
    let document = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![pending])),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", document.clone()),
        ("now", Value::Float(1_797_000_000.0)),
    ]));
    let mut got = document;
    inference_stats::expire_map(&mut got, 1_797_000_000.0).unwrap();
    answers.push(success(got));

    let mut fallback_node = standard_node(Some(Value::string("fallback")), "llama", "ok");
    fallback_node.set("observedAt", Value::string(""));
    let fallback_doc = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![fallback_node])),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", fallback_doc.clone()),
        ("now", Value::Float(1_797_000_000.0)),
    ]));
    let mut got = fallback_doc;
    answers.push(
        match inference_stats::expire_map(&mut got, 1_797_000_000.0) {
            Ok(()) => success(got),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    let mut malformed_stamp = standard_node(Some(Value::string("malformed")), "llama", "ok");
    malformed_stamp.set("observedAt", Value::integer(12));
    let malformed_doc = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![malformed_stamp])),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", malformed_doc.clone()),
        ("now", Value::Float(1_797_000_000.0)),
    ]));
    let mut got = malformed_doc;
    answers.push(
        match inference_stats::expire_map(&mut got, 1_797_000_000.0) {
            Ok(()) => success(got),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    let mut machine = standard_node(Some(Value::string("pc")), "machine", "ok");
    machine.set("machine", Value::string("pc"));
    machine.set("observedAt", Value::string("bad but truthy timestamp"));
    let mut child = standard_node(Some(Value::string("lane")), "llama", "ok");
    child.set("observedAt", Value::string(future));
    let machine_doc = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![machine, child])),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", machine_doc.clone()),
        ("now", Value::Float(1_797_336_000.0)),
    ]));
    let mut got = machine_doc;
    answers.push(
        match inference_stats::expire_map(&mut got, 1_797_336_000.0) {
            Ok(()) => success(got),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    let mut missing_id_node = standard_node(None, "llama", "ok");
    missing_id_node.set("observedAt", Value::string(""));
    let missing_id_doc = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![missing_id_node])),
        (
            "edges",
            Value::Array(vec![Value::object(vec![
                ("kind", Value::string("caller")),
                ("to", Value::string("client")),
            ])]),
        ),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", missing_id_doc.clone()),
        ("now", Value::Float(1_797_000_000.0)),
    ]));
    let mut got = missing_id_doc;
    answers.push(
        match inference_stats::expire_map(&mut got, 1_797_000_000.0) {
            Ok(()) => success(got),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    let mut unhashable_node = standard_node(Some(Value::Array(vec![])), "llama", "ok");
    unhashable_node.set("observedAt", Value::string(""));
    let unhashable_doc = Value::object(vec![
        ("observedAt", Value::string(future)),
        ("nodes", Value::Array(vec![unhashable_node])),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("expire")),
        ("document", unhashable_doc.clone()),
        ("now", Value::Float(1_797_000_000.0)),
    ]));
    let mut got = unhashable_doc;
    answers.push(
        match inference_stats::expire_map(&mut got, 1_797_000_000.0) {
            Ok(()) => success(got),
            Err(_) => python_error("TYPEERROR"),
        },
    );

    for document in [
        Value::object(vec![("observedAt", Value::string(future))]),
        Value::object(vec![
            ("observedAt", Value::string(future)),
            ("nodes", Value::Null),
        ]),
        Value::object(vec![
            ("observedAt", Value::string(future)),
            ("edges", Value::integer(4)),
        ]),
    ] {
        cases.push(Value::object(vec![
            ("kind", Value::string("expire")),
            ("document", document.clone()),
            ("now", Value::Float(1_797_000_000.0)),
        ]));
        let mut got = document;
        answers.push(
            match inference_stats::expire_map(&mut got, 1_797_000_000.0) {
                Ok(()) => success(got),
                Err(_) => python_error("TYPEERROR"),
            },
        );
    }
    compare(&cases, &answers);
}

#[test]
// inference_stats.py: def machine_node(machine, label, children, *, observed_at=None, vram=None, reason=None)
fn exact_vram_and_node_error_precedence_match_python() {
    python_version::require_python();
    let mut cases = Vec::new();
    let mut answers = Vec::new();
    let children = Vec::new();
    let vram = Value::object(vec![
        ("usedMiB", Value::Integer("9007199254740993".to_string())),
        ("totalMiB", Value::Integer("9007199254740992".to_string())),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("machine")),
        ("machine", Value::string("pc")),
        ("label", Value::string("PC")),
        ("children", Value::Array(children.clone())),
        ("observed_at", Value::Null),
        ("vram", vram.clone()),
        ("reason", Value::Null),
    ]));
    answers.push(success(
        inference_stats::machine_node("pc", "PC", &children, None, Some(&vram), None).unwrap(),
    ));

    let mut kwargs = Value::object(vec![
        ("id", Value::string("node")),
        ("machine", Value::string("pc")),
        ("role", Value::string("bad")),
        ("label", Value::string("x")),
        ("health", Value::string("bad")),
        ("prompt_tokens_per_second", Value::Float(-1.0)),
    ]);
    cases.push(Value::object(vec![
        ("kind", Value::string("node")),
        ("node", kwargs.clone()),
    ]));
    let mut rust_node = standard_node(Some(Value::string("node")), "bad", "bad");
    rust_node.set("promptTokensPerSecond", Value::Float(-1.0));
    answers.push(match inference_stats::make_node(&rust_node) {
        Ok(value) => success(value),
        Err(_) => python_error("VALUEERROR"),
    });
    kwargs.set(
        "models",
        Value::Array(vec![Value::object(vec![
            ("id", Value::string("")),
            ("upstream", Value::Null),
        ])]),
    );
    cases.push(Value::object(vec![
        ("kind", Value::string("node")),
        ("node", kwargs),
    ]));
    let mut rust_node = standard_node(Some(Value::string("node")), "llama", "ok");
    rust_node.set(
        "models",
        Value::Array(vec![Value::object(vec![
            ("id", Value::string("")),
            ("upstream", Value::Null),
        ])]),
    );
    answers.push(match inference_stats::make_node(&rust_node) {
        Ok(value) => success(value),
        Err("text") => python_error("VALUEERROR"),
        Err(_) => python_error("VALUEERROR"),
    });
    compare(&cases, &answers);
}
